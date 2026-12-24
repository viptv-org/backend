use super::*;
use crate::db_pool::CachedSession;

pub(crate) async fn limit_renewals(
    app: &App,
    path: &str,
    token: &str,
) -> Result<(), axum::response::Response> {
    let renewals = endpoint_global_limit("/auth/device/refresh");
    super::passkeys::enforce_limits(app, path, token, renewals, 30).await
}

pub(crate) fn unused_successor(db: &Connection, exchanged: &str) -> Result<Option<String>, ApiError> {
    db.query_row(
        "SELECT s.refresh_hash FROM auth_sessions s JOIN auth_accounts a ON a.id=s.account_id WHERE s.exchanged_hash=?1 AND s.exchanged_expires>?2 AND s.successor_hash=s.refresh_hash AND s.refresh_expires>?2 AND s.kind='device' AND a.disabled=0",
        params![exchanged, now()],
        |row| row.get(0),
    )
    .optional()
    .map_err(crate::db_error)
}

// Call it before the session's own refresh_expires is replaced: that is the exchanged token's expiry.
pub(crate) fn remember_exchanged(
    db: &Connection,
    session: &str,
    exchanged: &str,
    successor: &str,
) -> Result<(), ApiError> {
    db.execute(
        "UPDATE auth_sessions SET exchanged_hash=?2,exchanged_expires=CASE WHEN exchanged_hash=?2 THEN exchanged_expires ELSE refresh_expires END,successor_hash=?3 WHERE id=?1",
        params![session, exchanged, successor],
    )
    .map_err(crate::db_error)?;
    Ok(())
}

pub(crate) fn successor_used(app: &App, session: &CachedSession) -> Result<(), ApiError> {
    let Some(successor) = &session.unused_successor else {
        return Ok(());
    };
    let db = app.db.lock().map_err(|_| ApiError::from("Database unavailable"))?;
    let current = db
        .execute(
            "UPDATE auth_sessions SET exchanged_hash=NULL,exchanged_expires=NULL,successor_hash=NULL WHERE id=?1 AND refresh_hash=?2",
            params![session.session_id, successor],
        )
        .map_err(crate::db_error)?;
    if current == 0 {
        return Err(unauthorized());
    }
    Ok(())
}

pub(crate) fn forget_exchanged(db: &Connection, account: i64) -> Result<(), ApiError> {
    db.execute(
        "UPDATE auth_sessions SET exchanged_hash=NULL,exchanged_expires=NULL,successor_hash=NULL WHERE account_id=?1",
        [account],
    )
    .map_err(crate::db_error)?;
    Ok(())
}
