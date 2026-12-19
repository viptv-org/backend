use super::*;

const REGISTRATION_ENABLED: &str = "registration_enabled";

pub(crate) fn registration_enabled(db: &Connection) -> Result<bool, ApiError> {
    Ok(db
        .query_row(
            "SELECT value FROM server_settings WHERE key=?1",
            [REGISTRATION_ENABLED],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(crate::db_error)?
        .is_none_or(|value| value != "false"))
}

pub(crate) fn server_settings(db: &Connection) -> Result<Value, ApiError> {
    Ok(json!({ REGISTRATION_ENABLED: registration_enabled(db)? }))
}

pub(crate) fn update_server_settings(db: &Connection, v: &Value) -> Result<Value, ApiError> {
    let object = v.as_object().ok_or("Invalid settings")?;
    if object.is_empty() || object.keys().any(|key| key != REGISTRATION_ENABLED) {
        return Err("Unknown setting".into());
    }
    let enabled = object[REGISTRATION_ENABLED]
        .as_bool()
        .ok_or("Invalid registration_enabled")?;
    db.execute(
        "INSERT INTO server_settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![REGISTRATION_ENABLED, enabled.to_string()],
    )
    .map_err(crate::db_error)?;
    server_settings(db)
}
