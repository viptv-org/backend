use super::passkeys_crypto::*;
use super::*;
use argon2::{
    password_hash::{PasswordHash, PasswordVerifier},
    Argon2,
};
use axum::{
    extract::Path,
    http::HeaderMap,
    routing::{get, patch, post, put},
    Json,
};
use webauthn_rs::prelude::{
    DiscoverableAuthentication, Passkey, PasskeyAuthentication, PasskeyRegistration,
    PublicKeyCredential, RegisterPublicKeyCredential, WebauthnError,
};

pub(crate) fn init_schema(db: &Connection) -> rusqlite::Result<()> {
    let account_columns = db
        .prepare("PRAGMA table_info(auth_accounts)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<Result<Vec<_>, _>>()?;
    if !account_columns
        .iter()
        .any(|column| column == "password_login_disabled")
    {
        db.execute(
            "ALTER TABLE auth_accounts ADD COLUMN password_login_disabled INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS auth_passkey_users(
            account_id INTEGER PRIMARY KEY REFERENCES auth_accounts(id) ON DELETE CASCADE,
            user_handle TEXT NOT NULL UNIQUE
        );
        CREATE TABLE IF NOT EXISTS auth_passkeys(
            id TEXT PRIMARY KEY,
            account_id INTEGER NOT NULL REFERENCES auth_accounts(id) ON DELETE CASCADE,
            credential_id TEXT NOT NULL UNIQUE,
            passkey_json TEXT NOT NULL,
            name TEXT NOT NULL,
            transports TEXT NOT NULL DEFAULT '[]',
            backed_up INTEGER NOT NULL DEFAULT 0,
            created_at INTEGER NOT NULL,
            last_used_at INTEGER
        );
        CREATE INDEX IF NOT EXISTS auth_passkeys_account ON auth_passkeys(account_id, created_at DESC);
        CREATE TABLE IF NOT EXISTS auth_webauthn_challenges(
            id TEXT PRIMARY KEY,
            kind TEXT NOT NULL,
            account_id INTEGER REFERENCES auth_accounts(id) ON DELETE CASCADE,
            session_id TEXT REFERENCES auth_sessions(id) ON DELETE CASCADE,
            state_json TEXT NOT NULL,
            expires_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS auth_webauthn_challenges_expires ON auth_webauthn_challenges(expires_at);
        CREATE TABLE IF NOT EXISTS auth_session_step_up(
            session_id TEXT PRIMARY KEY REFERENCES auth_sessions(id) ON DELETE CASCADE,
            method TEXT NOT NULL CHECK(method IN ('password','passkey')),
            expires_at INTEGER NOT NULL
        );",
    )
}

pub(crate) fn router() -> Router<App> {
    Router::new()
        .route("/auth/security", get(get_security))
        .route("/auth/step-up", post(step_up_password))
        .route("/auth/password-login", put(set_password_login))
        .route("/auth/passkeys", get(list_passkeys))
        .route("/auth/passkeys/register/start", post(register_start))
        .route("/auth/passkeys/register/finish", post(register_finish))
        .route("/auth/passkeys/step-up/start", post(step_up_start))
        .route("/auth/passkeys/step-up/finish", post(step_up_finish))
        .route("/auth/passkeys/login/start", post(login_start))
        .route("/auth/passkeys/login/finish", post(login_finish))
        .route(
            "/auth/passkeys/:id",
            patch(rename_passkey).delete(delete_passkey),
        )
}

pub(crate) fn clear_on_recovery(db: &Connection, account_id: i64) -> Result<(), ApiError> {
    db.execute(
        "UPDATE auth_accounts SET password_login_disabled=0 WHERE id=?1",
        [account_id],
    )
    .map_err(crate::db_error)?;
    db.execute("DELETE FROM auth_passkeys WHERE account_id=?1", [account_id])
        .map_err(crate::db_error)?;
    db.execute(
        "DELETE FROM auth_webauthn_challenges WHERE account_id=?1",
        [account_id],
    )
    .map_err(crate::db_error)?;
    Ok(())
}

pub(crate) fn active_step_up(
    db: &Connection,
    session_id: &str,
) -> Result<Option<(String, i64)>, ApiError> {
    db.query_row(
        "SELECT method,expires_at FROM auth_session_step_up WHERE session_id=?1 AND expires_at>?2",
        params![session_id, now()],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
    )
    .optional()
    .map_err(crate::db_error)
}

pub(crate) fn require_step_up(db: &Connection, session_id: &str) -> Result<(), ApiError> {
    if active_step_up(db, session_id)?.is_some() {
        Ok(())
    } else {
        Err(ApiError(StatusCode::FORBIDDEN, MSG_STEP_UP_REQUIRED.into()))
    }
}

pub(crate) fn require_passkey_step_up(db: &Connection, session_id: &str) -> Result<(), ApiError> {
    match active_step_up(db, session_id)? {
        Some((method, _)) if method == "passkey" => Ok(()),
        _ => Err(ApiError(StatusCode::FORBIDDEN, MSG_STEP_UP_REQUIRED.into())),
    }
}

fn record_step_up(db: &Connection, session_id: &str, method: &str) -> Result<i64, ApiError> {
    let ts = now();
    let expires_at = ts + STEP_UP_TTL_SECS;
    db.execute("DELETE FROM auth_session_step_up WHERE expires_at<=?1", [ts])
        .map_err(crate::db_error)?;
    db.execute(
        "INSERT INTO auth_session_step_up(session_id,method,expires_at) VALUES(?1,?2,?3)
         ON CONFLICT(session_id) DO UPDATE SET method=excluded.method,expires_at=excluded.expires_at",
        params![session_id, method, expires_at],
    )
    .map_err(crate::db_error)?;
    Ok(expires_at)
}

pub(crate) fn security_summary(
    db: &Connection,
    account_id: i64,
    session_id: Option<&str>,
) -> Result<Value, ApiError> {
    let (password_login_disabled, recovery_hash): (bool, String) = db
        .query_row(
            "SELECT password_login_disabled<>0,recovery_hash FROM auth_accounts WHERE id=?1",
            [account_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(crate::db_error)?;
    let passkeys: i64 = db
        .query_row(
            "SELECT count(*) FROM auth_passkeys WHERE account_id=?1",
            [account_id],
            |row| row.get(0),
        )
        .map_err(crate::db_error)?;
    let step_up = session_id
        .map(|sid| active_step_up(db, sid))
        .transpose()?
        .flatten();
    let mut obj = serde_json::Map::new();
    obj.insert("password_login".into(), json!(!password_login_disabled));
    obj.insert(
        "password_login_disabled".into(),
        json!(password_login_disabled),
    );
    obj.insert("passkeys".into(), json!(passkeys));
    obj.insert("totp_enabled".into(), json!(super::totp::enabled(db, account_id)?));
    obj.insert(
        "recovery_code_set".into(),
        json!(!recovery_hash.trim().is_empty()),
    );
    if let Some((method, expires_at)) = step_up {
        obj.insert("step_up_until".into(), json!(expires_at));
        obj.insert("step_up_method".into(), json!(method));
    }
    Ok(Value::Object(obj))
}

fn passkey_json_row(
    id: String,
    name: String,
    transports_json: String,
    backed_up: bool,
    created_at: i64,
    last_used_at: Option<i64>,
) -> Value {
    let transports: Vec<String> = serde_json::from_str(&transports_json).unwrap_or_default();
    json!({
        "id": id,
        "name": name,
        "transports": transports,
        "backed_up": backed_up,
        "created_at": created_at,
        "last_used_at": last_used_at,
    })
}

fn check_authenticated_origin(headers: &HeaderMap) -> Result<(), ApiError> {
    if bearer(headers).is_some() {
        device_origin(headers)
    } else {
        origin(headers)
    }
}

fn check_public_origin(headers: &HeaderMap, device_session: bool) -> Result<(), ApiError> {
    if !headers.contains_key(header::ORIGIN) {
        return Err(forbidden());
    }
    if device_session {
        device_origin(headers)
    } else {
        origin(headers)
    }
}

async fn enforce_limits(
    app: &App,
    path: &str,
    subject: &str,
    global_limit: i64,
    subject_limit: i64,
) -> Result<(), Response> {
    let app_clone = app.clone();
    let global_bucket = format!("auth:global:{path}");
    let subject_bucket = format!("auth:subject:{path}:{}", hash(subject));
    let result = tokio::task::spawn_blocking(move || {
        let db = app_clone.db.lock().map_err(|_| (unauthorized(), None))?;
        rate(&db, &global_bucket, global_limit)
            .map_err(|error| (error, Some(retry_after(&db, &global_bucket))))?;
        rate(&db, &subject_bucket, subject_limit)
            .map_err(|error| (error, Some(retry_after(&db, &subject_bucket))))?;
        Ok(())
    })
    .await;
    match result {
        Ok(Ok(())) => Ok(()),
        Ok(Err((error, retry))) => Err(auth_error_with_retry(error, retry)),
        Err(_) => Err(auth_error(ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Authentication admission worker failed".into(),
        ))),
    }
}

fn step_up_fail_bucket(account_id: i64) -> String {
    format!("auth:stepup:fail:{account_id}")
}

pub(crate) fn check_step_up_lockout(db: &Connection, account_id: i64) -> Result<(), (ApiError, Option<i64>)> {
    let bucket = step_up_fail_bucket(account_id);
    let ts = now();
    let row = db
        .query_row(
            "SELECT count,expires FROM auth_limits WHERE bucket=?1 AND expires>?2",
            params![bucket, ts],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        )
        .optional()
        .map_err(|e| (crate::db_error(e), None))?;
    if let Some((count, expires)) = row {
        if count >= STEP_UP_MAX_FAILURES {
            return Err((
                ApiError(StatusCode::TOO_MANY_REQUESTS, "Try again later".into()),
                Some((expires - ts).max(1)),
            ));
        }
    }
    Ok(())
}

pub(crate) fn record_step_up_failure(db: &Connection, account_id: i64) -> Result<Option<i64>, ApiError> {
    let bucket = step_up_fail_bucket(account_id);
    let ts = now();
    db.execute("DELETE FROM auth_limits WHERE expires<=?1", [ts])
        .map_err(crate::db_error)?;
    db.execute(
        "INSERT INTO auth_limits(bucket,count,expires) VALUES(?1,1,?2)
         ON CONFLICT(bucket) DO UPDATE SET count=count+1,expires=excluded.expires",
        params![bucket, ts + STEP_UP_FAIL_WINDOW_SECS],
    )
    .map_err(crate::db_error)?;
    let count: i64 = db
        .query_row(
            "SELECT count FROM auth_limits WHERE bucket=?1",
            [&bucket],
            |r| r.get(0),
        )
        .map_err(crate::db_error)?;
    event(db, "step_up_failed", Some(account_id))?;
    if count >= STEP_UP_MAX_FAILURES {
        Ok(Some(STEP_UP_FAIL_WINDOW_SECS))
    } else {
        Ok(None)
    }
}

fn clear_step_up_failures(db: &Connection, account_id: i64) -> Result<(), ApiError> {
    db.execute(
        "DELETE FROM auth_limits WHERE bucket=?1",
        [step_up_fail_bucket(account_id)],
    )
    .map_err(crate::db_error)?;
    Ok(())
}

fn account_and_session(principal: &Principal) -> Result<(i64, String), ApiError> {
    let account_id = principal.account_id().ok_or_else(unauthorized)?;
    let session_id = principal
        .session_id()
        .ok_or_else(unauthorized)?
        .to_owned();
    Ok((account_id, session_id))
}

fn load_account_passkeys(db: &Connection, account_id: i64) -> Result<Vec<Passkey>, ApiError> {
    let mut stmt = db
        .prepare(
            "SELECT passkey_json FROM auth_passkeys WHERE account_id=?1 ORDER BY created_at DESC,id DESC",
        )
        .map_err(crate::db_error)?;
    let raw_list = stmt
        .query_map([account_id], |row| row.get::<_, String>(0))
        .map_err(crate::db_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(crate::db_error)?;
    raw_list
        .into_iter()
        .map(|raw| {
            serde_json::from_str::<Passkey>(&raw).map_err(|_| {
                ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Corrupt passkey credential".into(),
                )
            })
        })
        .collect()
}

async fn get_security(
    State(app): State<App>,
    Extension(principal): Extension<Principal>,
) -> Response {
    let result = tokio::task::spawn_blocking(move || {
        let db = app.db.lock().map_err(|_| unauthorized())?;
        principal.validate_scope(&db)?;
        let (account_id, session_id) = account_and_session(&principal)?;
        security_summary(&db, account_id, Some(&session_id))
    })
    .await;
    match result {
        Ok(Ok(summary)) => response(summary, None),
        Ok(Err(error)) => auth_error(error),
        Err(_) => auth_error(ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Authentication worker failed".into(),
        )),
    }
}

async fn list_passkeys(
    State(app): State<App>,
    Extension(principal): Extension<Principal>,
) -> Response {
    let result = tokio::task::spawn_blocking(move || {
        let db = app.db.lock().map_err(|_| unauthorized())?;
        principal.validate_scope(&db)?;
        let (account_id, _) = account_and_session(&principal)?;
        let password_login_disabled: bool = db
            .query_row(
                "SELECT password_login_disabled<>0 FROM auth_accounts WHERE id=?1",
                [account_id],
                |row| row.get(0),
            )
            .map_err(crate::db_error)?;
        let mut stmt = db
            .prepare(
                "SELECT id,name,transports,backed_up<>0,created_at,last_used_at
                 FROM auth_passkeys WHERE account_id=?1 ORDER BY created_at DESC,id DESC",
            )
            .map_err(crate::db_error)?;
        let passkeys = stmt
            .query_map([account_id], |row| {
                Ok(passkey_json_row(
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            })
            .map_err(crate::db_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(crate::db_error)?;
        Ok(json!({
            "passkeys": passkeys,
            "password_login_disabled": password_login_disabled,
            "password_login": !password_login_disabled,
            "max_passkeys": MAX_PASSKEYS_PER_ACCOUNT,
        }))
    })
    .await;
    match result {
        Ok(Ok(body)) => response(body, None),
        Ok(Err(error)) => auth_error(error),
        Err(_) => auth_error(ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Authentication worker failed".into(),
        )),
    }
}

async fn step_up_password(
    State(app): State<App>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    Json(v): Json<Value>,
) -> Response {
    if let Err(error) = check_authenticated_origin(&headers) {
        return auth_error(error);
    }
    let (account_id, session_id) = match account_and_session(&principal) {
        Ok(pair) => pair,
        Err(error) => return auth_error(error),
    };
    if let Err(resp) = enforce_limits(
        &app,
        "/auth/step-up",
        &format!("account-{account_id}"),
        300,
        30,
    )
    .await
    {
        return resp;
    }
    let candidate = match field(&v, "password", 256) {
        Ok(password) => password.to_owned(),
        Err(error) => return auth_error(error),
    };
    let precheck = {
        let app_clone = app.clone();
        let principal_clone = principal.clone();
        tokio::task::spawn_blocking(move || {
            let db = app_clone.db.lock().map_err(|_| (unauthorized(), None))?;
            principal_clone
                .validate_scope(&db)
                .map_err(|e| (e, None))?;
            crate::kids::require_parent(&db, &principal_clone).map_err(|e| (e, None))?;
            let (password_hash, password_login_disabled): (String, bool) = db
                .query_row(
                    "SELECT password_hash,password_login_disabled<>0 FROM auth_accounts WHERE id=?1 AND disabled=0",
                    [account_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
                .map_err(|e| (crate::db_error(e), None))?
                .ok_or_else(|| (unauthorized(), None))?;
            if password_login_disabled {
                return Err((ApiError(StatusCode::FORBIDDEN, MSG_PASSKEY_ONLY.into()), None));
            }
            check_step_up_lockout(&db, account_id)?;
            Ok(password_hash)
        })
        .await
    };
    let password_hash = match precheck {
        Ok(Ok(hash)) => hash,
        Ok(Err((error, retry))) => return auth_error_with_retry(error, retry),
        Err(_) => {
            return auth_error(ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Authentication worker failed".into(),
            ))
        }
    };
    let permit = match acquire_auth_cpu(true, &AUTH_CPU, Duration::from_secs(2)).await {
        Ok(permit) => permit,
        Err(error) => return auth_error(error),
    };
    let verified = tokio::task::spawn_blocking(move || {
        let matches = PasswordHash::new(&password_hash).ok().is_some_and(|parsed| {
            Argon2::default()
                .verify_password(candidate.as_bytes(), &parsed)
                .is_ok()
        });
        drop(permit);
        matches
    })
    .await;
    let matches = match verified {
        Ok(matches) => matches,
        Err(_) => {
            return auth_error(ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Authentication worker failed".into(),
            ))
        }
    };
    let commit = tokio::task::spawn_blocking(move || {
        let mut db = app.db.lock().map_err(|_| (unauthorized(), None))?;
        let tx = db.transaction().map_err(|e| (crate::db_error(e), None))?;
        principal.validate_scope(&tx).map_err(|e| (e, None))?;
        crate::kids::require_parent(&tx, &principal).map_err(|e| (e, None))?;
        if !matches {
            let locked_retry = record_step_up_failure(&tx, account_id).map_err(|e| (e, None))?;
            tx.commit().map_err(|e| (crate::db_error(e), None))?;
            if let Some(retry) = locked_retry {
                return Err((
                    ApiError(StatusCode::TOO_MANY_REQUESTS, "Try again later".into()),
                    Some(retry),
                ));
            }
            return Err((
                ApiError(StatusCode::BAD_REQUEST, MSG_PASSWORD_INCORRECT.into()),
                None,
            ));
        }
        if let Some(reply) =
            super::totp::second_factor(&tx, &app, account_id, &v).map_err(|e| (e, None))?
        {
            tx.commit().map_err(|e| (crate::db_error(e), None))?;
            return Err(reply.into_error());
        }
        clear_step_up_failures(&tx, account_id).map_err(|e| (e, None))?;
        let expires_at =
            record_step_up(&tx, &session_id, "password").map_err(|e| (e, None))?;
        event(&tx, "step_up_verified", Some(account_id)).map_err(|e| (e, None))?;
        tx.commit().map_err(|e| (crate::db_error(e), None))?;
        Ok(json!({
            "step_up_until": expires_at,
            "method": "password",
        }))
    })
    .await;
    match commit {
        Ok(Ok(body)) => response(body, None),
        Ok(Err((error, retry))) => auth_error_with_retry(error, retry),
        Err(_) => auth_error(ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Authentication worker failed".into(),
        )),
    }
}

async fn step_up_start(
    State(app): State<App>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
) -> Response {
    if let Err(error) = check_authenticated_origin(&headers) {
        return auth_error(error);
    }
    let (account_id, session_id) = match account_and_session(&principal) {
        Ok(pair) => pair,
        Err(error) => return auth_error(error),
    };
    if let Err(resp) = enforce_limits(
        &app,
        "/auth/passkeys/step-up/start",
        &format!("account-{account_id}"),
        300,
        30,
    )
    .await
    {
        return resp;
    }
    let webauthn = match webauthn_from_env(&headers) {
        Ok(w) => w,
        Err(error) => return auth_error(error),
    };
    let result = tokio::task::spawn_blocking(move || {
        let mut db = app.db.lock().map_err(|_| unauthorized())?;
        let tx = db.transaction().map_err(crate::db_error)?;
        principal.validate_scope(&tx)?;
        crate::kids::require_parent(&tx, &principal)?;
        let passkeys = load_account_passkeys(&tx, account_id)?;
        if passkeys.is_empty() {
            return Err(ApiError(StatusCode::CONFLICT, MSG_PASSKEY_REQUIRED.into()));
        }
        let (rcr, state) = webauthn
            .start_passkey_authentication(&passkeys)
            .map_err(|_| {
                ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Failed to start passkey verification".into(),
                )
            })?;
        let state_json = serde_json::to_string(&state).map_err(|_| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to serialize challenge".into(),
            )
        })?;
        let challenge_id = store_challenge(
            &tx,
            CHALLENGE_KIND_STEP_UP,
            Some(account_id),
            Some(&session_id),
            &state_json,
        )?;
        tx.commit().map_err(crate::db_error)?;
        Ok(json!({
            "challenge_id": challenge_id,
            "publicKey": rcr.public_key,
        }))
    })
    .await;
    match result {
        Ok(Ok(body)) => response(body, None),
        Ok(Err(error)) => auth_error(error),
        Err(_) => auth_error(ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Authentication worker failed".into(),
        )),
    }
}

