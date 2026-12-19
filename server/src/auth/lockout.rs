use super::*;

pub(crate) const MAX_FAILURES: i64 = 5;
pub(crate) const FAIL_WINDOW_SECS: i64 = 900;
pub(crate) const BUCKET_PREFIX: &str = "auth:fail:";

pub(crate) fn account_bucket(account_id: i64) -> String {
    format!("{BUCKET_PREFIX}account:{account_id}")
}

pub(crate) fn sign_in_bucket(db: &Connection, username: &str) -> Result<String, ApiError> {
    let account_id: Option<i64> = db
        .query_row(
            "SELECT id FROM auth_accounts WHERE username=?1 AND disabled=0",
            [username],
            |row| row.get(0),
        )
        .optional()
        .map_err(crate::db_error)?;
    Ok(match account_id {
        Some(id) => account_bucket(id),
        None => format!("{BUCKET_PREFIX}name:{}", hash(username)),
    })
}

pub(crate) fn retry_message(retry_after_secs: i64) -> String {
    let minutes = (retry_after_secs.max(1) + 59) / 60;
    if minutes == 1 {
        "Too many attempts. Wait 1 minute and try again.".into()
    } else {
        format!("Too many attempts. Wait {minutes} minutes and try again.")
    }
}

pub(crate) fn locked(retry_after_secs: i64) -> ApiError {
    let seconds = retry_after_secs.max(1);
    ApiError::structured(
        StatusCode::TOO_MANY_REQUESTS,
        json!({
            "error": retry_message(seconds),
            "error_code": "rate_limited",
        }),
    )
}

pub(crate) fn check(db: &Connection, bucket: &str) -> Result<(), (ApiError, Option<i64>)> {
    let ts = now();
    let row = db
        .query_row(
            "SELECT count,expires FROM auth_limits WHERE bucket=?1 AND expires>?2",
            params![bucket, ts],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        )
        .optional()
        .map_err(|e| (crate::db_error(e), None))?;
    match row {
        Some((count, expires)) if count >= MAX_FAILURES => {
            let retry = (expires - ts).max(1);
            Err((locked(retry), Some(retry)))
        }
        _ => Ok(()),
    }
}

pub(crate) fn record_failure(db: &Connection, bucket: &str) -> Result<Option<i64>, ApiError> {
    let ts = now();
    db.execute("DELETE FROM auth_limits WHERE expires<=?1", [ts])
        .map_err(crate::db_error)?;
    db.execute(
        "INSERT INTO auth_limits(bucket,count,expires) VALUES(?1,1,?2)
         ON CONFLICT(bucket) DO UPDATE SET count=count+1,expires=excluded.expires",
        params![bucket, ts + FAIL_WINDOW_SECS],
    )
    .map_err(crate::db_error)?;
    let count: i64 = db
        .query_row(
            "SELECT count FROM auth_limits WHERE bucket=?1",
            [bucket],
            |r| r.get(0),
        )
        .map_err(crate::db_error)?;
    Ok((count >= MAX_FAILURES).then_some(FAIL_WINDOW_SECS))
}

pub(crate) fn clear(db: &Connection, bucket: &str) -> Result<(), ApiError> {
    db.execute("DELETE FROM auth_limits WHERE bucket=?1", [bucket])
        .map_err(crate::db_error)?;
    Ok(())
}
