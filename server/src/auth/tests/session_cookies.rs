use super::*;
use crate::auth::{passkeys_tests as passkeys, totp_tests as totp};
use axum::{
    body::{to_bytes, Body},
    http::{header, HeaderMap, Request},
};
use std::collections::BTreeSet;
use tower::ServiceExt;

const SERVER: &str = "https://tv.example";
const PASSWORD: &str = "cookie-fixture-password";

type Cookies = Vec<(String, bool, BTreeSet<String>)>;

fn cookies(headers: &HeaderMap) -> Cookies {
    let all = headers.get_all(header::SET_COOKIE).iter();
    all.map(|cookie| {
        let mut parts = cookie.to_str().unwrap().split("; ");
        let (name, value) = parts.next().unwrap().split_once('=').unwrap();
        (name.to_owned(), value.is_empty(), parts.map(str::to_owned).collect())
    })
    .collect()
}

fn expected(cleared: bool) -> Cookies {
    [("viptv_session", ACCESS), ("viptv_refresh", REFRESH)]
        .into_iter()
        .map(|(name, age)| {
            let age = format!("Max-Age={}", if cleared { 0 } else { age });
            let attributes = ["Path=/", "HttpOnly", "Secure", "SameSite=Strict", age.as_str()];
            (name.to_owned(), cleared, attributes.map(str::to_owned).into())
        })
        .collect()
}

fn value(headers: &HeaderMap, name: &str) -> String {
    let mut all = headers.get_all(header::SET_COOKIE).iter().map(|cookie| cookie.to_str().unwrap());
    let pair = all.find_map(|cookie| cookie.split(';').next().filter(|pair| pair.starts_with(name)));
    pair.unwrap().to_owned()
}

async fn send(app: &App, method: &str, path: &str, cookie: &str, csrf: &Value, body: &Value) -> (HeaderMap, Value) {
    let request = Request::builder()
        .method(method)
        .uri(format!("/api{path}"))
        .header(header::HOST, "tv.example")
        .header(header::ORIGIN, SERVER)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::COOKIE, cookie)
        .header("x-csrf-token", csrf.as_str().unwrap_or_default())
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = crate::router(app.clone()).oneshot(request).await.unwrap();
    let (status, headers) = (response.status(), response.headers().clone());
    let bytes = to_bytes(response.into_body(), 1_000_000).await.unwrap();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    assert!(status.is_success(), "{method} {path}: {status} {body}");
    (headers, body)
}

fn account() -> Value {
    json!({"username": "ana", "name": "Ana", "password": PASSWORD})
}

async fn signed_in(method: &str, path: &str) -> Cookies {
    let app = crate::auth_integration_tests::fixture();
    let (out, answer) = session(&app.db.lock().unwrap(), 1, Some(1), "browser", "Browser").unwrap();
    let (access, refresh) = answer.unwrap();
    let cookie = match path {
        "/auth/refresh" | "/v4/boot" => format!("viptv_refresh={refresh}"),
        _ => format!("viptv_session={access}; viptv_refresh={refresh}"),
    };
    cookies(&send(&app, method, path, &cookie, &out["csrf_token"], &json!({})).await.0)
}

async fn with_a_code() -> Cookies {
    let app = totp::fixture();
    let token = totp::account(&app, 1, "ana");
    let secret = totp::enroll(&app, &token).await;
    totp::new_window(&app, 1);
    let (_, _, asked) = totp::password_login(&app, "/auth/login", "ana").await;
    let code = json!({"challenge_token": asked["challenge_token"], "code": totp::current_code(&secret)});
    cookies(&send(&app, "POST", "/auth/login/totp", "", &Value::Null, &code).await.0)
}

async fn with_a_passkey() -> Cookies {
    let app = totp::fixture();
    let router = crate::router(app.clone());
    let creds = passkeys::register_account(&router, "ana", PASSWORD).await;
    passkeys::step_up_with_password(&router, &creds, PASSWORD).await;
    let mut key = passkeys::TestAuthenticator::new(SERVER, "tv.example");
    passkeys::enroll_passkey(&router, &creds, &mut key, None).await;
    let (_, start) = send(&app, "POST", "/auth/passkeys/login/start", "", &Value::Null, &json!({})).await;
    let answer = json!({"challenge_id": start["challenge_id"], "credential": key.authenticate(&start["publicKey"])});
    cookies(&send(&app, "POST", "/auth/passkeys/login/finish", "", &Value::Null, &answer).await.0)
}

#[tokio::test]
async fn every_route_sets_and_clears_the_same_cookies() {
    let app = totp::fixture();
    let (registered, owner) = send(&app, "POST", "/auth/register", "", &Value::Null, &account()).await;
    let mut lost = account();
    lost["recovery_code"] = owner["recovery_code"].clone();
    let (recovered, _) = send(&app, "POST", "/auth/recover", "", &Value::Null, &lost).await;
    let (logged_in, out) = send(&app, "POST", "/auth/login", "", &Value::Null, &account()).await;
    let access = value(&logged_in, "viptv_session");
    let (deleted, _) = send(&app, "DELETE", "/auth/account", &access, &out["csrf_token"], &account()).await;
    let answers = [
        ("registration", false, cookies(&registered)),
        ("sign-in", false, cookies(&logged_in)),
        ("recovery", false, cookies(&recovered)),
        ("sign-in with a code", false, with_a_code().await),
        ("sign-in with a passkey", false, with_a_passkey().await),
        ("refresh", false, signed_in("POST", "/auth/refresh").await),
        ("boot", false, signed_in("POST", "/v4/boot").await),
        ("sign-out", true, signed_in("POST", "/auth/logout").await),
        ("sign-out of all browsers", true, signed_in("DELETE", "/auth/sessions").await),
        ("sign-out of all devices", true, signed_in("DELETE", "/account/devices").await),
        ("account deletion", true, cookies(&deleted)),
    ];
    let different: Vec<_> = answers.iter().filter(|(_, cleared, cookies)| *cookies != expected(*cleared)).collect();
    assert!(different.is_empty(), "{different:#?}");
}