async fn step_up_finish(
    State(app): State<App>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    Json(v): Json<Value>,
) -> Response {
    if let Err(error) = check_authenticated_origin(&headers) {
        return auth_error(error);
    }
    let (account_id, session_id) = match account_and_session(&principal) {
        Ok(pair) => pair,
        Err(error) => return auth_error(error),
    };
    if let Err(resp) = enforce_limits(
        &app,
        "/auth/passkeys/step-up/finish",
        &format!("account-{account_id}"),
        300,
        30,
    )
    .await
    {
        return resp;
    }
    let webauthn = match webauthn_from_env(&headers) {
        Ok(w) => w,
        Err(error) => return auth_error(error),
    };
    let challenge_id = match field(&v, "challenge_id", 256) {
        Ok(id) => id.to_owned(),
        Err(error) => return auth_error(error),
    };
    let credential: PublicKeyCredential = match v
        .get("credential")
        .cloned()
        .ok_or_else(|| ApiError::from("Missing credential"))
        .and_then(|raw| {
            serde_json::from_value(raw)
                .map_err(|_| ApiError(StatusCode::BAD_REQUEST, MSG_PASSKEY_VERIFICATION_FAILED.into()))
        }) {
        Ok(cred) => cred,
        Err(error) => return auth_error(error),
    };
    let result = tokio::task::spawn_blocking(move || {
        // Consume the challenge in its own committed step so failed verification cannot replay it.
        let consumed = {
            let mut db = app.db.lock().map_err(|_| unauthorized())?;
            let tx = db.transaction().map_err(crate::db_error)?;
            principal.validate_scope(&tx)?;
            crate::kids::require_parent(&tx, &principal)?;
            let consumed = consume_challenge(
                &tx,
                &challenge_id,
                &[CHALLENGE_KIND_STEP_UP],
                Some(account_id),
                Some(&session_id),
                StatusCode::BAD_REQUEST,
            );
            tx.commit().map_err(crate::db_error)?;
            consumed?
        };
        let state: PasskeyAuthentication = serde_json::from_str(&consumed.state_json).map_err(
            |_| ApiError(StatusCode::BAD_REQUEST, MSG_INVALID_CHALLENGE.into()),
        )?;
        let auth_result = webauthn
            .finish_passkey_authentication(&credential, &state)
            .map_err(|_| {
                ApiError(
                    StatusCode::UNAUTHORIZED,
                    MSG_PASSKEY_VERIFICATION_FAILED.into(),
                )
            })?;
        if !auth_result.user_verified() {
            return Err(ApiError(
                StatusCode::UNAUTHORIZED,
                MSG_PASSKEY_VERIFICATION_FAILED.into(),
            ));
        }
        let cred_id_b64 = encode_cred_id(auth_result.cred_id().as_ref());
        let mut db = app.db.lock().map_err(|_| unauthorized())?;
        let tx = db.transaction().map_err(crate::db_error)?;
        principal.validate_scope(&tx)?;
        crate::kids::require_parent(&tx, &principal)?;
        let stored_row: Option<(String, String)> = tx
            .query_row(
                "SELECT id,passkey_json FROM auth_passkeys WHERE account_id=?1 AND credential_id=?2",
                params![account_id, cred_id_b64],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(crate::db_error)?;
        let Some((row_id, raw_passkey)) = stored_row else {
            return Err(ApiError(
                StatusCode::UNAUTHORIZED,
                MSG_PASSKEY_NOT_FOUND.into(),
            ));
        };
        let mut passkey: Passkey = serde_json::from_str(&raw_passkey).map_err(|_| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Corrupt passkey credential".into(),
            )
        })?;
        let _ = passkey.update_credential(&auth_result);
        let updated_json = serde_json::to_string(&passkey).map_err(|_| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to serialize passkey".into(),
            )
        })?;
        tx.execute(
            "UPDATE auth_passkeys SET passkey_json=?1,backed_up=?2,last_used_at=?3 WHERE id=?4 AND account_id=?5",
            params![
                updated_json,
                if auth_result.backup_state() { 1 } else { 0 },
                now(),
                row_id,
                account_id,
            ],
        )
        .map_err(crate::db_error)?;
        let expires_at = record_step_up(&tx, &session_id, "passkey")?;
        event(&tx, "step_up_verified", Some(account_id))?;
        tx.commit().map_err(crate::db_error)?;
        Ok(json!({
            "step_up_until": expires_at,
            "method": "passkey",
        }))
    })
    .await;
    match result {
        Ok(Ok(body)) => response(body, None),
        Ok(Err(error)) => auth_error(error),
        Err(_) => auth_error(ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Authentication worker failed".into(),
        )),
    }
}

