use super::boot_renewal_limits::full;
use super::renewal_refusal::sessions;
use super::*;
use axum::{
    body::{to_bytes, Body},
    http::{header, HeaderMap, Request, StatusCode},
};
use tower::ServiceExt;

const BOOT: &str = "/api/v4/boot";
const RENEW: &str = "/api/auth/refresh";
const STATUS: &str = "/api/auth/status";
const ME: &str = "/api/auth/me";
const RENEWALS: [&str; 2] = [RENEW, BOOT];

#[derive(Clone, Debug, PartialEq)]
struct Cookies {
    access: String,
    refresh: String,
}

impl Cookies {
    fn both(&self) -> String {
        format!("viptv_session={}; viptv_refresh={}", self.access, self.refresh)
    }
}

fn browser(app: &App) -> (String, Cookies) {
    let (out, cookies) = session(&app.db.lock().unwrap(), 1, Some(1), "browser", "Browser").unwrap();
    let (access, refresh) = cookies.unwrap();
    (out["session_id"].as_str().unwrap().to_owned(), Cookies { access, refresh })
}

async fn send(app: &App, method: &str, path: &str, headers: &[(&str, &str)]) -> (StatusCode, HeaderMap, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, "tv.example")
        .header(header::CONTENT_TYPE, "application/json");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let body = if method == "GET" { Body::empty() } else { Body::from("{}") };
    let response = crate::router(app.clone()).oneshot(request.body(body).unwrap()).await.unwrap();
    let (status, headers) = (response.status(), response.headers().clone());
    let bytes = to_bytes(response.into_body(), 1_000_000).await.unwrap();
    (status, headers, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn received(headers: &HeaderMap) -> Option<Cookies> {
    let value = |name: &str| {
        let mut all = headers.get_all(header::SET_COOKIE).iter().map(|value| value.to_str().unwrap());
        all.find_map(|cookie| cookie.strip_prefix(name)?.split(';').next().map(str::to_owned))
    };
    Some(Cookies { access: value("viptv_session=")?, refresh: value("viptv_refresh=")? })
}

async fn csrf(app: &App, cookies: &Cookies) -> Option<String> {
    let (status, _, body) = send(app, "GET", STATUS, &[("cookie", &cookies.both())]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["authenticated"].as_bool().unwrap(), body["csrf_token"].is_string(), "{body}");
    body["csrf_token"].as_str().map(str::to_owned)
}

async fn renew(app: &App, path: &str, refresh: &str, csrf: &str) -> (StatusCode, Option<Cookies>) {
    let cookie = format!("viptv_refresh={refresh}");
    let headers = [("cookie", cookie.as_str()), ("origin", "https://tv.example"), ("x-csrf-token", csrf)];
    let (status, headers, body) = send(app, "POST", path, &headers).await;
    let cookies = received(&headers);
    assert_eq!(status == StatusCode::OK, cookies.is_some(), "{path}: {body}");
    (status, cookies)
}

async fn renewed(app: &App, path: &str, cookies: &Cookies) -> Cookies {
    let csrf = csrf(app, cookies).await.expect("signed in");
    let (status, answer) = renew(app, path, &cookies.refresh, &csrf).await;
    assert_eq!(status, StatusCode::OK, "{path}");
    answer.unwrap()
}

async fn me(app: &App, cookies: &Cookies) -> StatusCode {
    send(app, "GET", ME, &[("cookie", &cookies.both())]).await.0
}

async fn reload(app: &App, cookies: &Cookies) -> Option<Cookies> {
    let (status, headers, _) = send(app, "POST", BOOT, &[("cookie", &cookies.both()), ("origin", "https://tv.example")]).await;
    if status == StatusCode::OK {
        return Some(received(&headers).unwrap_or_else(|| cookies.clone()));
    }
    let csrf = csrf(app, cookies).await?;
    let (status, answer) = renew(app, RENEW, &cookies.refresh, &csrf).await;
    let cookies = answer.unwrap_or_else(|| panic!("{status}"));
    assert_eq!(me(app, &cookies).await, StatusCode::OK);
    Some(cookies)
}

fn change(app: &App, sql: &str) {
    app.db.lock().unwrap().execute_batch(sql).unwrap();
}

#[tokio::test]
async fn a_reload_that_loses_the_answer_keeps_the_browser_signed_in() {
    for path in RENEWALS {
        let app = crate::auth_integration_tests::fixture();
        let (id, old) = browser(&app);
        let lost = renewed(&app, path, &old).await;
        let arrived = reload(&app, &old).await.unwrap_or_else(|| panic!("{path}: signed out"));
        assert_ne!(arrived, lost, "{path}");
        assert_eq!(me(&app, &lost).await, StatusCode::UNAUTHORIZED, "{path}");
        assert_eq!(me(&app, &arrived).await, StatusCode::OK, "{path}");
        assert!(sessions(&app).contains(&id), "{path}");
        renewed(&app, path, &arrived).await;
    }
}

#[tokio::test]
async fn an_answer_lost_again_and_again_keeps_the_browser_signed_in() {
    let app = crate::auth_integration_tests::fixture();
    let (_, old) = browser(&app);
    for path in [RENEW, BOOT, RENEW, BOOT, RENEW] {
        renewed(&app, path, &old).await;
    }
    assert!(reload(&app, &old).await.is_some());
}

#[tokio::test]
async fn once_a_cookie_of_the_answer_was_sent_the_old_one_ends_the_sign_in() {
    for sent in ["access", "access without its token", "status access", "status refresh", "refresh", "refresh without its token", "boot access", "boot refresh without its token"] {
        let app = crate::auth_integration_tests::fixture();
        let (id, old) = browser(&app);
        let token = csrf(&app, &old).await.unwrap();
        renew(&app, RENEW, &old.refresh, &token).await;
        let answer = renew(&app, RENEW, &old.refresh, &token).await.1.unwrap();
        let access = format!("viptv_session={}", answer.access);
        let refresh = format!("viptv_refresh={}", answer.refresh);
        let from = ("origin", "https://tv.example");
        let status = match sent {
            "access" => send(&app, "GET", ME, &[("cookie", &access)]).await.0,
            "access without its token" => send(&app, "POST", "/api/auth/profile", &[("cookie", &access), from]).await.0,
            "status access" => send(&app, "GET", STATUS, &[("cookie", &access)]).await.0,
            "status refresh" => send(&app, "GET", STATUS, &[("cookie", &refresh)]).await.0,
            "refresh" => renew(&app, RENEW, &answer.refresh, &token).await.0,
            "refresh without its token" => send(&app, "POST", RENEW, &[("cookie", &refresh), from]).await.0,
            "boot access" => send(&app, "POST", BOOT, &[("cookie", &access), from]).await.0,
            _ => send(&app, "POST", BOOT, &[("cookie", &refresh), from]).await.0,
        };
        let expected = if sent.ends_with("without its token") { StatusCode::FORBIDDEN } else { StatusCode::OK };
        assert_eq!(status, expected, "{sent}");

        assert!(csrf(&app, &old).await.is_none(), "{sent}");
        assert!(sessions(&app).contains(&id), "{sent}");
        assert_eq!(renew(&app, RENEW, &old.refresh, &token).await.0, StatusCode::UNAUTHORIZED, "{sent}");
        assert!(!sessions(&app).contains(&id), "{sent}");
    }
}

#[tokio::test]
async fn two_tabs_that_renew_at_once_stay_signed_in_whichever_answer_arrives_last() {
    for path in RENEWALS {
        for last in [0, 1] {
            let app = crate::auth_integration_tests::fixture();
            let (id, old) = browser(&app);
            let (first, second) = (csrf(&app, &old).await.unwrap(), csrf(&app, &old).await.unwrap());
            let answers = tokio::join!(
                renew(&app, path, &old.refresh, &first),
                renew(&app, RENEW, &old.refresh, &second)
            );
            let answers = [answers.0 .1.unwrap(), answers.1 .1.unwrap()];
            let kept = reload(&app, &answers[last]).await.unwrap_or_else(|| panic!("{path} {last}: signed out"));
            assert_eq!(me(&app, &kept).await, StatusCode::OK, "{path} {last}");
            for cookies in &answers {
                assert_eq!(me(&app, cookies).await == StatusCode::OK, *cookies == kept, "{path} {last}");
            }
            assert!(sessions(&app).contains(&id), "{path} {last}");
        }
    }
}

#[tokio::test]
async fn many_tabs_whose_answers_cross_end_on_one_living_answer() {
    let app = crate::auth_integration_tests::fixture();
    let (_, old) = browser(&app);
    let mut known = vec![old.clone()];
    for holder in [0, 0, 1, 2, 0, 3] {
        known.push(renewed(&app, RENEW, &known[holder].clone()).await);
    }
    let current = known.pop().unwrap();
    assert_eq!(me(&app, &current).await, StatusCode::OK);
    for replaced in &known {
        assert_eq!(me(&app, replaced).await, StatusCode::UNAUTHORIZED);
        assert!(csrf(&app, replaced).await.is_none());
    }
}

#[tokio::test]
async fn a_replaced_answer_is_a_used_one_once_the_other_tab_went_on() {
    let app = crate::auth_integration_tests::fixture();
    let (id, old) = browser(&app);
    let token = csrf(&app, &old).await.unwrap();
    let replaced = renew(&app, RENEW, &old.refresh, &token).await.1.unwrap();
    let current = renew(&app, RENEW, &old.refresh, &token).await.1.unwrap();
    assert_eq!(me(&app, &current).await, StatusCode::OK);
    assert!(csrf(&app, &replaced).await.is_none());
    assert_eq!(renew(&app, RENEW, &replaced.refresh, &token).await.0, StatusCode::UNAUTHORIZED);
    assert!(!sessions(&app).contains(&id));
}

#[tokio::test]
async fn renewing_again_needs_the_same_token_and_origin_as_before() {
    for path in RENEWALS {
        let app = crate::auth_integration_tests::fixture();
        let (_, old) = browser(&app);
        let (_, other) = browser(&app);
        let foreign = csrf(&app, &other).await.unwrap();
        let token = csrf(&app, &old).await.unwrap();
        renew(&app, path, &old.refresh, &token).await;
        let cookie = format!("viptv_refresh={}", old.refresh);
        for headers in [
            vec![("origin", "https://tv.example")],
            vec![("origin", "https://tv.example"), ("x-csrf-token", foreign.as_str())],
            vec![("x-csrf-token", token.as_str())],
            vec![("origin", "https://other.example"), ("x-csrf-token", token.as_str())],
            vec![("origin", "null"), ("x-csrf-token", token.as_str())],
        ] {
            let headers = [vec![("cookie", cookie.as_str())], headers].concat();
            assert_eq!(send(&app, "POST", path, &headers).await.0, StatusCode::FORBIDDEN, "{path} {headers:?}");
        }
        assert!(reload(&app, &old).await.is_some(), "{path}");
    }
}

#[tokio::test]
async fn what_ends_a_sign_in_also_ends_the_old_cookie() {
    for (end, sql) in [
        ("expiry", "UPDATE auth_sessions SET exchanged_expires=1"),
        ("sign-out", "DELETE FROM auth_sessions WHERE device_name='Browser'"),
        ("disabled account", "UPDATE auth_accounts SET disabled=1"),
        ("an older server renewed it", "UPDATE auth_sessions SET refresh_hash='renewed',access_hash='renewed' WHERE device_name='Browser'"),
    ] {
        let app = crate::auth_integration_tests::fixture();
        let (_, old) = browser(&app);
        let token = csrf(&app, &old).await.unwrap();
        let replaced = renew(&app, RENEW, &old.refresh, &token).await.1.unwrap();
        renew(&app, RENEW, &old.refresh, &token).await;
        change(&app, sql);
        for cookies in [&old, &replaced] {
            assert!(csrf(&app, cookies).await.is_none(), "{end}");
            let status = renew(&app, RENEW, &cookies.refresh, &token).await.0;
            assert!([StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN].contains(&status), "{end}: {status}");
        }
    }
}

#[tokio::test]
async fn renewing_again_never_extends_the_old_cookie() {
    let app = crate::auth_integration_tests::fixture();
    let (_, old) = browser(&app);
    let expires = now() + 60;
    change(&app, &format!("UPDATE auth_sessions SET refresh_expires={expires} WHERE device_name='Browser'"));
    let mut holder = old.clone();
    for _ in 0..3 {
        renewed(&app, RENEW, &old).await;
        holder = renewed(&app, RENEW, &holder).await;
        let kept: i64 = app
            .db
            .lock()
            .unwrap()
            .query_row("SELECT exchanged_expires FROM auth_sessions WHERE device_name='Browser'", [], |row| row.get(0))
            .unwrap();
        assert_eq!(kept, expires);
    }
}

#[test]
fn a_password_change_ends_the_old_cookie() {
    let db = db();
    let (claimed, _) = claim(&db);
    let (out, cookies) = session(&db, 1, Some(1), "browser", "Browser").unwrap();
    let mut presented = headers();
    let cookie = format!("viptv_refresh={}", cookies.unwrap().1);
    presented.insert(header::COOKIE, HeaderValue::from_str(&cookie).unwrap());
    presented.insert("x-csrf-token", HeaderValue::from_str(out["csrf_token"].as_str().unwrap()).unwrap());
    let renew = || dispatch(&db, "/auth/refresh", None, &presented, &json!({}), SESSION_TOKEN);
    renew().unwrap();
    renew().unwrap();
    dispatch(
        &db,
        "/auth/password",
        Some(password_principal(claimed["session_id"].as_str().unwrap().to_owned())),
        &headers(),
        &json!({"current_password":"a-long-owner-password","new_password":"another-long-owner-password"}),
        SESSION_TOKEN,
    )
    .unwrap();
    assert_eq!(renew().unwrap_err().1, "Refresh token reuse detected");
}

#[tokio::test]
async fn a_pooled_server_notices_the_first_use_of_a_browser_answer() {
    let dir = tempfile::tempdir().unwrap();
    let db = Connection::open(dir.path().join("viptv.sqlite")).unwrap();
    let app = crate::auth_integration_tests::seeded(crate::App::new(db, reqwest::Client::new()).unwrap());
    assert!(app.read_pool.is_pooled());
    let (_, old) = browser(&app);
    let lost = renewed(&app, RENEW, &old).await;
    let arrived = renewed(&app, RENEW, &old).await;
    assert_eq!(me(&app, &lost).await, StatusCode::UNAUTHORIZED);
    for _ in 0..2 {
        assert_eq!(me(&app, &arrived).await, StatusCode::OK);
    }
    assert!(csrf(&app, &old).await.is_none());
}

#[tokio::test]
async fn a_browser_has_only_its_own_limit() {
    for path in RENEWALS {
        let app = crate::auth_integration_tests::fixture();
        let ((id, mut cookies), (_, other)) = (browser(&app), browser(&app));
        for _ in 0..30 {
            cookies = renewed(&app, path, &cookies).await;
        }
        let token = csrf(&app, &cookies).await.unwrap();
        assert_eq!(renew(&app, path, &cookies.refresh, &token).await.0, StatusCode::TOO_MANY_REQUESTS, "{path}");
        assert!(sessions(&app).contains(&id), "{path}");
        renewed(&app, path, &other).await;
    }
}

#[tokio::test]
async fn every_cookie_that_may_renew_has_the_limit_of_its_browser() {
    for (path, bucket) in [(RENEW, "/auth/refresh"), (BOOT, "/v4/boot")] {
        let app = crate::auth_integration_tests::fixture();
        let (_, old) = browser(&app);
        full(&app, bucket);
        assert_eq!(renew(&app, path, "unknown", "unknown").await.0, StatusCode::TOO_MANY_REQUESTS, "{path}");
        let replaced = renewed(&app, path, &old).await;
        renewed(&app, path, &old).await;
        let current = renewed(&app, path, &replaced).await;
        renewed(&app, path, &current).await;
        assert_eq!(renew(&app, path, &old.refresh, "unknown").await.0, StatusCode::TOO_MANY_REQUESTS, "{path}");
    }
}
