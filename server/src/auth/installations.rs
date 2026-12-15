use super::*;

pub(crate) const MAX_DEVICE_NAME: usize = 80;
const MAX_SIGN_IN_NAME: usize = 100;

pub(crate) fn client_device_id(v: &Value) -> Result<Option<String>, ApiError> {
    match v.get("client_device_id") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(id))
            if (8..=128).contains(&id.len())
                && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"-_.:".contains(&byte)) =>
        {
            Ok(Some(id.clone()))
        }
        Some(_) => Err("Invalid client device id".into()),
    }
}

pub(crate) fn clean_name(name: &str) -> String {
    name.chars()
        .filter(|character| !character.is_control())
        .collect::<String>()
        .trim()
        .to_owned()
}

pub(crate) fn browser_name(v: &Value) -> Result<String, ApiError> {
    let name = match v.get("device_name") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(name)) => clean_name(name),
        Some(_) => return Err("Invalid device name".into()),
    };
    if name.chars().count() > MAX_SIGN_IN_NAME {
        return Err("Invalid device name".into());
    }
    Ok(name)
}

pub(super) fn replace(
    db: &Connection,
    account: i64,
    installation: &str,
    incoming: &str,
) -> Result<(String, bool), ApiError> {
    let previous = db
        .query_row(
            "SELECT device_name,name_custom<>0 FROM auth_sessions WHERE account_id=?1 AND client_device_id=?2 ORDER BY name_custom DESC,created_at DESC,rowid DESC LIMIT 1",
            params![account, installation],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?)),
        )
        .optional()
        .map_err(crate::db_error)?;
    db.execute(
        "DELETE FROM auth_refresh_used WHERE account_id=?1 AND family IN(SELECT id FROM auth_sessions WHERE account_id=?1 AND client_device_id=?2)",
        params![account, installation],
    )
    .map_err(crate::db_error)?;
    db.execute(
        "DELETE FROM auth_sessions WHERE account_id=?1 AND client_device_id=?2",
        params![account, installation],
    )
    .map_err(crate::db_error)?;
    Ok(match previous {
        Some((name, true)) => (name, true),
        Some((name, false)) if incoming.trim().is_empty() => (name, false),
        _ => (incoming.to_owned(), false),
    })
}