async fn register_start(
    State(app): State<App>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
) -> Response {
    if let Err(error) = check_authenticated_origin(&headers) {
        return auth_error(error);
    }
    let (account_id, session_id) = match account_and_session(&principal) {
        Ok(pair) => pair,
        Err(error) => return auth_error(error),
    };
    if let Err(resp) = enforce_limits(
        &app,
        "/auth/passkeys/register/start",
        &format!("account-{account_id}"),
        100,
        20,
    )
    .await
    {
        return resp;
    }
    let webauthn = match webauthn_from_env(&headers) {
        Ok(w) => w,
        Err(error) => return auth_error(error),
    };
    let result = tokio::task::spawn_blocking(move || {
        let mut db = app.db.lock().map_err(|_| unauthorized())?;
        let tx = db.transaction().map_err(crate::db_error)?;
        principal.validate_scope(&tx)?;
        crate::kids::require_parent(&tx, &principal)?;
        require_step_up(&tx, &session_id)?;
        let existing_count: i64 = tx
            .query_row(
                "SELECT count(*) FROM auth_passkeys WHERE account_id=?1",
                [account_id],
                |row| row.get(0),
            )
            .map_err(crate::db_error)?;
        if existing_count >= MAX_PASSKEYS_PER_ACCOUNT {
            return Err(ApiError(
                StatusCode::CONFLICT,
                MSG_PASSKEY_LIMIT_REACHED.into(),
            ));
        }
        let (username, name): (String, String) = tx
            .query_row(
                "SELECT username,name FROM auth_accounts WHERE id=?1 AND disabled=0",
                [account_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(crate::db_error)?
            .ok_or_else(unauthorized)?;
        let display_name = if name.trim().is_empty() {
            username.as_str()
        } else {
            name.as_str()
        };
        let user_handle = get_or_create_user_handle(&tx, account_id)?;
        let mut stmt = tx
            .prepare("SELECT credential_id FROM auth_passkeys WHERE account_id=?1")
            .map_err(crate::db_error)?;
        let encoded_ids = stmt
            .query_map([account_id], |row| row.get::<_, String>(0))
            .map_err(crate::db_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(crate::db_error)?;
        drop(stmt);
        let exclude = encoded_ids
            .iter()
            .map(|id| decode_cred_id(id))
            .collect::<Result<Vec<_>, _>>()?;
        let exclude_opt = if exclude.is_empty() {
            None
        } else {
            Some(exclude)
        };
        let (ccr, state) = webauthn
            .start_passkey_registration(user_handle, &username, display_name, exclude_opt)
            .map_err(|_| {
                ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Failed to start passkey registration".into(),
                )
            })?;
        let public_key = discoverable_creation_public_key(&ccr)?;
        let state_json = serde_json::to_string(&state).map_err(|_| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to serialize challenge".into(),
            )
        })?;
        let challenge_id = store_challenge(
            &tx,
            CHALLENGE_KIND_REGISTER,
            Some(account_id),
            Some(&session_id),
            &state_json,
        )?;
        tx.commit().map_err(crate::db_error)?;
        Ok(json!({
            "challenge_id": challenge_id,
            "publicKey": public_key,
        }))
    })
    .await;
    match result {
        Ok(Ok(body)) => response(body, None),
        Ok(Err(error)) => auth_error(error),
        Err(_) => auth_error(ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Authentication worker failed".into(),
        )),
    }
}

