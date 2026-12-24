use super::*;
use crate::db_pool::CachedSession;
use axum::http::HeaderMap;

pub(crate) struct Unused {
    pub(crate) exchanged: String,
    pub(crate) successor: String,
}

pub(crate) fn unused_successor(db: &Connection, presented: &str, kind: &str) -> Result<Option<Unused>, ApiError> {
    let exchanged = replaced_answer_to(db, presented, kind)?.unwrap_or_else(|| presented.to_owned());
    let successor = db
        .query_row(
            "SELECT s.refresh_hash FROM auth_sessions s JOIN auth_accounts a ON a.id=s.account_id WHERE s.exchanged_hash=?1 AND s.exchanged_expires>?2 AND s.successor_hash=s.refresh_hash AND s.refresh_expires>?2 AND s.kind=?3 AND a.disabled=0",
            params![exchanged, now(), kind],
            |row| row.get(0),
        )
        .optional()
        .map_err(crate::db_error)?;
    Ok(successor.map(|successor| Unused { exchanged, successor }))
}

// Only browsers record it: tabs share their cookies, and the answers to two tabs can arrive in the other order.
fn replaced_answer_to(db: &Connection, presented: &str, kind: &str) -> Result<Option<String>, ApiError> {
    let recorded: Option<Option<String>> = db
        .query_row(
            "SELECT answer_to FROM auth_refresh_used WHERE hash=?1 AND kind=?2",
            params![presented, kind],
            |row| row.get(0),
        )
        .optional()
        .map_err(crate::db_error)?;
    Ok(recorded.flatten())
}

pub(crate) fn browser_answer_arrived(db: &Connection, h: &HeaderMap) -> Result<(), ApiError> {
    let presented = |name| cookie(h, name).map(hash);
    db.execute(
        "UPDATE auth_sessions SET exchanged_hash=NULL,exchanged_expires=NULL,successor_hash=NULL WHERE (refresh_hash=?1 OR access_hash=?2) AND kind='browser' AND successor_hash=refresh_hash",
        params![presented("viptv_refresh"), presented("viptv_session")],
    )
    .map_err(crate::db_error)?;
    Ok(())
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
