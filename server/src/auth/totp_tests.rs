use super::totp::{accepted_step, base32, code_at};
use super::*;
use crate::test_support::{app, configure_vault};
use argon2::{
    password_hash::{rand_core::OsRng, PasswordHasher, SaltString},
    Argon2,
};
use axum::{
    body::{to_bytes, Body},
    http::{HeaderMap, StatusCode},
};
use tower::ServiceExt;

const PASSWORD: &str = "two-factor-fixture-password";

#[test]
fn rfc6238_sha1_vectors_skew_and_replay() {
    let secret = b"12345678901234567890";
    assert_eq!(base32(secret), "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ");
    assert_eq!(base32(b"f"), "MY");
    assert_eq!(base32(b"foobar"), "MZXW6YTBOI");
    for (time, code) in [
        (59, "287082"),
        (1_111_111_109, "081804"),
        (1_111_111_111, "050471"),
        (1_234_567_890, "005924"),
        (2_000_000_000, "279037"),
        (20_000_000_000, "353130"),
    ] {
        assert_eq!(code_at(secret, time / 30), code, "T={time}");
        assert_eq!(accepted_step(secret, code, time, 0), Some(time / 30));
    }
    let at = 1_111_111_111;
    let step = at / 30;
    assert_eq!(accepted_step(secret, &code_at(secret, step - 1), at, 0), Some(step - 1));
    assert_eq!(accepted_step(secret, &code_at(secret, step + 1), at, 0), Some(step + 1));
    assert_eq!(accepted_step(secret, &code_at(secret, step - 2), at, 0), None);
    assert_eq!(accepted_step(secret, &code_at(secret, step + 2), at, 0), None);
    assert_eq!(accepted_step(secret, &code_at(secret, step), at, step), None);
    assert_eq!(accepted_step(secret, &code_at(secret, step - 1), at, step - 1), None);
    let current = code_at(secret, step);
    let spaced = format!("{} {}", &current[..3], &current[3..]);
    let dashed = format!("{}-{}", &current[..3], &current[3..]);
    assert_eq!(accepted_step(secret, &spaced, at, 0), Some(step));
    assert_eq!(accepted_step(secret, &dashed, at, 0), Some(step));
    for malformed in ["", "12345", "1234567", "abcdef", "12345a", "+12345"] {
        assert_eq!(accepted_step(secret, malformed, at, 0), None, "{malformed}");
    }
    assert_eq!(accepted_step(b"another-secret-value", &current, at, 0), None);
}

pub(super) fn fixture() -> App {
    let mut app = app();
    configure_vault(&mut app);
    app
}

fn argon_hash(value: &str) -> String {
    Argon2::default()
        .hash_password(value.as_bytes(), &SaltString::generate(&mut OsRng))
        .unwrap()
        .to_string()
}

pub(super) fn account(app: &App, id: i64, username: &str) -> String {
    let db = app.db.lock().unwrap();
    db.execute(
        "INSERT INTO auth_accounts(id,username,name,password_hash,role,recovery_hash,created_at) VALUES(?1,?2,?2,?3,?4,?5,0)",
        params![id, username, argon_hash(PASSWORD), if id == 1 { "owner" } else { "member" }, hash(&format!("recovery-{id}"))],
    )
    .unwrap();
    drop(db);
    extra_session(app, id, "a")
}

fn extra_session(app: &App, id: i64, label: &str) -> String {
    let access = format!("access-{id}-{label}");
    app.db.lock().unwrap().execute(
        "INSERT INTO auth_sessions(id,account_id,access_hash,refresh_hash,csrf_hash,kind,device_name,access_expires,refresh_expires,created_at) VALUES(?1,?2,?3,?4,?5,'device','fixture',?6,?6,0)",
        params![format!("session-{id}-{label}"), id, hash(&access), hash(&format!("refresh-{id}-{label}")), hash("csrf"), now() + 3600],
    )
    .unwrap();
    access
}