async fn register_finish(
    State(app): State<App>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    Json(v): Json<Value>,
) -> Response {
    if let Err(error) = check_authenticated_origin(&headers) {
        return auth_error(error);
    }
    let (account_id, session_id) = match account_and_session(&principal) {
        Ok(pair) => pair,
        Err(error) => return auth_error(error),
    };
    if let Err(resp) = enforce_limits(
        &app,
        "/auth/passkeys/register/finish",
        &format!("account-{account_id}"),
        100,
        20,
    )
    .await
    {
        return resp;
    }
    let webauthn = match webauthn_from_env(&headers) {
        Ok(w) => w,
        Err(error) => return auth_error(error),
    };
    let challenge_id = match field(&v, "challenge_id", 256) {
        Ok(id) => id.to_owned(),
        Err(error) => return auth_error(error),
    };
    let name = match optional_passkey_name(&v) {
        Ok(name) => name,
        Err(error) => return auth_error(error),
    };
    let credential: RegisterPublicKeyCredential = match v
        .get("credential")
        .cloned()
        .ok_or_else(|| ApiError::from("Missing credential"))
        .and_then(|raw| {
            serde_json::from_value(raw)
                .map_err(|_| ApiError(StatusCode::BAD_REQUEST, MSG_PASSKEY_VERIFICATION_FAILED.into()))
        }) {
        Ok(cred) => cred,
        Err(error) => return auth_error(error),
    };
    let result = tokio::task::spawn_blocking(move || {
        let consumed = {
            let mut db = app.db.lock().map_err(|_| unauthorized())?;
            let tx = db.transaction().map_err(crate::db_error)?;
            principal.validate_scope(&tx)?;
            crate::kids::require_parent(&tx, &principal)?;
            let consumed = consume_challenge(
                &tx,
                &challenge_id,
                &[CHALLENGE_KIND_REGISTER],
                Some(account_id),
                Some(&session_id),
                StatusCode::BAD_REQUEST,
            );
            tx.commit().map_err(crate::db_error)?;
            consumed?
        };
        let state: PasskeyRegistration = serde_json::from_str(&consumed.state_json).map_err(
            |_| ApiError(StatusCode::BAD_REQUEST, MSG_INVALID_CHALLENGE.into()),
        )?;
        let passkey = match webauthn.finish_passkey_registration(&credential, &state) {
            Ok(passkey) => passkey,
            Err(
                WebauthnError::CredentialAlreadyExists
                | WebauthnError::CredentialExcludedFromRequest,
            ) => {
                return Err(ApiError(
                    StatusCode::CONFLICT,
                    MSG_PASSKEY_ALREADY_REGISTERED.into(),
                ));
            }
            // webauthn-rs-core 0.6.3 returns CredentialAlteredAlgFromRequest when a credential matches exclude_credentials.
            Err(WebauthnError::CredentialAlteredAlgFromRequest) => {
                let candidate_id = encode_cred_id(credential.raw_id.as_ref());
                let db = app.db.lock().map_err(|_| unauthorized())?;
                let exists: bool = db
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM auth_passkeys WHERE credential_id=?1)",
                        [&candidate_id],
                        |row| row.get(0),
                    )
                    .map_err(crate::db_error)?;
                if exists {
                    return Err(ApiError(
                        StatusCode::CONFLICT,
                        MSG_PASSKEY_ALREADY_REGISTERED.into(),
                    ));
                }
                return Err(ApiError(
                    StatusCode::BAD_REQUEST,
                    MSG_PASSKEY_VERIFICATION_FAILED.into(),
                ));
            }
            Err(_) => {
                return Err(ApiError(
                    StatusCode::BAD_REQUEST,
                    MSG_PASSKEY_VERIFICATION_FAILED.into(),
                ));
            }
        };
        let cred_id_b64 = encode_cred_id(passkey.cred_id().as_ref());
        let (backed_up, transports) = extract_passkey_metadata(&passkey, Some(&credential));
        let passkey_json = serde_json::to_string(&passkey).map_err(|_| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to serialize passkey".into(),
            )
        })?;
        let transports_json = serde_json::to_string(&transports).map_err(|_| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to serialize passkey transports".into(),
            )
        })?;
        let mut db = app.db.lock().map_err(|_| unauthorized())?;
        let tx = db.transaction().map_err(crate::db_error)?;
        principal.validate_scope(&tx)?;
        crate::kids::require_parent(&tx, &principal)?;
        let duplicate: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM auth_passkeys WHERE credential_id=?1)",
                [&cred_id_b64],
                |row| row.get(0),
            )
            .map_err(crate::db_error)?;
        if duplicate {
            return Err(ApiError(
                StatusCode::CONFLICT,
                MSG_PASSKEY_ALREADY_REGISTERED.into(),
            ));
        }
        let existing_count: i64 = tx
            .query_row(
                "SELECT count(*) FROM auth_passkeys WHERE account_id=?1",
                [account_id],
                |row| row.get(0),
            )
            .map_err(crate::db_error)?;
        if existing_count >= MAX_PASSKEYS_PER_ACCOUNT {
            return Err(ApiError(
                StatusCode::CONFLICT,
                MSG_PASSKEY_LIMIT_REACHED.into(),
            ));
        }
        let id = Uuid::new_v4().to_string();
        let created_at = now();
        let inserted = tx.execute(
            "INSERT OR IGNORE INTO auth_passkeys(id,account_id,credential_id,passkey_json,name,transports,backed_up,created_at,last_used_at)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,NULL)",
            params![
                id,
                account_id,
                cred_id_b64,
                passkey_json,
                name,
                transports_json,
                if backed_up { 1 } else { 0 },
                created_at,
            ],
        )
        .map_err(crate::db_error)?;
        if inserted != 1 {
            return Err(ApiError(
                StatusCode::CONFLICT,
                MSG_PASSKEY_ALREADY_REGISTERED.into(),
            ));
        }
        event(&tx, "passkey_registered", Some(account_id))?;
        tx.commit().map_err(crate::db_error)?;
        Ok(json!({
            "passkey": passkey_json_row(id, name, transports_json, backed_up, created_at, None)
        }))
    })
    .await;
    match result {
        Ok(Ok(body)) => response(body, None),
        Ok(Err(error)) => auth_error(error),
        Err(_) => auth_error(ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Authentication worker failed".into(),
        )),
    }
}

