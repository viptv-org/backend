use super::*;
use axum::{
    extract::OriginalUri,
    http::{HeaderMap, Method},
    Json,
};

async fn enforce_rate_limit(
    app: App,
    bucket: String,
    limit: i64,
) -> Result<(), (ApiError, Option<i64>)> {
    match tokio::task::spawn_blocking(move || {
        let db = app.db.lock().map_err(|_| (unauthorized(), None))?;
        rate(&db, &bucket, limit).map_err(|error| (error, Some(retry_after(&db, &bucket))))
    })
    .await
    {
        Ok(Ok(())) => Ok(()),
        Ok(Err(pair)) => Err(pair),
        Err(_) => Err((
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Authentication admission worker failed".into(),
            ),
            None,
        )),
    }
}

pub(crate) async fn action(
    State(app): State<App>,
    OriginalUri(uri): OriginalUri,
    p: Option<Extension<Principal>>,
    method: Method,
    h: HeaderMap,
    Json(v): Json<Value>,
) -> Response {
    let raw_path = uri
        .path()
        .strip_prefix("/api")
        .unwrap_or(uri.path())
        .to_owned();
    let mut v = v;
    let path = match canonical(&raw_path, &mut v) {
        Ok(path) => path,
        Err(error) => return auth_error(error),
    };
    let path = if method == Method::PATCH && path == "/auth/account" {
        "/auth/identity".to_owned()
    } else {
        path
    };
    if matches!(
        path.as_str(),
        "/auth/register"
            | "/auth/device/register"
            | "/auth/login"
            | "/auth/device/login"
            | "/auth/recover"
    ) && !h.contains_key(header::ORIGIN)
    {
        return auth_error(forbidden());
    }
    if let Err(error) = if device_path(&path) {
        device_origin(&h)
    } else {
        origin(&h)
    } {
        return auth_error(error);
    }
    let global_bucket = format!("auth:global:{path}");
    let global_limit = endpoint_global_limit(&path);
    if let Err((error, retry_seconds)) =
        enforce_rate_limit(app.clone(), global_bucket, global_limit).await
    {
        return auth_error_with_retry(error, retry_seconds);
    }
    let subject = if matches!(
        path.as_str(),
        "/auth/login"
            | "/auth/device/login"
            | "/auth/recover"
            | "/auth/register"
            | "/auth/device/register"
    ) {
        username(&v).unwrap_or_else(|_| "invalid-user".into())
    } else if path.contains("device/token") {
        v.get("device_code")
            .or_else(|| v.get("device_token"))
            .and_then(Value::as_str)
            .unwrap_or("invalid-device")
            .into()
    } else if path.contains("device/refresh") {
        v.get("refresh_token")
            .and_then(Value::as_str)
            .unwrap_or("invalid-refresh")
            .into()
    } else if path.contains("device/code") {
        v.get("device_name")
            .and_then(Value::as_str)
            .unwrap_or("unnamed-device")
            .into()
    } else if let Some(account_id) = p.as_ref().and_then(|principal| principal.0.account_id()) {
        format!("account-{account_id}")
    } else {
        "anonymous".into()
    };
    let bucket = format!("auth:subject:{}:{}", path, hash(&subject));
    let subject_limit = if registers(&path) {
        5
    } else if path.contains("lookup") || path.contains("token") {
        120
    } else {
        30
    };
    if let Err((error, retry_seconds)) = enforce_rate_limit(app.clone(), bucket, subject_limit).await {
        return auth_error_with_retry(error, retry_seconds);
    }
    if path == "/auth/account" {
        return super::delete_account(app, p, v).await;
    }
    let expensive = matches!(
        path.as_str(),
        "/auth/register"
            | "/auth/device/register"
            | "/auth/login"
            | "/auth/device/login"
            | "/auth/recover"
            | "/auth/password"
    );
    let permit =
        match acquire_auth_cpu(expensive, &app.auth_cpu_gate, std::time::Duration::from_secs(2)).await {
            Ok(permit) => permit,
            Err(error) => return auth_error(error),
        };
    let caches = app.caches.clone();
    let is_pooled = app.read_pool.is_pooled();
    let principal_account = p.as_ref().and_then(|value| value.0.account_id());
    let result = tokio::task::spawn_blocking(move || {
        let snapshot = {
            let db = app.db.lock().map_err(|_| (unauthorized(), None))?;
            if let Some(bucket) =
                failure_bucket(&db, &path, &v, principal_account).map_err(|e| (e, None))?
            {
                super::lockout::check(&db, &bucket)?;
            }
            if path == "/auth/refresh" {
                super::renewal::browser_answer_arrived(&db, &h).map_err(|e| (e, None))?;
            }
            login_snapshot(&db, &path, &v, p.as_ref().and_then(|value| value.0.account_id()))
                .map_err(|e| (e, None))?
        };
        let prepared = prepare_auth(&path, &v, snapshot).map_err(|e| (e, None))?;
        if path == "/auth/profile" {
            if let Some(principal) = p.as_ref() {
                crate::kids::profile_pin::leave_gate(&app, &principal.0, &v)?;
            }
        }
        drop(permit);
        let mut db = app.db.lock().map_err(|_| (unauthorized(), None))?;
        let tx = db.transaction().map_err(|e| (crate::db_error(e), None))?;
        let lock_bucket =
            failure_bucket(&tx, &path, &v, principal_account).map_err(|e| (e, None))?;
        if let Some(bucket) = &lock_bucket {
            super::lockout::check(&tx, bucket)?;
        }
        let authority = match p.as_ref() {
            Some(principal) => principal.0.validate_scope(&tx),
            None => Ok(()),
        };
        let result = authority
            .and_then(|()| dispatch_prepared(&tx, &path, p.map(|p| p.0), &h, &v, &prepared))
            .and_then(|result| {
                if registers(&path) {
                    let account = result.0["account_id"].as_i64().ok_or_else(unauthorized)?;
                    seed_cinemeta(&tx, app.secret_vault.as_deref(), account)?;
                }
                if let Some(bucket) = &lock_bucket {
                    super::lockout::clear(&tx, bucket)?;
                }
                Ok(result)
            });
        match finish(tx, result) {
            Ok(result) => Ok(result),
            Err(e) if super::totp::is_challenge(&e) => Err((e, None)),
            Err(e) => {
                event(&db, "auth_rejected", None).map_err(|e| (e, None))?;
                if let Some(bucket) = lock_bucket.filter(|_| wrong_secret(&path, &e)) {
                    if let Some(retry) =
                        super::lockout::record_failure(&db, &bucket).map_err(|e| (e, None))?
                    {
                        return Err((super::lockout::locked(retry), Some(retry)));
                    }
                }
                Err((e, None))
            }
        }
    })
    .await;
    match result {
        Ok(Ok((v, c))) => {
            if is_pooled {
                let account_id = v["account_id"]
                    .as_i64()
                    .or_else(|| v["account_id"].as_str().and_then(|s| s.parse().ok()))
                    .or(principal_account);
                caches.invalidate_scope(account_id, None);
            }
            response(v, c)
        }
        Ok(Err((e, retry))) => auth_error_with_retry(e, retry),
        Err(_) => ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Authentication worker failed".into(),
        )
        .into_response(),
    }
}

