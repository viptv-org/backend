use super::*;
use axum::{
    http::{HeaderMap, HeaderValue, Method},
    Json,
};

pub(crate) fn unauthorized() -> ApiError {
    ApiError(StatusCode::UNAUTHORIZED, "Unauthorized".into())
}
pub(crate) fn forbidden() -> ApiError {
    ApiError(StatusCode::FORBIDDEN, "Forbidden".into())
}
// Compared by value: a &str const pattern matches the reference, not the text.
const EXPOSED_CODES: [&str; 34] = [
    MSG_AUTHORIZATION_PENDING,
    MSG_ACCESS_DENIED,
    MSG_EXPIRED_TOKEN,
    CODE_ACCOUNT_DELETE_REJECTED,
    CODE_PARENT_PIN_INCORRECT,
    CODE_LAST_OWNER,
    CODE_ACCOUNT_SESSION_REQUIRED,
    CODE_OWNER_REQUIRED,
    CODE_PASSWORD_INCORRECT,
    CODE_PASSWORD_TOO_SHORT,
    CODE_STEP_UP_REQUIRED,
    CODE_PASSKEY_ONLY,
    CODE_PASSKEY_REQUIRED,
    CODE_RECOVERY_CODE_REQUIRED,
    CODE_LAST_PASSKEY_REQUIRED,
    CODE_PASSKEY_LIMIT_REACHED,
    CODE_PASSKEY_ALREADY_REGISTERED,
    CODE_PASSKEY_NOT_FOUND,
    CODE_CHALLENGE_EXPIRED,
    CODE_INVALID_CHALLENGE,
    CODE_INVALID_PASSKEY_NAME,
    CODE_PASSKEY_VERIFICATION_FAILED,
    CODE_WEBAUTHN_NOT_CONFIGURED,
    "leave_pin_required",
    "leave_pin_invalid",
    "name_required",
    "name_too_long",
    "username_required",
    "username_invalid",
    "username_too_long",
    "username_change_limited",
    "device_not_found",
    CODE_USERNAME_TAKEN,
    CODE_REGISTRATION_DISABLED,
];
pub(crate) fn auth_error(error: ApiError) -> Response {
    auth_error_with_retry(error, None)
}
pub(crate) fn auth_error_with_retry(error: ApiError, retry_after: Option<i64>) -> Response {
    if error.is_structured() {
        let mut r = error.into_response();
        r.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        if let Some(seconds) = retry_after {
            r.headers_mut().insert(
                header::RETRY_AFTER,
                HeaderValue::from_str(&seconds.to_string()).unwrap(),
            );
        }
        return r;
    }
    let code = if error.1 == MSG_PARENT_REQUIRED {
        "parent_required"
    } else if error.1 == "Refresh token reuse detected" {
        "refresh_reuse"
    } else if let Some(code) = error
        .api_error_code()
        .filter(|code| EXPOSED_CODES.contains(code))
    {
        code
    } else {
        match error.0 {
            StatusCode::UNAUTHORIZED => "unauthorized",
            StatusCode::FORBIDDEN => "forbidden",
            StatusCode::CONFLICT => "conflict",
            StatusCode::TOO_MANY_REQUESTS => "rate_limited",
            StatusCode::BAD_REQUEST => "invalid_request",
            _ => "auth_error",
        }
    };
    let mut r = (error.0, Json(json!({"error":error.1,"error_code":code,"code":code}))).into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Some(seconds) = retry_after {
        r.headers_mut().insert(
            header::RETRY_AFTER,
            HeaderValue::from_str(&seconds.to_string()).unwrap(),
        );
    }
    r
}
pub(crate) fn constant_eq(a: &str, b: &str) -> bool {
    let mut d = a.len() ^ b.len();
    for (i, c) in b.bytes().enumerate() {
        d |= (a.as_bytes().get(i).copied().unwrap_or(0) ^ c) as usize;
    }
    d == 0
}
pub(crate) fn bearer(h: &HeaderMap) -> Option<&str> {
    h.get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
}
pub(crate) fn cookie<'a>(h: &'a HeaderMap, name: &str) -> Option<&'a str> {
    h.get(header::COOKIE)?
        .to_str()
        .ok()?
        .split(';')
        .filter_map(|v| v.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v)
}
pub(crate) fn parse_origin(value: &str) -> Result<url::Url, ApiError> {
    let u = url::Url::parse(value).map_err(|_| forbidden())?;
    if u.scheme() != "https"
        || u.host_str().is_none()
        || !u.username().is_empty()
        || u.password().is_some()
        || u.path() != "/"
        || u.query().is_some()
        || u.fragment().is_some()
    {
        return Err(forbidden());
    }
    Ok(u)
}
fn configured_origins() -> Result<Vec<url::Url>, ApiError> {
    match std::env::var("VIPTV_AUTH_ORIGIN") {
        Ok(value) if value.trim().is_empty() => Ok(Vec::new()),
        Ok(value) => value
            .split(',')
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(parse_origin)
            .collect(),
        Err(std::env::VarError::NotPresent) => Ok(Vec::new()),
        Err(_) => Err(forbidden()),
    }
}
pub(crate) fn canonical_origin() -> Result<Option<url::Url>, ApiError> {
    Ok(required_origins()?.into_iter().next())
}
pub(crate) fn required_origins() -> Result<Vec<url::Url>, ApiError> {
    let configured = configured_origins()?;
    if configured.is_empty() && !cfg!(debug_assertions) {
        return Err(ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "VIPTV_AUTH_ORIGIN is required".into(),
        ));
    }
    Ok(configured)
}
pub(crate) fn origin(h: &HeaderMap) -> Result<(), ApiError> {
    check_origin(h, &required_origins()?)
}
pub(crate) fn device_origin(h: &HeaderMap) -> Result<(), ApiError> {
    check_device_origin(h, &required_origins()?)
}
pub(crate) fn device_path(path: &str) -> bool {
    matches!(
        path,
        "/auth/profile"
            | "/auth/logout"
            | "/auth/device/code"
            | "/auth/device/login"
            | "/auth/device/register"
            | "/auth/device/token"
            | "/auth/device/refresh"
            | "/auth/device/revoke"
            | "/auth/device/revoke-own"
    )
}
fn cross_site(h: &HeaderMap) -> bool {
    h.get("sec-fetch-site")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v == "cross-site")
}
enum RequestOrigin {
    Absent,
    Opaque,
    Concrete(url::Origin),
}
fn request_origin(h: &HeaderMap) -> Result<RequestOrigin, ApiError> {
    let Some(value) = h.get(header::ORIGIN) else {
        return Ok(RequestOrigin::Absent);
    };
    let value = value.to_str().map_err(|_| forbidden())?.trim();
    // A packaged Samsung widget runs from file: and sends Origin: null; device flows hold no ambient cookie.
    if value.eq_ignore_ascii_case("null") || value.to_ascii_lowercase().starts_with("file:") {
        return Ok(RequestOrigin::Opaque);
    }
    Ok(RequestOrigin::Concrete(parse_origin(value)?.origin()))
}
fn served_origin(h: &HeaderMap) -> Result<url::Origin, ApiError> {
    let host = h
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(forbidden)?;
    Ok(parse_origin(&format!("https://{host}"))?.origin())
}
pub(crate) fn check_origin(h: &HeaderMap, configured: &[url::Url]) -> Result<(), ApiError> {
    if cross_site(h) {
        return Err(forbidden());
    }
    let origin = match request_origin(h)? {
        RequestOrigin::Absent => return Ok(()),
        RequestOrigin::Opaque => return Err(forbidden()),
        RequestOrigin::Concrete(origin) => origin,
    };
    let allowed: Vec<url::Origin> = if configured.is_empty() {
        vec![served_origin(h)?]
    } else {
        configured.iter().map(|c| c.origin()).collect()
    };
    if allowed.contains(&origin) {
        Ok(())
    } else {
        Err(forbidden())
    }
}
/// A paired device holds a bearer credential, so any origin this server answers on may pair.
pub(crate) fn check_device_origin(h: &HeaderMap, configured: &[url::Url]) -> Result<(), ApiError> {
    let origin = request_origin(h)?;
    if cross_site(h) && !matches!(origin, RequestOrigin::Opaque) {
        return Err(forbidden());
    }
    let RequestOrigin::Concrete(origin) = origin else {
        return Ok(());
    };
    let mut allowed: Vec<url::Origin> = configured.iter().map(|c| c.origin()).collect();
    if let Ok(served) = served_origin(h) {
        allowed.push(served);
    }
    if allowed.contains(&origin) {
        Ok(())
    } else {
        Err(forbidden())
    }
}
pub(crate) fn csrf_for_session(
    db: &Connection,
    h: &HeaderMap,
    session_id: &str,
    primary: &str,
) -> Result<(), ApiError> {
    if !h.contains_key(header::ORIGIN) {
        return Err(forbidden());
    }
    origin(h)?;
    let supplied = h
        .get("x-csrf-token")
        .and_then(|value| value.to_str().ok())
        .ok_or_else(forbidden)?;
    let supplied_hash = hash(supplied);
    if constant_eq(&supplied_hash, primary) {
        return Ok(());
    }
    let valid: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM auth_csrf_tokens WHERE session_id=?1 AND csrf_hash=?2 AND expires>?3)",
        params![session_id,supplied_hash,now()],
        |row| row.get(0),
    ).map_err(crate::db_error)?;
    if valid {
        Ok(())
    } else {
        Err(forbidden())
    }
}
pub(crate) fn issue_csrf(db: &Connection, session_id: &str) -> Result<String, ApiError> {
    db.execute("DELETE FROM auth_csrf_tokens WHERE expires<=?1", [now()])
        .map_err(crate::db_error)?;
    let raw = token();
    db.execute(
        "INSERT INTO auth_csrf_tokens(session_id,csrf_hash,expires,created_at) VALUES(?1,?2,?3,?4)",
        params![session_id, hash(&raw), now() + REFRESH, now()],
    )
    .map_err(crate::db_error)?;
    db.execute(
        "DELETE FROM auth_csrf_tokens WHERE rowid IN(SELECT rowid FROM auth_csrf_tokens WHERE session_id=?1 ORDER BY created_at DESC,rowid DESC LIMIT -1 OFFSET 16)",
        [session_id],
    ).map_err(crate::db_error)?;
    Ok(raw)
}
pub(crate) fn public(path: &str, method: &Method) -> bool {
    let canonical = if path.starts_with("/device/") {
        format!("/auth{path}")
    } else {
        path.to_owned()
    };
    let path = canonical.as_str();
    (method == Method::GET && matches!(path, "/auth/status" | "/auth/device/qr"))
        || (method == Method::POST
            && matches!(
                path,
                "/auth/register"
                    | "/auth/device/register"
                    | "/auth/login"
                    | "/auth/login/totp"
                    | "/auth/device/login"
                    | "/auth/refresh"
                    | "/auth/recover"
                    | "/auth/device/code"
                    | "/auth/device/token"
                    | "/auth/device/refresh"
                    | "/auth/passkeys/login/start"
                    | "/auth/passkeys/login/finish"
                    | "/v4/boot"
            ))
}
#[derive(Clone)]
pub(crate) struct VerifiedAuthContext {
    pub(crate) lease: crate::ResourceLease,
    pub(crate) restricted: bool,
    pub(crate) profile_complete: bool,
}
pub async fn authenticate(State(app): State<App>, mut req: Request, next: Next) -> Response {
    let path = req
        .uri()
        .path()
        .strip_prefix("/api")
        .unwrap_or(req.uri().path());
    if public(path, req.method()) {
        return next.run(req).await;
    }
    if let Some(raw) = crate::gateway::playback::cast::credential(req.headers()) {
        let Some(access) = crate::gateway::playback::cast::access(&app, raw) else {
            return auth_error(unauthorized());
        };
        if !access.allows(req.method(), path) {
            return auth_error(forbidden());
        }
        req.extensions_mut().insert(access.lease.principal.clone());
        req.extensions_mut().insert(access);
        return next.run(req).await;
    }
    let headers = req.headers().clone();
    let method = req.method().clone();
    let operation = crate::gateway::diagnostics::operation(method.as_str(), req.uri().path());
    let activity_app = app.clone();
    // Ultra-fast lock-free-style auth cache path for pooled production DBs (0 spawn_blocking, 0 DB locks!):
    let is_read_method = matches!(method, Method::GET | Method::HEAD | Method::OPTIONS);
    let fast_bearer = bearer(&headers);
    let fast_cookie = if fast_bearer.is_none() {
        cookie(&headers, "viptv_session")
    } else {
        None
    };
    let fast_hit = if app.read_pool.is_pooled() && (fast_bearer.is_some() || (fast_cookie.is_some() && is_read_method)) {
        fast_bearer.or(fast_cookie).and_then(|t| {
            let token_hash = hash(t);
            let s = app.caches.get_session(&token_hash)?;
            if fast_bearer.is_none() && s.kind != "browser" {
                return None;
            }
            let client_label = crate::gateway::diagnostics::client(&headers);
            app.session_activity
                .note_request(&s.session_id, client_label.as_deref().unwrap_or(""));
            let device = (s.session_id.clone(), s.device_name.clone());
            let lease = crate::ResourceLease {
                policy_revision: s.policy_revision,
                principal: s.principal.clone(),
                session_id: Some(s.session_id.clone()),
            };
            let verified = VerifiedAuthContext {
                lease,
                restricted: s.restricted,
                profile_complete: s.profile_presentation_complete,
            };
            Some((s.principal, device, verified))
        })
    } else {
        None
    };

    let result = if let Some(hit) = fast_hit {
        Ok(hit)
    } else {
        tokio::task::spawn_blocking(move || {
            let from_cookie = bearer(&headers).is_none();
            let t = bearer(&headers)
                .or_else(|| cookie(&headers, "viptv_session"))
                .ok_or_else(unauthorized)?;
            let token_hash = hash(t);
            let session = app
                .read_pool
                .with(|db| {
                    let s = crate::db_pool::lookup_session_and_lease(db, &token_hash)?
                        .ok_or_else(unauthorized)?;
                    if from_cookie && s.kind != "browser" {
                        return Err(unauthorized());
                    }
                    if from_cookie && !matches!(method, Method::GET | Method::HEAD | Method::OPTIONS) {
                        csrf_for_session(db, &headers, &s.session_id, &s.csrf_hash)?;
                    }
                    Ok(s)
                })
                .map_err(|_| unauthorized())??;
            if app.read_pool.is_pooled() {
                app.caches.put_session(token_hash, session.clone());
            }
            let client_label = crate::gateway::diagnostics::client(&headers);
            if app.read_pool.is_pooled() {
                app.session_activity
                    .note_request(&session.session_id, client_label.as_deref().unwrap_or(""));
            } else if let Ok(db) = app.db.lock() {
                let prev: Option<(Option<String>, Option<i64>)> = db
                    .prepare_cached("SELECT client,last_request FROM auth_session_activity WHERE session_id=?1")
                    .and_then(|mut s| s.query_row([&session.session_id], |r| Ok((r.get(0)?, r.get(1)?))).optional())
                    .ok()
                    .flatten();
                let (prev_client, prev_last) = prev.unwrap_or((None, None));
                super::session_activity::request_seen(
                    &db,
                    &session.session_id,
                    client_label,
                    prev_client.as_deref(),
                    prev_last,
                );
            }
            let device = (session.session_id.clone(), session.device_name.clone());
            let lease = crate::ResourceLease {
                policy_revision: session.policy_revision,
                principal: session.principal.clone(),
                session_id: Some(session.session_id.clone()),
            };
            let verified = VerifiedAuthContext {
                lease,
                restricted: session.restricted,
                profile_complete: session.profile_presentation_complete,
            };
            Ok((session.principal, device, verified))
        })
        .await
        .unwrap_or_else(|_| Err(unauthorized()))
    };
    match result {
        Ok((p, (session_id, device_name), verified)) => {
            crate::gateway::diagnostics::device(&session_id, &device_name);
            req.extensions_mut().insert(p);
            req.extensions_mut().insert(verified);
            let response = next.run(req).await;
            if operation == "progress_write" && response.status().is_success() {
                super::session_activity::progress_written(activity_app, session_id).await;
            }
            response
        }
        Err(e) => auth_error(e),
    }
}
pub fn router_with_auth(app: App) -> Router<App> {
    router().route_layer(axum::middleware::from_fn_with_state(app, authenticate))
}
pub fn router() -> Router<App> {
    let mut r = Router::new()
        .route("/auth/status", get(status))
        .route("/auth/device/qr", get(device_qr));
    for p in [
        "register",
        "login",
        "refresh",
        "recover",
        "password",
        "recovery-codes",
        "logout",
        "profile",
        "device/login",
        "device/register",
        "device/code",
        "device/lookup",
        "device/approve",
        "device/deny",
        "device/token",
        "device/refresh",
        "device/revoke",
        "device/revoke-own",
    ] {
        r = r.route(&format!("/auth/{p}"), post(action));
    }
    for p in ["me", "accounts", "devices", "events"] {
        r = r.route(&format!("/auth/{p}"), get(info));
    }
    for p in ["code", "token", "refresh", "lookup", "approve", "deny", "revoke-own"] {
        r = r.route(&format!("/device/{p}"), post(action));
    }
    r.route("/auth/sessions", get(info).delete(remove))
        .route("/auth/account", delete(action).patch(action))
        .route("/auth/totp", get(super::totp::status).delete(super::totp::disable))
        .route("/auth/totp/setup", post(super::totp::setup))
        .route("/auth/totp/verify", post(super::totp::verify))
        .route("/auth/login/totp", post(super::totp::login))
        .route("/devices", get(info))
        .route("/devices/:id", axum::routing::delete(remove))
        .route("/admin/devices", get(info))
        .route("/admin/devices/:id", axum::routing::delete(remove))
        .route("/auth/admin/settings", get(info).patch(action))
        .route("/accounts", get(info))
        .route("/onboarding", get(info).patch(action))
        .merge(super::passkeys::router())
        .layer(axum::extract::DefaultBodyLimit::max(64 * 1024))
        .layer(axum::middleware::from_fn(no_store))
}
async fn no_store(req: Request, next: Next) -> Response {
    let mut r = next.run(req).await;
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}