async fn rename_passkey(
    State(app): State<App>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(v): Json<Value>,
) -> Response {
    if let Err(error) = check_authenticated_origin(&headers) {
        return auth_error(error);
    }
    let (account_id, _) = match account_and_session(&principal) {
        Ok(pair) => pair,
        Err(error) => return auth_error(error),
    };
    if let Err(resp) = enforce_limits(
        &app,
        "/auth/passkeys/rename",
        &format!("account-{account_id}"),
        200,
        30,
    )
    .await
    {
        return resp;
    }
    let raw_name = match v.get("name").and_then(Value::as_str) {
        Some(raw) => raw,
        None => return auth_error(invalid_passkey_name()),
    };
    let name = match validate_passkey_name(raw_name) {
        Ok(name) => name,
        Err(error) => return auth_error(error),
    };
    let result = tokio::task::spawn_blocking(move || {
        let mut db = app.db.lock().map_err(|_| unauthorized())?;
        let tx = db.transaction().map_err(crate::db_error)?;
        principal.validate_scope(&tx)?;
        crate::kids::require_parent(&tx, &principal)?;
        let changed = tx
            .execute(
                "UPDATE auth_passkeys SET name=?1 WHERE id=?2 AND account_id=?3",
                params![name, id, account_id],
            )
            .map_err(crate::db_error)?;
        if changed != 1 {
            return Err(ApiError(StatusCode::NOT_FOUND, MSG_PASSKEY_NOT_FOUND.into()));
        }
        let row = tx
            .query_row(
                "SELECT id,name,transports,backed_up<>0,created_at,last_used_at
                 FROM auth_passkeys WHERE id=?1 AND account_id=?2",
                params![id, account_id],
                |r| {
                    Ok(passkey_json_row(
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .map_err(crate::db_error)?;
        event(&tx, "passkey_renamed", Some(account_id))?;
        tx.commit().map_err(crate::db_error)?;
        Ok(json!({"passkey": row}))
    })
    .await;
    match result {
        Ok(Ok(body)) => response(body, None),
        Ok(Err(error)) => auth_error(error),
        Err(_) => auth_error(ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Authentication worker failed".into(),
        )),
    }
}

async fn delete_passkey(
    State(app): State<App>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(error) = check_authenticated_origin(&headers) {
        return auth_error(error);
    }
    let (account_id, session_id) = match account_and_session(&principal) {
        Ok(pair) => pair,
        Err(error) => return auth_error(error),
    };
    if let Err(resp) = enforce_limits(
        &app,
        "/auth/passkeys/delete",
        &format!("account-{account_id}"),
        100,
        20,
    )
    .await
    {
        return resp;
    }
    let result = tokio::task::spawn_blocking(move || {
        let mut db = app.db.lock().map_err(|_| unauthorized())?;
        let tx = db.transaction().map_err(crate::db_error)?;
        principal.validate_scope(&tx)?;
        crate::kids::require_parent(&tx, &principal)?;
        require_step_up(&tx, &session_id)?;
        let owned: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM auth_passkeys WHERE id=?1 AND account_id=?2)",
                params![id, account_id],
                |row| row.get(0),
            )
            .map_err(crate::db_error)?;
        if !owned {
            return Err(ApiError(StatusCode::NOT_FOUND, MSG_PASSKEY_NOT_FOUND.into()));
        }
        let password_login_disabled: bool = tx
            .query_row(
                "SELECT password_login_disabled<>0 FROM auth_accounts WHERE id=?1",
                [account_id],
                |row| row.get(0),
            )
            .map_err(crate::db_error)?;
        let count: i64 = tx
            .query_row(
                "SELECT count(*) FROM auth_passkeys WHERE account_id=?1",
                [account_id],
                |row| row.get(0),
            )
            .map_err(crate::db_error)?;
        if password_login_disabled && count <= 1 {
            return Err(ApiError(
                StatusCode::CONFLICT,
                MSG_LAST_PASSKEY_REQUIRED.into(),
            ));
        }
        tx.execute(
            "DELETE FROM auth_passkeys WHERE id=?1 AND account_id=?2",
            params![id, account_id],
        )
        .map_err(crate::db_error)?;
        event(&tx, "passkey_deleted", Some(account_id))?;
        tx.commit().map_err(crate::db_error)?;
        Ok(json!({"ok": true, "deleted": true, "id": id}))
    })
    .await;
    match result {
        Ok(Ok(body)) => response(body, None),
        Ok(Err(error)) => auth_error(error),
        Err(_) => auth_error(ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Authentication worker failed".into(),
        )),
    }
}