fn finish<T>(tx: rusqlite::Transaction<'_>, result: Result<T, ApiError>) -> Result<T, ApiError> {
    let kept = match &result {
        Ok(_) => true,
        Err(e) => super::totp::is_challenge(e) || e.1 == "Refresh token reuse detected",
    };
    if kept {
        tx.commit().map_err(crate::db_error)?;
    }
    result
}

fn failure_bucket(
    db: &Connection,
    path: &str,
    v: &Value,
    account: Option<i64>,
) -> Result<Option<String>, ApiError> {
    match path {
        "/auth/login" | "/auth/device/login" | "/auth/recover" => username(v)
            .ok()
            .map(|name| super::lockout::sign_in_bucket(db, &name))
            .transpose(),
        "/auth/password" => Ok(account.map(super::lockout::account_bucket)),
        _ => Ok(None),
    }
}

fn wrong_secret(path: &str, error: &ApiError) -> bool {
    match path {
        "/auth/password" => {
            error.0 == StatusCode::BAD_REQUEST && error.1 == MSG_PASSWORD_INCORRECT
        }
        _ => error.0 == StatusCode::UNAUTHORIZED,
    }
}
#[cfg(test)]
pub(crate) fn dispatch(
    db: &Connection,
    path: &str,
    p: Option<Principal>,
    h: &HeaderMap,
    v: &Value,
    _fixture_token: &str,
) -> Result<(Value, Option<(String, String)>), ApiError> {
    let prepared = prepare_auth(
        path,
        v,
        login_snapshot(db, path, v, p.as_ref().and_then(|value| value.account_id()))?,
    )?;
    dispatch_prepared(db, path, p, h, v, &prepared)
}