async fn call(
    app: &App,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Value,
) -> (StatusCode, HeaderMap, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(format!("/api{path}"))
        .header(header::HOST, "tv.example")
        .header(header::ORIGIN, "https://tv.example")
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(token) = token {
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let body = if body.is_null() {
        Body::empty()
    } else {
        Body::from(body.to_string())
    };
    let response = crate::router(app.clone())
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024).await.unwrap();
    (status, headers, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn decode_base32(text: &str) -> Vec<u8> {
    let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut out = Vec::new();
    let (mut buffer, mut bits) = (0u64, 0u32);
    for c in text.bytes() {
        buffer = (buffer << 5) | alphabet.iter().position(|a| *a == c).unwrap() as u64;
        bits += 5;
        if bits >= 8 {
            out.push((buffer >> (bits - 8)) as u8);
            bits -= 8;
            buffer &= (1 << bits) - 1;
        }
    }
    out
}

pub(super) fn current_code(secret: &[u8]) -> String {
    code_at(secret, now() / 30)
}

fn wrong_code(secret: &[u8]) -> String {
    let step = now() / 30;
    let valid: Vec<String> = (step - 2..=step + 2).map(|s| code_at(secret, s)).collect();
    (0..).map(|n| format!("{n:06}")).find(|c| !valid.contains(c)).unwrap()
}

pub(super) fn new_window(app: &App, account: i64) {
    app.db
        .lock()
        .unwrap()
        .execute("UPDATE auth_totp SET last_step=0 WHERE account_id=?1", [account])
        .unwrap();
}

fn end_step_up(app: &App) {
    app.db
        .lock()
        .unwrap()
        .execute("DELETE FROM auth_session_step_up", [])
        .unwrap();
}

async fn step_up(app: &App, token: &str, code: Option<String>) -> (StatusCode, Value) {
    let mut body = json!({"password": PASSWORD});
    if let Some(code) = code {
        body["code"] = json!(code);
    }
    let (status, _, out) = call(app, "POST", "/auth/step-up", Some(token), body).await;
    (status, out)
}

pub(super) async fn enroll(app: &App, token: &str) -> Vec<u8> {
    assert_eq!(step_up(app, token, None).await.0, StatusCode::OK);
    let (status, _, setup) = call(app, "POST", "/auth/totp/setup", Some(token), json!({})).await;
    assert_eq!(status, StatusCode::OK, "{setup}");
    let secret = decode_base32(setup["secret_base32"].as_str().unwrap());
    let (status, _, out) = call(
        app,
        "POST",
        "/auth/totp/verify",
        Some(token),
        json!({"code": current_code(&secret)}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    secret
}

pub(super) async fn password_login(app: &App, path: &str, username: &str) -> (StatusCode, HeaderMap, Value) {
    call(
        app,
        "POST",
        path,
        None,
        json!({"username": username, "password": PASSWORD, "device_name": "Pixel 9"}),
    )
    .await
}

fn count(app: &App, sql: &str) -> i64 {
    app.db.lock().unwrap().query_row(sql, [], |row| row.get(0)).unwrap()
}

#[tokio::test]
async fn setup_needs_step_up_stores_only_ciphertext_and_turns_on_with_the_current_code() {
    let app = fixture();
    let token = account(&app, 1, "ana");
    let (status, _, out) = call(&app, "GET", "/auth/totp", Some(&token), Value::Null).await;
    assert_eq!((status, out["enabled"].clone()), (StatusCode::OK, json!(false)));
    let (status, _, out) = call(&app, "POST", "/auth/totp/setup", Some(&token), json!({})).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(out["error_code"], "step_up_required");
    let (status, out) = step_up(&app, &token, None).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    let until = out["step_up_until"].as_i64().unwrap();
    assert!(until > now() + 290 && until <= now() + 300);
    let (_, _, me) = call(&app, "GET", "/auth/me", Some(&token), Value::Null).await;
    assert_eq!(me["security"]["step_up_until"], until);
    assert_eq!(me["security"]["totp_enabled"], false);
    assert_eq!(me["security"]["password_login"], true);
    assert_eq!(me["security"]["recovery_code_set"], true);

    let (status, _, setup) = call(&app, "POST", "/auth/totp/setup", Some(&token), json!({})).await;
    assert_eq!(status, StatusCode::OK, "{setup}");
    let key = setup["secret_base32"].as_str().unwrap().to_owned();
    assert_eq!(key.len(), 32);
    assert_eq!(
        setup["otpauth_uri"],
        format!("otpauth://totp/VIPTV:ana?secret={key}&issuer=VIPTV&algorithm=SHA1&digits=6&period=30")
    );
    assert_eq!(setup["expires_in"], 600);
    let png = base64::Engine::decode(
        &base64::engine::general_purpose::STANDARD,
        setup["qr_png_base64"].as_str().unwrap(),
    )
    .unwrap();
    assert!(png.starts_with(b"\x89PNG"));
    let secret = decode_base32(&key);
    assert_eq!(secret.len(), 20);
    let stored: String = app
        .db
        .lock()
        .unwrap()
        .query_row("SELECT pending_secret FROM auth_totp WHERE account_id=1", [], |row| row.get(0))
        .unwrap();
    assert!(!stored.contains(&key));
    assert!(!stored.as_bytes().windows(20).any(|window| window == secret.as_slice()));

    let wrong = wrong_code(&secret);
    let (status, _, out) = call(&app, "POST", "/auth/totp/verify", Some(&token), json!({"code": wrong})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(out["error_code"], "totp_incorrect");
    assert_eq!(out["attempts_left"], 4);
    let (status, _, out) = call(
        &app,
        "POST",
        "/auth/totp/verify",
        Some(&token),
        json!({"code": current_code(&secret)}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["enabled"], true);
    let (_, _, out) = call(&app, "GET", "/auth/totp", Some(&token), Value::Null).await;
    assert_eq!(out["enabled"], true);
    assert!(out["enabled_at"].as_i64().is_some());
    let (_, _, me) = call(&app, "GET", "/auth/me", Some(&token), Value::Null).await;
    assert_eq!(me["security"]["totp_enabled"], true);
    let (status, _, out) = call(&app, "POST", "/auth/totp/setup", Some(&token), json!({})).await;
    assert_eq!((status, out["error_code"].clone()), (StatusCode::CONFLICT, json!("totp_already_enabled")));
    let (active, pending): (String, Option<String>) = app
        .db
        .lock()
        .unwrap()
        .query_row("SELECT secret,pending_secret FROM auth_totp WHERE account_id=1", [], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap();
    assert!(!active.contains(&key));
    assert!(pending.is_none());
    assert!(app
        .secret_vault
        .as_ref()
        .unwrap()
        .open(2, "totp", "active", &active)
        .is_err());
    assert_eq!(count(&app, "SELECT count(*) FROM auth_sessions"), 1);
}

#[tokio::test]
async fn setup_expires_after_ten_minutes_or_five_wrong_codes() {
    let app = fixture();
    let token = account(&app, 1, "ana");
    assert_eq!(step_up(&app, &token, None).await.0, StatusCode::OK);
    let (_, _, setup) = call(&app, "POST", "/auth/totp/setup", Some(&token), json!({})).await;
    let secret = decode_base32(setup["secret_base32"].as_str().unwrap());
    app.db
        .lock()
        .unwrap()
        .execute("UPDATE auth_totp SET pending_expires=?1", [now() - 1])
        .unwrap();
    let (status, _, out) = call(&app, "POST", "/auth/totp/verify", Some(&token), json!({"code": current_code(&secret)})).await;
    assert_eq!((status, out["error_code"].clone()), (StatusCode::GONE, json!("totp_setup_expired")));

    let (_, _, setup) = call(&app, "POST", "/auth/totp/setup", Some(&token), json!({})).await;
    let secret = decode_base32(setup["secret_base32"].as_str().unwrap());
    for attempt in 1..=5 {
        let (status, _, out) = call(&app, "POST", "/auth/totp/verify", Some(&token), json!({"code": "000000x"})).await;
        if attempt < 5 {
            assert_eq!((status, out["error_code"].clone()), (StatusCode::BAD_REQUEST, json!("totp_incorrect")));
        } else {
            assert_eq!((status, out["error_code"].clone()), (StatusCode::GONE, json!("totp_setup_expired")));
        }
    }
    let (status, _, out) = call(&app, "POST", "/auth/totp/verify", Some(&token), json!({"code": current_code(&secret)})).await;
    assert_eq!((status, out["error_code"].clone()), (StatusCode::GONE, json!("totp_setup_expired")));
    let (_, _, out) = call(&app, "GET", "/auth/totp", Some(&token), Value::Null).await;
    assert_eq!(out["enabled"], false);
}

#[tokio::test]
async fn setup_fails_closed_without_a_keyring() {
    let app = app();
    let token = account(&app, 1, "ana");
    assert_eq!(step_up(&app, &token, None).await.0, StatusCode::OK);
    let (status, _, out) = call(&app, "POST", "/auth/totp/setup", Some(&token), json!({})).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(out["error_code"], "secret_store_not_configured");
    assert_eq!(count(&app, "SELECT count(*) FROM auth_totp"), 0);
}

#[tokio::test]
async fn browser_and_device_password_sign_in_issue_nothing_until_the_code_is_accepted() {
    let app = fixture();
    let token = account(&app, 1, "ana");
    let secret = enroll(&app, &token).await;
    new_window(&app, 1);
    let (status, headers, out) = password_login(&app, "/auth/login", "ana").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(out["error_code"], "totp_required");
    assert_eq!(out["expires_in"], 300);
    assert!(headers.get(header::SET_COOKIE).is_none());
    assert!(out.get("access_token").is_none() && out.get("session_id").is_none());
    assert_eq!(count(&app, "SELECT count(*) FROM auth_sessions"), 1);
    let challenge = out["challenge_token"].as_str().unwrap().to_owned();

    let (status, _, out) = call(&app, "POST", "/auth/login/totp", None, json!({"challenge_token": challenge, "code": wrong_code(&secret)})).await;
    assert_eq!((status, out["error_code"].clone()), (StatusCode::UNAUTHORIZED, json!("totp_incorrect")));
    assert_eq!(out["attempts_left"], 4);
    assert_eq!(count(&app, "SELECT count(*) FROM auth_sessions"), 1);
    let code = current_code(&secret);
    let (status, headers, out) = call(&app, "POST", "/auth/login/totp", None, json!({"challenge_token": challenge, "code": code})).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    let cookies: Vec<_> = headers.get_all(header::SET_COOKIE).iter().map(|v| v.to_str().unwrap().to_owned()).collect();
    assert!(cookies.iter().any(|c| c.starts_with("viptv_session=") && c.contains("HttpOnly")));
    assert!(out["csrf_token"].as_str().is_some());
    assert_eq!(count(&app, "SELECT count(*) FROM auth_sessions WHERE kind='browser'"), 1);
    let (status, _, _) = call(&app, "POST", "/auth/login/totp", None, json!({"challenge_token": challenge, "code": code})).await;
    assert_eq!(status, StatusCode::GONE);

    let (_, _, out) = password_login(&app, "/auth/device/login", "ana").await;
    assert_eq!(out["error_code"], "totp_required");
    let challenge = out["challenge_token"].as_str().unwrap().to_owned();
    let (status, _, out) = call(&app, "POST", "/auth/login/totp", None, json!({"challenge_token": challenge, "code": code})).await;
    assert_eq!((status, out["error_code"].clone()), (StatusCode::UNAUTHORIZED, json!("totp_incorrect")), "a reused code is refused");
    new_window(&app, 1);
    let (status, headers, out) = call(&app, "POST", "/auth/login/totp", None, json!({"challenge_token": challenge, "code": current_code(&secret)})).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert!(headers.get(header::SET_COOKIE).is_none());
    assert!(out["access_token"].as_str().is_some() && out["refresh_token"].as_str().is_some());
    let (kind, origin, name): (String, Option<String>, String) = app
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT kind,origin,device_name FROM auth_sessions WHERE id=?1",
            [out["session_id"].as_str().unwrap()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!((kind.as_str(), origin.as_deref(), name.as_str()), ("device", Some("native"), "Pixel 9"));
    let (status, _, out) = call(&app, "GET", "/auth/me", out["access_token"].as_str(), Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["account"]["username"], "ana");
}

#[tokio::test]
async fn five_wrong_codes_end_the_challenge_and_lock_codes_for_the_account() {
    let app = fixture();
    let token = account(&app, 1, "ana");
    let secret = enroll(&app, &token).await;
    new_window(&app, 1);
    let (_, _, out) = password_login(&app, "/auth/login", "ana").await;
    let challenge = out["challenge_token"].as_str().unwrap().to_owned();
    let wrong = wrong_code(&secret);
    for attempt in 1..=5 {
        let (status, _, out) = call(&app, "POST", "/auth/login/totp", None, json!({"challenge_token": challenge, "code": wrong})).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let expected = if attempt < 5 { "totp_incorrect" } else { "totp_attempts_exhausted" };
        assert_eq!(out["error_code"], expected, "attempt {attempt}");
    }
    let (status, _, out) = call(&app, "POST", "/auth/login/totp", None, json!({"challenge_token": challenge, "code": current_code(&secret)})).await;
    assert_eq!((status, out["error_code"].clone()), (StatusCode::GONE, json!("challenge_expired")));
    let (status, headers, out) = password_login(&app, "/auth/login", "ana").await;
    assert_eq!((status, out["error_code"].clone()), (StatusCode::TOO_MANY_REQUESTS, json!("rate_limited")));
    let retry: i64 = headers[header::RETRY_AFTER].to_str().unwrap().parse().unwrap();
    assert!(retry > 800 && retry <= 900);
    end_step_up(&app);
    let (status, _) = step_up(&app, &token, Some(current_code(&secret))).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(count(&app, "SELECT count(*) FROM auth_sessions"), 1);
    app.db
        .lock()
        .unwrap()
        .execute("DELETE FROM auth_limits WHERE bucket LIKE 'auth:fail:%'", [])
        .unwrap();
    let (_, _, out) = password_login(&app, "/auth/login", "ana").await;
    let challenge = out["challenge_token"].as_str().unwrap().to_owned();
    let (status, _, out) = call(&app, "POST", "/auth/login/totp", None, json!({"challenge_token": challenge, "code": current_code(&secret)})).await;
    assert_eq!(status, StatusCode::OK, "{out}");
}

#[tokio::test]
async fn expired_or_stale_challenges_send_the_viewer_back_to_the_password() {
    let app = fixture();
    let token = account(&app, 1, "ana");
    let secret = enroll(&app, &token).await;
    new_window(&app, 1);
    let (_, _, out) = password_login(&app, "/auth/login", "ana").await;
    let challenge = out["challenge_token"].as_str().unwrap().to_owned();
    app.db
        .lock()
        .unwrap()
        .execute("UPDATE auth_totp_challenges SET expires=?1", [now() - 1])
        .unwrap();
    let (status, _, out) = call(&app, "POST", "/auth/login/totp", None, json!({"challenge_token": challenge, "code": current_code(&secret)})).await;
    assert_eq!((status, out["error_code"].clone()), (StatusCode::GONE, json!("challenge_expired")));
    assert_eq!(count(&app, "SELECT count(*) FROM auth_totp_challenges"), 0);

    let (_, _, out) = password_login(&app, "/auth/login", "ana").await;
    let challenge = out["challenge_token"].as_str().unwrap().to_owned();
    app.db
        .lock()
        .unwrap()
        .execute("UPDATE auth_accounts SET password_hash=?1 WHERE id=1", [argon_hash("a-changed-long-password")])
        .unwrap();
    let (status, _, _) = call(&app, "POST", "/auth/login/totp", None, json!({"challenge_token": challenge, "code": current_code(&secret)})).await;
    assert_eq!(status, StatusCode::GONE);
    let (status, _, out) = call(&app, "POST", "/auth/login/totp", None, json!({"challenge_token": "not-a-challenge", "code": current_code(&secret)})).await;
    assert_eq!((status, out["error_code"].clone()), (StatusCode::GONE, json!("challenge_expired")));
    let request = Request::builder()
        .method("POST")
        .uri("/api/auth/login/totp")
        .header(header::HOST, "tv.example")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({"challenge_token": "x", "code": "123456"}).to_string()))
        .unwrap();
    let response = crate::router(app.clone()).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn step_up_needs_the_code_while_on_and_turning_off_stops_the_prompt() {
    let app = fixture();
    let token = account(&app, 1, "ana");
    let secret = enroll(&app, &token).await;
    new_window(&app, 1);
    end_step_up(&app);
    let (status, _, out) = call(&app, "DELETE", "/auth/totp", Some(&token), Value::Null).await;
    assert_eq!((status, out["error_code"].clone()), (StatusCode::FORBIDDEN, json!("step_up_required")));
    let (status, out) = step_up(&app, &token, None).await;
    assert_eq!((status, out["error_code"].clone()), (StatusCode::BAD_REQUEST, json!("totp_required")));
    let wrong = wrong_code(&secret);
    let (status, out) = step_up(&app, &token, Some(wrong)).await;
    assert_eq!((status, out["error_code"].clone()), (StatusCode::BAD_REQUEST, json!("totp_incorrect")));
    let (status, _, _) = call(&app, "DELETE", "/auth/totp", Some(&token), Value::Null).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let code = current_code(&secret);
    let (status, out) = step_up(&app, &token, Some(code.clone())).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    end_step_up(&app);
    let (status, out) = step_up(&app, &token, Some(code)).await;
    assert_eq!((status, out["error_code"].clone()), (StatusCode::BAD_REQUEST, json!("totp_incorrect")), "a reused code is refused");
    new_window(&app, 1);
    assert_eq!(step_up(&app, &token, Some(current_code(&secret))).await.0, StatusCode::OK);
    let (_, _, out) = password_login(&app, "/auth/login", "ana").await;
    assert_eq!(out["error_code"], "totp_required");
    let (status, _, out) = call(&app, "DELETE", "/auth/totp", Some(&token), Value::Null).await;
    assert_eq!((status, out["enabled"].clone()), (StatusCode::OK, json!(false)));
    assert_eq!(count(&app, "SELECT count(*) FROM auth_totp"), 0);
    assert_eq!(count(&app, "SELECT count(*) FROM auth_totp_challenges"), 0);
    let (status, headers, out) = password_login(&app, "/auth/login", "ana").await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert!(headers.get(header::SET_COOKIE).is_some());
    assert_eq!(
        count(&app, "SELECT count(*) FROM auth_events WHERE kind='totp_disabled' AND account_id=1"),
        1
    );
}

#[tokio::test]
async fn wrong_step_up_codes_and_passwords_share_one_lock() {
    let app = fixture();
    let token = account(&app, 1, "ana");
    for attempt in 1..=5 {
        let (status, _, out) = call(&app, "POST", "/auth/step-up", Some(&token), json!({"password": "not-the-right-password"})).await;
        if attempt < 5 {
            assert_eq!((status, out["error_code"].clone()), (StatusCode::BAD_REQUEST, json!("password_incorrect")));
        } else {
            assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        }
    }
    let (status, _, out) = call(&app, "POST", "/auth/step-up", Some(&token), json!({"password": PASSWORD})).await;
    assert_eq!((status, out["error_code"].clone()), (StatusCode::TOO_MANY_REQUESTS, json!("rate_limited")));
    let (_, _, me) = call(&app, "GET", "/auth/me", Some(&token), Value::Null).await;
    assert!(me["security"].get("step_up_until").is_none());
    app.db.lock().unwrap().execute("DELETE FROM auth_limits WHERE bucket LIKE 'auth:fail:%'", []).unwrap();
    let secret = enroll(&app, &token).await;
    new_window(&app, 1);
    end_step_up(&app);
    for _ in 0..4 {
        let (status, out) = step_up(&app, &token, Some(wrong_code(&secret))).await;
        assert_eq!((status, out["error_code"].clone()), (StatusCode::BAD_REQUEST, json!("totp_incorrect")));
    }
    let (_, _, out) = password_login(&app, "/auth/login", "ana").await;
    let challenge = out["challenge_token"].as_str().unwrap().to_owned();
    let (status, headers, out) = call(&app, "POST", "/auth/login/totp", None, json!({"challenge_token": challenge, "code": wrong_code(&secret)})).await;
    assert_eq!((status, out["error_code"].clone()), (StatusCode::UNAUTHORIZED, json!("totp_incorrect")));
    assert!(headers.get(header::SET_COOKIE).is_none());
    let (status, out) = step_up(&app, &token, Some(current_code(&secret))).await;
    assert_eq!((status, out["error_code"].clone()), (StatusCode::TOO_MANY_REQUESTS, json!("rate_limited")));
}

#[tokio::test]
async fn step_up_and_codes_stay_with_their_own_session_and_account() {
    let app = fixture();
    let ana = account(&app, 1, "ana");
    let ana_tv = extra_session(&app, 1, "tv");
    let ben = account(&app, 2, "ben");
    let ana_secret = enroll(&app, &ana).await;
    let (status, _, out) = call(&app, "DELETE", "/auth/totp", Some(&ana_tv), Value::Null).await;
    assert_eq!((status, out["error_code"].clone()), (StatusCode::FORBIDDEN, json!("step_up_required")));
    let (status, _, out) = call(&app, "POST", "/auth/totp/setup", Some(&ben), json!({})).await;
    assert_eq!((status, out["error_code"].clone()), (StatusCode::FORBIDDEN, json!("step_up_required")));
    let (_, _, out) = call(&app, "GET", "/auth/totp", Some(&ben), Value::Null).await;
    assert_eq!(out["enabled"], false);
    let ben_secret = enroll(&app, &ben).await;
    assert_ne!(ana_secret, ben_secret);
    new_window(&app, 1);
    new_window(&app, 2);
    let (_, _, out) = password_login(&app, "/auth/login", "ana").await;
    let challenge = out["challenge_token"].as_str().unwrap().to_owned();
    let ben_code = current_code(&ben_secret);
    let ana_window: Vec<String> = (now() / 30 - 2..=now() / 30 + 2).map(|s| code_at(&ana_secret, s)).collect();
    if !ana_window.contains(&ben_code) {
        let (status, _, out) = call(&app, "POST", "/auth/login/totp", None, json!({"challenge_token": challenge, "code": ben_code})).await;
        assert_eq!((status, out["error_code"].clone()), (StatusCode::UNAUTHORIZED, json!("totp_incorrect")));
    }
    let (status, _, out) = call(&app, "POST", "/auth/login/totp", None, json!({"challenge_token": challenge, "code": current_code(&ana_secret)})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["account_id"], 1);
    let ana_active: String = app
        .db
        .lock()
        .unwrap()
        .query_row("SELECT secret FROM auth_totp WHERE account_id=1", [], |row| row.get(0))
        .unwrap();
    app.db
        .lock()
        .unwrap()
        .execute("UPDATE auth_totp SET secret=?1,last_step=0 WHERE account_id=2", [ana_active])
        .unwrap();
    let (_, _, out) = password_login(&app, "/auth/login", "ben").await;
    let challenge = out["challenge_token"].as_str().unwrap().to_owned();
    let (status, _, out) = call(&app, "POST", "/auth/login/totp", None, json!({"challenge_token": challenge, "code": current_code(&ana_secret)})).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "a secret moved to another account does not open: {out}");
}

#[tokio::test]
async fn a_locked_kids_profile_cannot_change_two_factor() {
    let app = fixture();
    let token = account(&app, 1, "ana");
    {
        let db = app.db.lock().unwrap();
        db.execute("INSERT INTO profiles(id,name,avatar_seed,presentation_complete) VALUES(10,'Kid','seed',1)", []).unwrap();
        db.execute("INSERT INTO profile_owners(profile_id,account_id,created_at) VALUES(10,1,0)", []).unwrap();
        db.execute("INSERT INTO kids_profiles(profile_id,enabled,max_age,revision) VALUES(10,1,12,1)", []).unwrap();
    }
    assert_eq!(step_up(&app, &token, None).await.0, StatusCode::OK);
    app.db.lock().unwrap().execute("UPDATE auth_sessions SET profile_id=10", []).unwrap();
    for (method, path, body) in [
        ("POST", "/auth/totp/setup", json!({})),
        ("POST", "/auth/totp/verify", json!({"code": "123456"})),
        ("DELETE", "/auth/totp", Value::Null),
    ] {
        let (status, _, out) = call(&app, method, path, Some(&token), body).await;
        assert_eq!((status, out["error_code"].clone()), (StatusCode::FORBIDDEN, json!("parent_required")), "{method} {path}");
    }
    let (status, _, out) = call(&app, "GET", "/auth/totp", Some(&token), Value::Null).await;
    assert_eq!((status, out["enabled"].clone()), (StatusCode::OK, json!(false)));
    app.db
        .lock()
        .unwrap()
        .execute("INSERT INTO parent_grants VALUES('session-1-a',?1)", [now() + 60])
        .unwrap();
    let (status, _, out) = call(&app, "POST", "/auth/totp/setup", Some(&token), json!({})).await;
    assert_eq!(status, StatusCode::OK, "{out}");
}

#[tokio::test]
async fn recovery_turns_two_factor_off_and_signs_in_without_a_code() {
    let app = fixture();
    let token = account(&app, 1, "ana");
    let secret = enroll(&app, &token).await;
    new_window(&app, 1);
    let (_, _, out) = password_login(&app, "/auth/login", "ana").await;
    assert_eq!(out["error_code"], "totp_required");
    let challenge = out["challenge_token"].as_str().unwrap().to_owned();
    let (status, _, out) = call(
        &app,
        "POST",
        "/auth/recover",
        None,
        json!({"username": "ana", "recovery_code": "recovery-1", "password": "a-recovered-long-password"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert!(out["recovery_code"].as_str().is_some());
    assert_eq!(count(&app, "SELECT count(*) FROM auth_totp"), 0);
    assert_eq!(count(&app, "SELECT count(*) FROM auth_totp_challenges"), 0);
    let (status, _, _) = call(&app, "POST", "/auth/login/totp", None, json!({"challenge_token": challenge, "code": current_code(&secret)})).await;
    assert_eq!(status, StatusCode::GONE);
    let (status, _, out) = call(
        &app,
        "POST",
        "/auth/login",
        None,
        json!({"username": "ana", "password": "a-recovered-long-password"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert!(out.get("challenge_token").is_none());
}

#[tokio::test]
async fn a_request_refused_for_too_many_tries_is_in_the_security_log() {
    let subject = hash("account-1");
    for (method, path, bucket, limit) in [
        ("POST", "/auth/totp/setup", "auth:global:/auth/totp/setup".to_owned(), 600),
        ("POST", "/auth/totp/setup", format!("auth:subject:/auth/totp/setup:{subject}"), 30),
        ("POST", "/auth/totp/verify", "auth:global:/auth/totp/verify".to_owned(), 600),
        ("POST", "/auth/totp/verify", format!("auth:subject:/auth/totp/verify:{subject}"), 30),
        ("DELETE", "/auth/totp", "auth:global:/auth/totp".to_owned(), 600),
        ("DELETE", "/auth/totp", format!("auth:subject:/auth/totp:{subject}"), 30),
        ("POST", "/auth/login/totp", "auth:global:/auth/login/totp".to_owned(), 600),
        ("POST", "/auth/login/totp", format!("auth:subject:/auth/login/totp:{}", hash("challenge")), 30),
    ] {
        let app = fixture();
        let token = account(&app, 1, "ana");
        app.db
            .lock()
            .unwrap()
            .execute("INSERT INTO auth_limits(bucket,count,expires) VALUES(?1,?2,?3)", params![bucket, limit, now() + 3600])
            .unwrap();
        let body = json!({"challenge_token": "challenge", "code": "123456"});
        let (status, _, out) = call(&app, method, path, Some(&token), body).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{bucket}: {out}");
        assert_eq!(out, json!({"error": "Try again later", "error_code": "rate_limited", "code": "rate_limited"}), "{bucket}");
        assert_eq!(count(&app, "SELECT count(*) FROM auth_events WHERE kind='rate_limited'"), 1, "{bucket}");
    }
}

#[tokio::test]
async fn a_request_refused_for_another_reason_counts_as_a_try() {
    let app = fixture();
    let token = account(&app, 1, "ana");
    for _ in 0..30 {
        let (status, _, out) = call(&app, "POST", "/auth/totp/setup", Some(&token), json!({})).await;
        assert_eq!((status, out["error_code"].clone()), (StatusCode::FORBIDDEN, json!("step_up_required")));
    }
    let (status, _, out) = call(&app, "POST", "/auth/totp/setup", Some(&token), json!({})).await;
    assert_eq!((status, out["error_code"].clone()), (StatusCode::TOO_MANY_REQUESTS, json!("rate_limited")));
    assert_eq!(count(&app, "SELECT count(*) FROM auth_totp"), 0);
}