async fn login_start(
    State(app): State<App>,
    headers: HeaderMap,
    payload: Option<Json<Value>>,
) -> Response {
    let v = payload.map(|Json(val)| val).unwrap_or_else(|| json!({}));
    let native = v.get("session_kind").and_then(Value::as_str) == Some("device");
    if let Err(error) = check_public_origin(&headers, native) {
        return auth_error(error);
    }
    let username_hint = match v.get("username") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) if raw.trim().is_empty() => None,
        Some(_) => match username(&v) {
            Ok(name) => Some(name),
            Err(error) => return auth_error(error),
        },
    };
    let subject = username_hint.as_deref().unwrap_or("anonymous");
    if let Err(resp) = enforce_limits(&app, "/auth/passkeys/login/start", subject, 600, 30).await {
        return resp;
    }
    let webauthn = match webauthn_from_env(&headers) {
        Ok(w) => w,
        Err(error) => return auth_error(error),
    };
    let result = tokio::task::spawn_blocking(move || {
        let mut db = app.db.lock().map_err(|_| unauthorized())?;
        let tx = db.transaction().map_err(crate::db_error)?;
        let hinted = if let Some(ref uname) = username_hint {
            let account_id: Option<i64> = tx
                .query_row(
                    "SELECT id FROM auth_accounts WHERE username=?1 AND disabled=0",
                    [uname],
                    |row| row.get(0),
                )
                .optional()
                .map_err(crate::db_error)?;
            match account_id {
                Some(aid) => {
                    let passkeys = load_account_passkeys(&tx, aid)?;
                    if passkeys.is_empty() {
                        None
                    } else {
                        Some((aid, passkeys))
                    }
                }
                None => None,
            }
        } else {
            None
        };
        let (public_key, challenge_id) = if let Some((account_id, passkeys)) = hinted {
            let (rcr, state) = webauthn
                .start_passkey_authentication(&passkeys)
                .map_err(|_| {
                    ApiError(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "Failed to start passkey sign-in".into(),
                    )
                })?;
            let state_json = serde_json::to_string(&state).map_err(|_| {
                ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Failed to serialize challenge".into(),
                )
            })?;
            let cid = store_challenge(
                &tx,
                CHALLENGE_KIND_LOGIN_HINTED,
                Some(account_id),
                None,
                &state_json,
            )?;
            (rcr.public_key, cid)
        } else {
            let (rcr, state) = webauthn.start_discoverable_authentication().map_err(|_| {
                ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Failed to start passkey sign-in".into(),
                )
            })?;
            let state_json = serde_json::to_string(&state).map_err(|_| {
                ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Failed to serialize challenge".into(),
                )
            })?;
            let cid = store_challenge(
                &tx,
                CHALLENGE_KIND_LOGIN_DISCOVERABLE,
                None,
                None,
                &state_json,
            )?;
            (rcr.public_key, cid)
        };
        tx.commit().map_err(crate::db_error)?;
        Ok(json!({
            "challenge_id": challenge_id,
            "publicKey": public_key,
        }))
    })
    .await;
    match result {
        Ok(Ok(body)) => response(body, None),
        Ok(Err(error)) => auth_error(error),
        Err(_) => auth_error(ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Authentication worker failed".into(),
        )),
    }
}