fn registers(path: &str) -> bool {
    matches!(path, "/auth/register" | "/auth/device/register")
}
fn ends_only_the_callers_session(path: &str, principal: &Principal, v: &Value) -> bool {
    match path {
        "/auth/logout" => true,
        "/auth/device/revoke" | "/auth/device/revoke-own" => v
            .get("session_id")
            .and_then(Value::as_str)
            .is_none_or(|target| principal.session_id() == Some(target)),
        _ => false,
    }
}
pub(crate) fn dispatch_prepared(
    db: &Connection,
    path: &str,
    p: Option<Principal>,
    h: &HeaderMap,
    v: &Value,
    prepared: &PreparedAuth,
) -> Result<(Value, Option<(String, String)>), ApiError> {
    if let Some(ref principal) = p {
        if path != "/auth/profile" && !ends_only_the_callers_session(path, principal, v) {
            crate::kids::require_parent(db, principal)?;
        }
    }
    match path {
        "/auth/password" => {
            let principal = p.as_ref().ok_or_else(unauthorized)?;
            let Principal::Account {
                account_id,
                profile_id,
                ..
            } = principal;
            let stored: Option<(String, bool)> = db
                .query_row(
                    "SELECT password_hash,password_login_disabled<>0 FROM auth_accounts WHERE id=?1 AND disabled=0",
                    params![account_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
                .map_err(crate::db_error)?;
            if stored.as_ref().is_some_and(|(_, disabled)| *disabled) {
                return Err(ApiError(StatusCode::FORBIDDEN, MSG_PASSKEY_ONLY.into()));
            }
            let stored_hash = stored.map(|(hash, _)| hash);
            if !prepared.login_valid || stored_hash.as_deref() != prepared.login_hash.as_deref() {
                return Err(ApiError(
                    StatusCode::BAD_REQUEST,
                    MSG_PASSWORD_INCORRECT.into(),
                ));
            }
            let password_hash = prepared.new_hash.as_ref().ok_or_else(unauthorized)?;
            let session_id = p
                .as_ref()
                .and_then(|value| value.session_id())
                .ok_or_else(unauthorized)?;
            let access_expires: i64 = db
                .query_row(
                    "SELECT access_expires FROM auth_sessions WHERE id=?1",
                    [session_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(crate::db_error)?
                .ok_or_else(unauthorized)?;
            db.execute(
                "UPDATE auth_accounts SET password_hash=?1 WHERE id=?2",
                params![password_hash, account_id],
            )
            .map_err(crate::db_error)?;
            super::renewal::forget_exchanged(db, *account_id)?;
            event(db, "password_changed", Some(*account_id))?;
            let csrf_token = issue_csrf(db, session_id)?;
            Ok((
                json!({
                    "session_id": session_id,
                    "account_id": account_id,
                    "profile_id": profile_id,
                    "expires_in": (access_expires - now()).max(0),
                    "csrf_token": csrf_token
                }),
                None,
            ))
        }
        "/auth/recovery-codes" => {
            let principal = p.as_ref().ok_or_else(unauthorized)?;
            let account_id = principal.account_id().ok_or_else(forbidden)?;
            super::passkeys::require_step_up(db, principal.session_id().ok_or_else(unauthorized)?)?;
            let recovery = token();
            db.execute(
                "UPDATE auth_accounts SET recovery_hash=?1,recovery_generated_at=?2 WHERE id=?3",
                params![hash(&recovery), now(), account_id],
            )
            .map_err(crate::db_error)?;
            event(db, "recovery_codes_regenerated", Some(account_id))?;
            Ok((json!({"recovery_codes": [recovery]}), None))
        }
        "/auth/identity" => {
            let principal = p.as_ref().ok_or_else(unauthorized)?;
            Ok((super::account_identity::update(db, principal, v)?, None))
        }
        "/auth/register" | "/auth/device/register" => {
            if !registration_enabled(db)? {
                return Err(ApiError(
                    StatusCode::FORBIDDEN,
                    MSG_REGISTRATION_DISABLED.into(),
                ));
            }
            let native = path == "/auth/device/register";
            let username = username(v)?;
            let display_name = v
                .get("display_name")
                .or_else(|| v.get("name"))
                .and_then(Value::as_str)
                .unwrap_or(&username)
                .trim();
            if display_name.is_empty() || display_name.len() > 80 {
                return Err("Invalid name".into());
            }
            let installation = super::installations::client_device_id(v)?;
            let device_name = if native {
                let name = v["device_name"].as_str().unwrap_or("VIPTV").trim();
                if name.is_empty() || name.len() > 100 {
                    return Err("Invalid device name".into());
                }
                name.to_owned()
            } else {
                super::installations::browser_name(v)?
            };
            let password_hash = prepared.new_hash.as_ref().ok_or_else(unauthorized)?;
            let recovery = token();
            let inserted = db.execute(
                "INSERT OR IGNORE INTO auth_accounts(username,name,password_hash,role,recovery_hash,recovery_generated_at,created_at) VALUES(?1,?2,?3,'member',?4,?5,?5)",
                params![username,display_name,password_hash,hash(&recovery),now()],
            ).map_err(crate::db_error)?;
            if inserted != 1 {
                return Err(ApiError(StatusCode::CONFLICT, MSG_USERNAME_TAKEN.into()));
            }
            let id = db.last_insert_rowid();
            event(db, "account_registered", Some(id))?;
            let (mut out, cookies) = session_from(
                db,
                id,
                None,
                if native { "device" } else { "browser" },
                &device_name,
                if native { Some("native") } else { None },
                installation.as_deref(),
            )?;
            out["recovery_code"] = json!(recovery);
            out["recovery_codes"] = json!([out["recovery_code"].clone()]);
            out["profile_id"] = Value::Null;
            out["profiles"] = json!([]);
            Ok((out, cookies))
        }
        "/auth/admin/settings" => {
            p.as_ref().ok_or_else(unauthorized)?.require_owner()?;
            Ok((update_server_settings(db, v)?, None))
        }
        "/auth/login" | "/auth/device/login" | "/auth/recover" => {
            let name = username(v)?;
            let installation = super::installations::client_device_id(v)?;
            let row = db
                .query_row(
                    "SELECT id,password_hash,recovery_hash,password_login_disabled<>0 FROM auth_accounts WHERE username=?1 AND disabled=0",
                    [name],
                    |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, bool>(3)?,
                        ))
                    },
                )
                .optional()
                .map_err(crate::db_error)?;
            let recover = path.ends_with("recover");
            if !recover && row.as_ref().is_some_and(|(_, _, _, disabled)| *disabled) {
                return Err(ApiError(StatusCode::FORBIDDEN, MSG_PASSKEY_ONLY.into()));
            }
            let valid = if let Some((_, pass, rc, _)) = &row {
                if recover {
                    constant_eq(&hash(field(v, "recovery_code", 256)?), rc)
                } else {
                    prepared.login_valid && prepared.login_hash.as_deref() == Some(pass.as_str())
                }
            } else {
                false
            };
            if !valid {
                return Err(unauthorized());
            }
            let (id, password_hash, _, _) = row.unwrap();
            let native = path == "/auth/device/login";
            let device_name = if native {
                let name = v["device_name"].as_str().unwrap_or("VIPTV Android").trim();
                if name.is_empty() || name.len() > 100 {
                    return Err("Invalid device name".into());
                }
                name.to_owned()
            } else {
                super::installations::browser_name(v)?
            };
            if !recover {
                super::totp::challenge(
                    db,
                    id,
                    &password_hash,
                    if native { "device" } else { "browser" },
                    &device_name,
                    installation.as_deref(),
                )?;
            }
            let recovery = if recover {
                let pass = prepared.new_hash.as_ref().ok_or_else(unauthorized)?;
                let rc = token();
                db.execute(
                    "UPDATE auth_accounts SET password_hash=?1,recovery_hash=?2,recovery_generated_at=?3 WHERE id=?4",
                    params![pass, hash(&rc), now(), id],
                )
                .map_err(crate::db_error)?;
                super::passkeys::clear_on_recovery(db, id)?;
                db.execute("DELETE FROM auth_sessions WHERE account_id=?1", [id])
                    .map_err(crate::db_error)?;
                db.execute("DELETE FROM auth_pairings WHERE account_id=?1", [id])
                    .map_err(crate::db_error)?;
                super::totp::clear(db, id)?;
                Some(rc)
            } else {
                None
            };
            event(
                db,
                if recover {
                    "account_recovered"
                } else {
                    "login"
                },
                Some(id),
            )?;
            let (mut out, c) = session_from(
                db,
                id,
                None,
                if native { "device" } else { "browser" },
                &device_name,
                if native { Some("native") } else { None },
                installation.as_deref(),
            )?;
            if let Some(rc) = recovery {
                out["recovery_code"] = json!(rc);
                out["recovery_codes"] = json!([out["recovery_code"].clone()]);
            }
            Ok((out, c))
        }
        "/auth/refresh" | "/auth/device/refresh" => {
            let device = path.contains("device");
            let supplied = if device {
                field(v, "refresh_token", 256)?
            } else {
                cookie(h, "viptv_refresh").ok_or_else(unauthorized)?
            };
            let supplied = hash(supplied);
            let kind = if device { "device" } else { "browser" };
            let unused = super::renewal::unused_successor(db, &supplied, kind)?;
            let used=db.query_row("SELECT family,csrf_hash FROM auth_refresh_used WHERE hash=?1 AND kind=?2 AND expires>?3",params![supplied,kind,now()],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).optional().map_err(crate::db_error)?;
            if let Some((family, c)) = used.filter(|_| unused.is_none()) {
                if !device {
                    csrf_for_session(db, h, &family, &c)?;
                }
                db.execute("DELETE FROM auth_sessions WHERE id=?1", [family])
                    .map_err(crate::db_error)?;
                event(db, "refresh_replay", None)?;
                return Err(ApiError(
                    StatusCode::UNAUTHORIZED,
                    "Refresh token reuse detected".into(),
                ));
            }
            db.execute("DELETE FROM auth_refresh_used WHERE expires<=?1", [now()])
                .map_err(crate::db_error)?;
            let row=db.query_row("SELECT s.id,s.account_id,s.profile_id,s.csrf_hash,s.device_name,s.origin FROM auth_sessions s JOIN auth_accounts a ON a.id=s.account_id WHERE s.refresh_hash=?1 AND s.refresh_expires>?2 AND s.kind=?3 AND a.disabled=0",params![unused.as_ref().map_or(&supplied,|unused|&unused.successor),now(),kind],|r|Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?,r.get::<_,Option<i64>>(2)?,r.get::<_,String>(3)?,r.get::<_,String>(4)?,r.get::<_,Option<String>>(5)?))).optional().map_err(crate::db_error)?.ok_or_else(unauthorized)?;
            if !device {
                csrf_for_session(db, h, &row.0, &row.3)?;
            }
            let exchanged = unused.as_ref().map_or(&supplied, |unused| &unused.exchanged);
            for retired in unused.iter().map(|unused| &unused.successor).chain([&supplied]) {
                db.execute(
                    "INSERT OR REPLACE INTO auth_refresh_used(hash,family,account_id,csrf_hash,kind,expires,answer_to) VALUES(?1,?2,?3,?4,?5,?6,?7)",
                    params![
                        retired,
                        row.0,
                        row.1,
                        row.3,
                        kind,
                        now() + REFRESH,
                        (!device && retired != exchanged).then_some(exchanged)
                    ],
                )
                .map_err(crate::db_error)?;
            }
            db.execute(
                "DELETE FROM auth_refresh_used WHERE family=?1 AND rowid NOT IN(SELECT rowid FROM auth_refresh_used WHERE family=?1 ORDER BY expires DESC,rowid DESC LIMIT ?2)",
                params![row.0, MAX_REFRESH_TOMBSTONES_PER_FAMILY],
            )
            .map_err(crate::db_error)?;
            db.execute(
                "DELETE FROM auth_refresh_used WHERE account_id=?1 AND rowid NOT IN(SELECT rowid FROM auth_refresh_used WHERE account_id=?1 ORDER BY expires DESC,rowid DESC LIMIT ?2)",
                params![row.1, MAX_REFRESH_TOMBSTONES_PER_ACCOUNT],
            )
            .map_err(crate::db_error)?;
            let tombstones: i64 = db
                .query_row("SELECT count(*) FROM auth_refresh_used", [], |item| {
                    item.get(0)
                })
                .map_err(crate::db_error)?;
            if tombstones > MAX_REFRESH_TOMBSTONES {
                db.execute(
                    "DELETE FROM auth_refresh_used WHERE rowid IN(SELECT rowid FROM auth_refresh_used ORDER BY expires,rowid LIMIT ?1)",
                    [tombstones - MAX_REFRESH_TOMBSTONES],
                )
                .map_err(crate::db_error)?;
            }
            let access = token();
            let refresh = token();
            let refresh_expires = refresh_expiry(kind, row.5.as_deref(), now());
            super::renewal::remember_exchanged(db, &row.0, exchanged, &hash(&refresh))?;
            db.execute(
                "UPDATE auth_sessions SET access_hash=?1,refresh_hash=?2,access_expires=?3,refresh_expires=?4 WHERE id=?5",
                params![hash(&access),hash(&refresh),now()+ACCESS,refresh_expires,row.0],
            ).map_err(crate::db_error)?;
            event(db, if unused.is_some() { "session_rotated_again" } else { "session_rotated" }, Some(row.1))?;
            let mut out = json!({"session_id":row.0,"account_id":row.1,"profile_id":row.2,"expires_in":ACCESS});
            if device {
                out["access_token"] = json!(access);
                out["refresh_token"] = json!(refresh);
                Ok((out, None))
            } else {
                out["csrf_token"] = json!(issue_csrf(db, &row.0)?);
                Ok((out, Some((access, refresh))))
            }
        }
        _ => dispatch_profiles(db, path, p, h, v, prepared),
    }
}

