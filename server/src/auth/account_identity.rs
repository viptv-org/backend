use super::*;

pub(crate) const USERNAME_CHANGE_WINDOW: i64 = 86_400;
pub(crate) const MAX_USERNAME_CHANGES: i64 = 3;

pub(crate) fn init(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS auth_username_changes(account_id INTEGER NOT NULL REFERENCES auth_accounts(id) ON DELETE CASCADE,changed_at INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS auth_username_changes_account ON auth_username_changes(account_id,changed_at);",
    )?;
    let has_generated_at = db
        .prepare("PRAGMA table_info(auth_accounts)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<Result<Vec<_>, _>>()?
        .iter()
        .any(|column| column == "recovery_generated_at");
    if !has_generated_at {
        db.execute_batch("ALTER TABLE auth_accounts ADD COLUMN recovery_generated_at INTEGER;")?;
    }
    Ok(())
}

fn optional_text<'a>(v: &'a Value, key: &str) -> Result<Option<&'a str>, ApiError> {
    match v.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value)),
        Some(_) => Err(format!("Invalid {key}").into()),
    }
}

fn too_long(message: &str, code: &str) -> ApiError {
    ApiError::structured(
        StatusCode::BAD_REQUEST,
        json!({"error": message, "error_code": code, "code": code}),
    )
}

pub(crate) fn display_name(raw: &str) -> Result<&str, ApiError> {
    let name = raw.trim();
    if name.is_empty() {
        return Err(MSG_NAME_REQUIRED.into());
    }
    if name.len() > 80 {
        return Err(too_long(MSG_NAME_TOO_LONG, "name_too_long"));
    }
    Ok(name)
}

pub(crate) fn normalized_username(raw: &str) -> Result<String, ApiError> {
    let username = raw.trim().to_ascii_lowercase();
    if username.is_empty() {
        return Err(MSG_USERNAME_REQUIRED.into());
    }
    if !username
        .bytes()
        .all(|c| c.is_ascii_alphanumeric() || b"._-@".contains(&c))
    {
        return Err(MSG_USERNAME_INVALID.into());
    }
    if username.len() > 80 {
        return Err(too_long(MSG_USERNAME_TOO_LONG, "username_too_long"));
    }
    Ok(username)
}

pub(crate) fn account_summary(db: &Connection, account_id: i64) -> Result<Value, ApiError> {
    db.query_row(
        "SELECT username,name,role FROM auth_accounts WHERE id=?1",
        [account_id],
        |row| {
            Ok(json!({
                "id": account_id.to_string(),
                "username": row.get::<_, String>(0)?,
                "name": row.get::<_, String>(1)?,
                "role": row.get::<_, String>(2)?,
            }))
        },
    )
    .map_err(crate::db_error)
}

fn username_changes_left(db: &Connection, account_id: i64) -> Result<bool, ApiError> {
    db.execute(
        "DELETE FROM auth_username_changes WHERE account_id=?1 AND changed_at<=?2",
        params![account_id, now() - USERNAME_CHANGE_WINDOW],
    )
    .map_err(crate::db_error)?;
    let changes: i64 = db
        .query_row(
            "SELECT count(*) FROM auth_username_changes WHERE account_id=?1",
            [account_id],
            |row| row.get(0),
        )
        .map_err(crate::db_error)?;
    Ok(changes < MAX_USERNAME_CHANGES)
}

pub(crate) fn update(db: &Connection, principal: &Principal, v: &Value) -> Result<Value, ApiError> {
    let account_id = principal.account_id().ok_or_else(unauthorized)?;
    let name = optional_text(v, "name")?.map(display_name).transpose()?;
    let username = optional_text(v, "username")?
        .map(normalized_username)
        .transpose()?;
    if name.is_none() && username.is_none() {
        return Err("Missing name or username".into());
    }
    let (current_username, current_name): (String, String) = db
        .query_row(
            "SELECT username,name FROM auth_accounts WHERE id=?1 AND disabled=0",
            [account_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(crate::db_error)?
        .ok_or_else(unauthorized)?;
    let username = username.filter(|value| *value != current_username);
    if let Some(username) = &username {
        super::passkeys::require_step_up(db, principal.session_id().ok_or_else(unauthorized)?)?;
        if !username_changes_left(db, account_id)? {
            return Err(ApiError(
                StatusCode::TOO_MANY_REQUESTS,
                MSG_USERNAME_CHANGE_LIMITED.into(),
            ));
        }
        let taken: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM auth_accounts WHERE lower(username)=?1 AND id<>?2)",
                params![username, account_id],
                |row| row.get(0),
            )
            .map_err(crate::db_error)?;
        if taken {
            return Err(ApiError(StatusCode::CONFLICT, MSG_USERNAME_TAKEN_EDIT.into()));
        }
        db.execute(
            "UPDATE auth_accounts SET username=?1 WHERE id=?2",
            params![username, account_id],
        )
        .map_err(crate::db_error)?;
        db.execute(
            "INSERT INTO auth_username_changes(account_id,changed_at) VALUES(?1,?2)",
            params![account_id, now()],
        )
        .map_err(crate::db_error)?;
        event(db, "username_changed", Some(account_id))?;
    }
    if let Some(name) = name.filter(|value| *value != current_name) {
        db.execute(
            "UPDATE auth_accounts SET name=?1 WHERE id=?2",
            params![name, account_id],
        )
        .map_err(crate::db_error)?;
        event(db, "name_changed", Some(account_id))?;
    }
    let account = account_summary(db, account_id)?;
    Ok(json!({"account": account, "user": account}))
}