async fn login_finish(
    State(app): State<App>,
    headers: HeaderMap,
    Json(v): Json<Value>,
) -> Response {
    let native = v.get("session_kind").and_then(Value::as_str) == Some("device");
    if let Err(error) = check_public_origin(&headers, native) {
        return auth_error(error);
    }
    let challenge_id = match field(&v, "challenge_id", 256) {
        Ok(id) => id.to_owned(),
        Err(error) => return auth_error(error),
    };
    if let Err(resp) = enforce_limits(
        &app,
        "/auth/passkeys/login/finish",
        &challenge_id,
        600,
        30,
    )
    .await
    {
        return resp;
    }
    let device_name = match v.get("device_name") {
        None | Some(Value::Null) => {
            if native {
                "VIPTV".to_owned()
            } else {
                String::new()
            }
        }
        Some(Value::String(raw)) => {
            let trimmed = raw.trim();
            if trimmed.len() > 100 || (native && trimmed.is_empty()) {
                return auth_error("Invalid device name".into());
            }
            trimmed.to_owned()
        }
        Some(_) => return auth_error("Invalid device name".into()),
    };
    if let Some(raw_client_id) = v.get("client_device_id") {
        if !raw_client_id.is_null() {
            let valid = raw_client_id
                .as_str()
                .is_some_and(|s| !s.trim().is_empty() && s.len() <= 128);
            if !valid {
                return auth_error("Invalid client_device_id".into());
            }
        }
    }
    let credential: PublicKeyCredential = match v
        .get("credential")
        .cloned()
        .ok_or_else(|| ApiError::from("Missing credential"))
        .and_then(|raw| {
            serde_json::from_value(raw).map_err(|_| {
                ApiError(
                    StatusCode::UNAUTHORIZED,
                    MSG_PASSKEY_VERIFICATION_FAILED.into(),
                )
            })
        }) {
        Ok(cred) => cred,
        Err(error) => return auth_error(error),
    };
    let webauthn = match webauthn_from_env(&headers) {
        Ok(w) => w,
        Err(error) => return auth_error(error),
    };
    let result = tokio::task::spawn_blocking(move || {
        // Consume the challenge in its own committed step so replay is rejected even after failures.
        let consumed = {
            let mut db = app.db.lock().map_err(|_| unauthorized())?;
            let tx = db.transaction().map_err(crate::db_error)?;
            let consumed = consume_challenge(
                &tx,
                &challenge_id,
                &[CHALLENGE_KIND_LOGIN_DISCOVERABLE, CHALLENGE_KIND_LOGIN_HINTED],
                None,
                None,
                StatusCode::UNAUTHORIZED,
            );
            tx.commit().map_err(crate::db_error)?;
            consumed?
        };
        let (row_id, account_id, mut passkey, auth_result) = if consumed.kind
            == CHALLENGE_KIND_LOGIN_DISCOVERABLE
        {
            let (user_uuid, raw_cred_id) = webauthn
                .identify_discoverable_authentication(&credential)
                .map_err(|_| {
                    ApiError(
                        StatusCode::UNAUTHORIZED,
                        MSG_PASSKEY_VERIFICATION_FAILED.into(),
                    )
                })?;
            let cred_id_b64 = encode_cred_id(raw_cred_id);
            let lookup = {
                let db = app.db.lock().map_err(|_| unauthorized())?;
                db.query_row(
                    "SELECT p.id,p.account_id,p.passkey_json,u.user_handle,a.disabled<>0
                     FROM auth_passkeys p
                     JOIN auth_accounts a ON a.id=p.account_id
                     JOIN auth_passkey_users u ON u.account_id=a.id
                     WHERE p.credential_id=?1",
                    [&cred_id_b64],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, String>(3)?,
                            row.get::<_, bool>(4)?,
                        ))
                    },
                )
                .optional()
                .map_err(crate::db_error)?
            };
            let Some((row_id, account_id, raw_passkey, stored_handle, disabled)) = lookup else {
                return Err(ApiError(
                    StatusCode::UNAUTHORIZED,
                    MSG_PASSKEY_NOT_FOUND.into(),
                ));
            };
            if stored_handle != user_uuid.to_string() {
                return Err(ApiError(
                    StatusCode::UNAUTHORIZED,
                    MSG_PASSKEY_VERIFICATION_FAILED.into(),
                ));
            }
            if disabled {
                return Err(unauthorized());
            }
            let passkey: Passkey = serde_json::from_str(&raw_passkey).map_err(|_| {
                ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Corrupt passkey credential".into(),
                )
            })?;
            let state: DiscoverableAuthentication =
                serde_json::from_str(&consumed.state_json).map_err(|_| {
                    ApiError(StatusCode::UNAUTHORIZED, MSG_INVALID_CHALLENGE.into())
                })?;
            let auth_result = webauthn
                .finish_discoverable_authentication_v2(&credential, state, &passkey)
                .map_err(|_| {
                    ApiError(
                        StatusCode::UNAUTHORIZED,
                        MSG_PASSKEY_VERIFICATION_FAILED.into(),
                    )
                })?;
            (row_id, account_id, passkey, auth_result)
        } else {
            let expected_account = consumed.account_id.ok_or_else(|| {
                ApiError(StatusCode::UNAUTHORIZED, MSG_INVALID_CHALLENGE.into())
            })?;
            let cred_id_b64 = encode_cred_id(credential.get_credential_id());
            let lookup = {
                let db = app.db.lock().map_err(|_| unauthorized())?;
                db.query_row(
                    "SELECT p.id,p.passkey_json,a.disabled<>0
                     FROM auth_passkeys p
                     JOIN auth_accounts a ON a.id=p.account_id
                     WHERE p.credential_id=?1 AND p.account_id=?2",
                    params![cred_id_b64, expected_account],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, bool>(2)?,
                        ))
                    },
                )
                .optional()
                .map_err(crate::db_error)?
            };
            let Some((row_id, raw_passkey, disabled)) = lookup else {
                return Err(ApiError(
                    StatusCode::UNAUTHORIZED,
                    MSG_PASSKEY_NOT_FOUND.into(),
                ));
            };
            if disabled {
                return Err(unauthorized());
            }
            let passkey: Passkey = serde_json::from_str(&raw_passkey).map_err(|_| {
                ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Corrupt passkey credential".into(),
                )
            })?;
            let state: PasskeyAuthentication =
                serde_json::from_str(&consumed.state_json).map_err(|_| {
                    ApiError(StatusCode::UNAUTHORIZED, MSG_INVALID_CHALLENGE.into())
                })?;
            let auth_result = webauthn
                .finish_passkey_authentication(&credential, &state)
                .map_err(|_| {
                    ApiError(
                        StatusCode::UNAUTHORIZED,
                        MSG_PASSKEY_VERIFICATION_FAILED.into(),
                    )
                })?;
            (row_id, expected_account, passkey, auth_result)
        };
        if !auth_result.user_verified() {
            return Err(ApiError(
                StatusCode::UNAUTHORIZED,
                MSG_PASSKEY_VERIFICATION_FAILED.into(),
            ));
        }
        let _ = passkey.update_credential(&auth_result);
        let updated_json = serde_json::to_string(&passkey).map_err(|_| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to serialize passkey".into(),
            )
        })?;
        let mut db = app.db.lock().map_err(|_| unauthorized())?;
        let tx = db.transaction().map_err(crate::db_error)?;
        let active: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM auth_accounts a JOIN auth_passkeys p ON p.account_id=a.id WHERE a.id=?1 AND a.disabled=0 AND p.id=?2)",
                params![account_id, row_id],
                |row| row.get(0),
            )
            .map_err(crate::db_error)?;
        if !active {
            return Err(unauthorized());
        }
        tx.execute(
            "UPDATE auth_passkeys SET passkey_json=?1,backed_up=?2,last_used_at=?3 WHERE id=?4 AND account_id=?5",
            params![
                updated_json,
                if auth_result.backup_state() { 1 } else { 0 },
                now(),
                row_id,
                account_id,
            ],
        )
        .map_err(crate::db_error)?;
        event(&tx, "passkey_login", Some(account_id))?;
        let (out, cookies) = session_from(
            &tx,
            account_id,
            None,
            if native { "device" } else { "browser" },
            &device_name,
            if native { Some("native") } else { None },
        )?;
        tx.commit().map_err(crate::db_error)?;
        Ok((out, cookies))
    })
    .await;
    match result {
        Ok(Ok((body, cookies))) => response(body, cookies),
        Ok(Err(error)) => auth_error(error),
        Err(_) => auth_error(ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Authentication worker failed".into(),
        )),
    }
}