/// Perform inline refresh rotation for `POST /api/v4/boot` using the exact same
/// token rotation, replay tombstone, and cookie semantics as `/auth/refresh` and
/// `/auth/device/refresh`.
pub(crate) fn refresh_for_boot(
    db: &mut Connection,
    h: &HeaderMap,
    device: bool,
    refresh_token: Option<&str>,
) -> Result<(Value, Option<(String, String)>), ApiError> {
    let path = if device {
        "/auth/device/refresh"
    } else {
        "/auth/refresh"
    };
    let body = match refresh_token {
        Some(rt) => json!({ "refresh_token": rt }),
        None => json!({}),
    };
    if !device {
        super::renewal::browser_answer_arrived(db, h)?;
    }
    let tx = db.transaction().map_err(crate::db_error)?;
    let prepared = PreparedAuth::default();
    let result = dispatch_prepared(&tx, path, None, h, &body, &prepared);
    finish(tx, result)
}

pub(crate) fn boot_cookie_headers(access: &str, refresh: &str) -> Result<Vec<axum::http::HeaderValue>, ApiError> {
    let cookies = [
        format!(
            "viptv_session={access}; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age={ACCESS}"
        ),
        format!(
            "viptv_refresh={refresh}; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age={REFRESH}"
        ),
    ];
    cookies
        .into_iter()
        .map(|c| axum::http::HeaderValue::from_str(&c).map_err(|_| ApiError::from("Invalid cookie")))
        .collect()
}
