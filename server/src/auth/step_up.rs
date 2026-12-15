use super::*;

pub(crate) const STEP_UP_WINDOW: i64 = 300;
pub(crate) const FAILURE_WINDOW: i64 = 900;
pub(crate) const MAX_FAILURES: i64 = 5;
pub(crate) const LOCK: i64 = 900;

pub(crate) fn init(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS auth_step_up(session_id TEXT PRIMARY KEY REFERENCES auth_sessions(id) ON DELETE CASCADE,until INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS auth_step_up_failures(account_id INTEGER NOT NULL REFERENCES auth_accounts(id) ON DELETE CASCADE,at INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS auth_step_up_failures_account ON auth_step_up_failures(account_id,at);
CREATE TABLE IF NOT EXISTS auth_step_up_locks(account_id INTEGER PRIMARY KEY REFERENCES auth_accounts(id) ON DELETE CASCADE,until INTEGER NOT NULL);",
    )
}

pub(crate) fn until(db: &Connection, session_id: &str) -> Result<Option<i64>, ApiError> {
    db.query_row(
        "SELECT until FROM auth_step_up WHERE session_id=?1 AND until>?2",
        params![session_id, now()],
        |row| row.get(0),
    )
    .optional()
    .map_err(crate::db_error)
}

pub(crate) fn require(db: &Connection, principal: &Principal) -> Result<(), ApiError> {
    let session_id = principal.session_id().ok_or_else(unauthorized)?;
    match until(db, session_id)? {
        Some(_) => Ok(()),
        None => Err(ApiError(StatusCode::FORBIDDEN, MSG_STEP_UP_REQUIRED.into())),
    }
}

pub(crate) fn locked_until(db: &Connection, account_id: i64) -> Result<Option<i64>, ApiError> {
    db.query_row(
        "SELECT until FROM auth_step_up_locks WHERE account_id=?1 AND until>?2",
        params![account_id, now()],
        |row| row.get(0),
    )
    .optional()
    .map_err(crate::db_error)
}

pub(crate) fn record_failure(db: &Connection, account_id: i64) -> Result<(), ApiError> {
    let at = now();
    db.execute(
        "DELETE FROM auth_step_up_failures WHERE account_id=?1 AND at<=?2",
        params![account_id, at - FAILURE_WINDOW],
    )
    .map_err(crate::db_error)?;
    db.execute(
        "INSERT INTO auth_step_up_failures(account_id,at) VALUES(?1,?2)",
        params![account_id, at],
    )
    .map_err(crate::db_error)?;
    let failures: i64 = db
        .query_row(
            "SELECT count(*) FROM auth_step_up_failures WHERE account_id=?1",
            [account_id],
            |row| row.get(0),
        )
        .map_err(crate::db_error)?;
    if failures >= MAX_FAILURES {
        db.execute(
            "INSERT INTO auth_step_up_locks(account_id,until) VALUES(?1,?2) ON CONFLICT(account_id) DO UPDATE SET until=excluded.until",
            params![account_id, at + LOCK],
        )
        .map_err(crate::db_error)?;
        db.execute(
            "DELETE FROM auth_step_up_failures WHERE account_id=?1",
            [account_id],
        )
        .map_err(crate::db_error)?;
        event(db, "step_up_locked", Some(account_id))?;
    }
    Ok(())
}

pub(crate) fn grant(db: &Connection, session_id: &str) -> Result<i64, ApiError> {
    let until = now() + STEP_UP_WINDOW;
    db.execute(
        "INSERT INTO auth_step_up(session_id,until) VALUES(?1,?2) ON CONFLICT(session_id) DO UPDATE SET until=excluded.until",
        params![session_id, until],
    )
    .map_err(crate::db_error)?;
    Ok(until)
}

fn locked(until: i64) -> (ApiError, Option<i64>) {
    (
        ApiError(StatusCode::TOO_MANY_REQUESTS, MSG_STEP_UP_LOCKED.into()),
        Some((until - now()).max(1)),
    )
}

fn plain(error: ApiError) -> (ApiError, Option<i64>) {
    (error, None)
}

fn worker_failed() -> (ApiError, Option<i64>) {
    plain(ApiError(
        StatusCode::INTERNAL_SERVER_ERROR,
        "Authentication worker failed".into(),
    ))
}

async fn confirm_inner(app: App, principal: Principal, v: Value) -> Result<Value, (ApiError, Option<i64>)> {
    let account = principal.account_id().ok_or_else(|| plain(unauthorized()))?;
    let password = v
        .get("password")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty() && value.len() <= 256)
        .ok_or_else(|| plain("Missing password".into()))?
        .to_owned();
    let loader = app.clone();
    let scoped = principal.clone();
    let stored = tokio::task::spawn_blocking(move || {
        let db = loader.db.lock().map_err(|_| plain(unauthorized()))?;
        scoped.validate_scope(&db).map_err(plain)?;
        crate::kids::require_parent(&db, &scoped).map_err(plain)?;
        if let Some(until) = locked_until(&db, account).map_err(plain)? {
            return Err(locked(until));
        }
        db.query_row(
            "SELECT password_hash FROM auth_accounts WHERE id=?1 AND disabled=0",
            [account],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(|error| plain(crate::db_error(error)))?
        .ok_or_else(|| plain(unauthorized()))
    })
    .await
    .map_err(|_| worker_failed())??;
    let permit = acquire_auth_cpu(true, &AUTH_CPU, std::time::Duration::from_secs(2))
        .await
        .map_err(plain)?;
    let checked = stored.clone();
    let matches = tokio::task::spawn_blocking(move || {
        drop(permit);
        matches_hash(&checked, &password)
    })
    .await
    .map_err(|_| worker_failed())?;
    tokio::task::spawn_blocking(move || {
        let mut db = app.db.lock().map_err(|_| plain(unauthorized()))?;
        let tx = db.transaction().map_err(|error| plain(crate::db_error(error)))?;
        principal.validate_scope(&tx).map_err(plain)?;
        crate::kids::require_parent(&tx, &principal).map_err(plain)?;
        if let Some(until) = locked_until(&tx, account).map_err(plain)? {
            return Err(locked(until));
        }
        let current: Option<String> = tx
            .query_row(
                "SELECT password_hash FROM auth_accounts WHERE id=?1 AND disabled=0",
                [account],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| plain(crate::db_error(error)))?;
        if current.as_deref() != Some(stored.as_str()) {
            return Err(plain(ApiError(StatusCode::CONFLICT, MSG_ACCOUNT_CHANGED.into())));
        }
        if !matches {
            record_failure(&tx, account).map_err(plain)?;
            event(&tx, "step_up_failed", Some(account)).map_err(plain)?;
            tx.commit().map_err(|error| plain(crate::db_error(error)))?;
            return Err(plain(ApiError(
                StatusCode::BAD_REQUEST,
                MSG_PASSWORD_INCORRECT.into(),
            )));
        }
        let session_id = principal.session_id().ok_or_else(|| plain(unauthorized()))?;
        let until = grant(&tx, session_id).map_err(plain)?;
        event(&tx, "step_up", Some(account)).map_err(plain)?;
        tx.commit().map_err(|error| plain(crate::db_error(error)))?;
        Ok(json!({"step_up_until": until}))
    })
    .await
    .map_err(|_| worker_failed())?
}

pub(crate) async fn confirm(app: App, p: Option<Extension<Principal>>, v: Value) -> Response {
    let Some(Extension(principal)) = p else {
        return auth_error(unauthorized());
    };
    match confirm_inner(app, principal, v).await {
        Ok(body) => response(body, None),
        Err((error, retry)) => auth_error_with_retry(error, retry),
    }
}