fn parse_password_login_enabled(v: &Value) -> Result<bool, ApiError> {
    let enabled = v.get("enabled").and_then(Value::as_bool);
    let disabled = v.get("password_login_disabled").and_then(Value::as_bool);
    match (enabled, disabled) {
        (Some(en), Some(dis)) if en == dis => Err("Conflicting password login flags".into()),
        (Some(en), _) => Ok(en),
        (None, Some(dis)) => Ok(!dis),
        (None, None) => Err("Missing enabled flag".into()),
    }
}

async fn set_password_login(
    State(app): State<App>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    Json(v): Json<Value>,
) -> Response {
    if let Err(error) = check_authenticated_origin(&headers) {
        return auth_error(error);
    }
    let (account_id, session_id) = match account_and_session(&principal) {
        Ok(pair) => pair,
        Err(error) => return auth_error(error),
    };
    if let Err(resp) = enforce_limits(
        &app,
        "/auth/password-login",
        &format!("account-{account_id}"),
        100,
        20,
    )
    .await
    {
        return resp;
    }
    let enabled = match parse_password_login_enabled(&v) {
        Ok(enabled) => enabled,
        Err(error) => return auth_error(error),
    };
    if !enabled {
        let result = tokio::task::spawn_blocking(move || {
            let mut db = app.db.lock().map_err(|_| unauthorized())?;
            let tx = db.transaction().map_err(crate::db_error)?;
            principal.validate_scope(&tx)?;
            crate::kids::require_parent(&tx, &principal)?;
            let passkey_count: i64 = tx
                .query_row(
                    "SELECT count(*) FROM auth_passkeys WHERE account_id=?1",
                    [account_id],
                    |row| row.get(0),
                )
                .map_err(crate::db_error)?;
            if passkey_count < 1 {
                return Err(ApiError(StatusCode::CONFLICT, MSG_PASSKEY_REQUIRED.into()));
            }
            let recovery_hash: String = tx
                .query_row(
                    "SELECT recovery_hash FROM auth_accounts WHERE id=?1 AND disabled=0",
                    [account_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(crate::db_error)?
                .ok_or_else(unauthorized)?;
            if recovery_hash.trim().is_empty() {
                return Err(ApiError(
                    StatusCode::CONFLICT,
                    MSG_RECOVERY_CODE_REQUIRED.into(),
                ));
            }
            require_passkey_step_up(&tx, &session_id)?;
            tx.execute(
                "UPDATE auth_accounts SET password_hash='',password_login_disabled=1 WHERE id=?1",
                [account_id],
            )
            .map_err(crate::db_error)?;
            event(&tx, "password_login_disabled", Some(account_id))?;
            tx.commit().map_err(crate::db_error)?;
            Ok(json!({
                "password_login": false,
                "password_login_disabled": true,
            }))
        })
        .await;
        return match result {
            Ok(Ok(body)) => response(body, None),
            Ok(Err(error)) => auth_error(error),
            Err(_) => auth_error(ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Authentication worker failed".into(),
            )),
        };
    }

    let raw_password = match v
        .get("password")
        .or_else(|| v.get("new_password"))
        .and_then(Value::as_str)
    {
        Some(p) if !p.is_empty() && p.len() <= 256 => {
            if p.len() < 12 {
                return auth_error(ApiError(
                    StatusCode::BAD_REQUEST,
                    MSG_PASSWORD_TOO_SHORT.into(),
                ));
            }
            p.to_owned()
        }
        _ => return auth_error("Missing password".into()),
    };

    let precheck = {
        let app_clone = app.clone();
        let principal_clone = principal.clone();
        let session_clone = session_id.clone();
        tokio::task::spawn_blocking(move || {
            let db = app_clone.db.lock().map_err(|_| unauthorized())?;
            principal_clone.validate_scope(&db)?;
            crate::kids::require_parent(&db, &principal_clone)?;
            require_passkey_step_up(&db, &session_clone)?;
            Ok(())
        })
        .await
    };
    match precheck {
        Ok(Ok(())) => {}
        Ok(Err(error)) => return auth_error(error),
        Err(_) => {
            return auth_error(ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Authentication worker failed".into(),
            ))
        }
    }

    let permit = match acquire_auth_cpu(true, &AUTH_CPU, Duration::from_secs(2)).await {
        Ok(permit) => permit,
        Err(error) => return auth_error(error),
    };
    let hashed = tokio::task::spawn_blocking(move || {
        let out = hash_password(&raw_password);
        drop(permit);
        out
    })
    .await;
    let password_hash = match hashed {
        Ok(Ok(hash)) => hash,
        Ok(Err(error)) => return auth_error(error),
        Err(_) => {
            return auth_error(ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Authentication worker failed".into(),
            ))
        }
    };

    let commit = tokio::task::spawn_blocking(move || {
        let mut db = app.db.lock().map_err(|_| unauthorized())?;
        let tx = db.transaction().map_err(crate::db_error)?;
        principal.validate_scope(&tx)?;
        crate::kids::require_parent(&tx, &principal)?;
        require_passkey_step_up(&tx, &session_id)?;
        tx.execute(
            "UPDATE auth_accounts SET password_hash=?1,password_login_disabled=0 WHERE id=?2",
            params![password_hash, account_id],
        )
        .map_err(crate::db_error)?;
        event(&tx, "password_login_enabled", Some(account_id))?;
        tx.commit().map_err(crate::db_error)?;
        Ok(json!({
            "password_login": true,
            "password_login_disabled": false,
        }))
    })
    .await;
    match commit {
        Ok(Ok(body)) => response(body, None),
        Ok(Err(error)) => auth_error(error),
        Err(_) => auth_error(ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Authentication worker failed".into(),
        )),
    }
}
