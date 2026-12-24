use super::renewal_refusal::{device, sessions};
use super::*;
use axum::{
    body::{to_bytes, Body},
    http::{header, HeaderMap, Request, StatusCode},
};
use tower::ServiceExt;

pub(super) const BOOT: &str = "/api/v4/boot";
pub(super) const REFRESH_PATH: &str = "/api/auth/device/refresh";
pub(super) const ROW: &str = "/api/v4/home-screen";
pub(super) const HOST: (&str, &str) = ("host", "tv.example");
const SERVER: (&str, &str) = ("origin", "https://tv.example");
const ELSEWHERE: (&str, &str) = ("origin", "https://other.example");
const PACKAGED: (&str, &str) = ("sec-fetch-site", "cross-site");
const SAME_SITE: (&str, &str) = ("sec-fetch-site", "same-origin");
const EXPIRED: (&str, &str) = ("authorization", "Bearer expired-access");

pub(super) async fn post(
    app: &App,
    path: &str,
    headers: &[(&str, &str)],
    body: Value,
) -> (StatusCode, HeaderMap, Value) {
    let mut request = Request::builder().method("POST").uri(path).header(header::CONTENT_TYPE, "application/json");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let request = request.body(Body::from(body.to_string())).unwrap();
    let response = crate::router(app.clone()).oneshot(request).await.unwrap();
    let (status, headers) = (response.status(), response.headers().clone());
    let bytes = to_bytes(response.into_body(), 1_000_000).await.unwrap();
    (status, headers, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

pub(super) fn holding(token: &Value) -> Value {
    json!({"client": "tv", "refresh_token": token})
}

fn browser(app: &App) -> (String, String, String) {
    let (out, cookies) = session(&app.db.lock().unwrap(), 1, Some(1), "browser", "Browser").unwrap();
    let id = out["session_id"].as_str().unwrap().to_owned();
    (id, format!("viptv_refresh={}", cookies.unwrap().1), out["csrf_token"].as_str().unwrap().to_owned())
}

pub(super) fn full(app: &App, bucket: &str) {
    let db = app.db.lock().unwrap();
    db.execute(
        "INSERT OR REPLACE INTO auth_limits(bucket,count,expires) VALUES(?1,1200,?2)",
        params![format!("auth:global:{bucket}"), now() + 300],
    )
    .unwrap();
}

fn counted(app: &App) -> i64 {
    let db = app.db.lock().unwrap();
    db.query_row("SELECT count(*) FROM auth_limits WHERE bucket LIKE '%/v4/boot%'", [], |row| row.get(0)).unwrap()
}

#[tokio::test]
async fn every_kind_of_client_renews_at_boot() {
    for (client, headers) in [
        ("Android app", vec![SERVER]),
        ("iOS app", vec![SERVER]),
        ("desktop app", vec![SERVER]),
        ("webOS package, file origin", vec![("origin", "file://"), PACKAGED, EXPIRED]),
        ("webOS package, opaque origin", vec![("origin", "null"), PACKAGED, EXPIRED]),
        ("Tizen widget", vec![("origin", "null"), PACKAGED, EXPIRED]),
        ("TV web app on the server", vec![SERVER, SAME_SITE, EXPIRED]),
        ("Roku channel", vec![EXPIRED]),
    ] {
        let app = crate::auth_integration_tests::fixture();
        let tv = device(&app, client);
        let headers = [vec![HOST], headers].concat();
        let (status, _, body) = post(&app, BOOT, &headers, holding(&tv["refresh_token"])).await;
        assert_eq!(status, StatusCode::OK, "{client}: {body}");
        assert_eq!(body["tokens"]["session_id"], tv["session_id"], "{client}");
        let headers: Vec<_> = headers.into_iter().filter(|header| *header != EXPIRED).collect();
        let renewed = post(&app, REFRESH_PATH, &headers, holding(&body["tokens"]["refresh_token"])).await;
        assert_eq!(renewed.0, StatusCode::OK, "{client}: {}", renewed.2);
    }
}

#[tokio::test]
async fn a_browser_renews_at_boot_with_its_cookie() {
    let app = crate::auth_integration_tests::fixture();
    let (id, cookie, csrf) = browser(&app);
    let headers = [HOST, SERVER, SAME_SITE, ("cookie", cookie.as_str()), ("x-csrf-token", csrf.as_str())];
    let (status, _, body) = post(&app, BOOT, &headers, json!({"client": "web"})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["tokens"]["session_id"], json!(id));
}

#[tokio::test]
async fn a_boot_from_another_site_renews_nothing_and_keeps_the_sign_in() {
    for headers in [vec![HOST, ELSEWHERE], vec![HOST, SERVER, PACKAGED]] {
        let app = crate::auth_integration_tests::fixture();
        let tv = device(&app, "TV");
        let (status, _, body) = post(&app, BOOT, &headers, holding(&tv["refresh_token"])).await;
        assert_eq!((status, &body["error_code"]), (StatusCode::FORBIDDEN, &json!("forbidden")), "{headers:?}");
        assert!(sessions(&app).iter().any(|id| tv["session_id"] == json!(id)));
        let used: i64 = app
            .db
            .lock()
            .unwrap()
            .query_row("SELECT count(*) FROM auth_refresh_used", [], |row| row.get(0))
            .unwrap();
        assert_eq!(used, 0, "{headers:?}");
        assert_eq!(post(&app, BOOT, &[HOST, SERVER], holding(&tv["refresh_token"])).await.0, StatusCode::OK);
    }
}

#[tokio::test]
async fn too_many_boot_renewals_are_refused_and_never_end_the_sign_in() {
    let app = crate::auth_integration_tests::fixture();
    let tv = device(&app, "TV");
    for _ in 0..30 {
        assert_eq!(post(&app, BOOT, &[HOST, SERVER], holding(&tv["refresh_token"])).await.0, StatusCode::OK);
    }
    for _ in 0..3 {
        let (status, headers, body) = post(&app, BOOT, &[HOST, SERVER], holding(&tv["refresh_token"])).await;
        assert_eq!((status, &body["error_code"]), (StatusCode::TOO_MANY_REQUESTS, &json!("rate_limited")));
        let wait: i64 = headers[header::RETRY_AFTER].to_str().unwrap().parse().unwrap();
        assert!((1..=300).contains(&wait), "{wait}");
    }
    assert!(sessions(&app).iter().any(|id| tv["session_id"] == json!(id)));

    app.db.lock().unwrap().execute("UPDATE auth_limits SET expires=1", []).unwrap();
    assert_eq!(post(&app, BOOT, &[HOST, SERVER], holding(&tv["refresh_token"])).await.0, StatusCode::OK);
}

#[tokio::test]
async fn too_many_boot_renewals_never_end_a_browser_sign_in() {
    let app = crate::auth_integration_tests::fixture();
    let (id, mut cookie, csrf) = browser(&app);
    full(&app, "/v4/boot");
    for renewal in 1..=31 {
        let headers = [HOST, SERVER, SAME_SITE, ("cookie", cookie.as_str()), ("x-csrf-token", csrf.as_str())];
        let (status, answer, body) = post(&app, BOOT, &headers, json!({"client": "web"})).await;
        if renewal > 30 {
            assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
            break;
        }
        assert_eq!(status, StatusCode::OK, "{renewal}: {body}");
        let mut cookies = answer.get_all(header::SET_COOKIE).iter().map(|value| value.to_str().unwrap());
        let renewed = cookies.find(|value| value.starts_with("viptv_refresh=")).unwrap();
        cookie = renewed.split(';').next().unwrap().to_owned();
    }
    assert!(sessions(&app).contains(&id));
    let headers = [HOST, SERVER, SAME_SITE, ("cookie", cookie.as_str()), ("x-csrf-token", csrf.as_str())];
    assert_eq!(post(&app, "/api/auth/refresh", &headers, json!({})).await.0, StatusCode::OK);
}

#[tokio::test]
async fn boot_renewals_have_a_count_of_their_own() {
    let app = crate::auth_integration_tests::fixture();
    let asking = |token: &Value| json!({"refresh_token": token, "profile": "1"});
    let unknown = json!("unknown");
    full(&app, "/auth/device/refresh");
    full(&app, "/v4/home-screen");
    assert_eq!(post(&app, BOOT, &[HOST], holding(&unknown)).await.0, StatusCode::UNAUTHORIZED);

    app.db.lock().unwrap().execute("DELETE FROM auth_limits", []).unwrap();
    full(&app, "/v4/boot");
    assert_eq!(post(&app, BOOT, &[HOST], holding(&unknown)).await.0, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(post(&app, ROW, &[HOST], asking(&unknown)).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(post(&app, REFRESH_PATH, &[HOST], holding(&unknown)).await.0, StatusCode::UNAUTHORIZED);

    app.db.lock().unwrap().execute("DELETE FROM auth_limits", []).unwrap();
    let tv = device(&app, "TV");
    for _ in 0..30 {
        assert_eq!(post(&app, BOOT, &[HOST], holding(&tv["refresh_token"])).await.0, StatusCode::OK);
    }
    assert_eq!(post(&app, BOOT, &[HOST], holding(&tv["refresh_token"])).await.0, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(post(&app, REFRESH_PATH, &[HOST], holding(&tv["refresh_token"])).await.0, StatusCode::OK);
    let other = device(&app, "Other");
    assert_eq!(post(&app, ROW, &[HOST], asking(&other["refresh_token"])).await.0, StatusCode::OK);
}

#[tokio::test]
async fn a_boot_that_renews_nothing_is_neither_counted_nor_refused() {
    let app = crate::auth_integration_tests::fixture();
    let tv = device(&app, "TV");
    let access = format!("Bearer {}", tv["access_token"].as_str().unwrap());
    let signed_in = [HOST, ELSEWHERE, ("authorization", access.as_str())];
    for body in [json!({"client": "tv"}), holding(&tv["refresh_token"])] {
        assert_eq!(post(&app, BOOT, &signed_in, body).await.0, StatusCode::OK);
    }
    assert_eq!(post(&app, BOOT, &[HOST, ELSEWHERE], json!({"client": "tv"})).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(counted(&app), 0);

    full(&app, "/v4/boot");
    for body in [json!({"client": "tv"}), holding(&tv["refresh_token"])] {
        assert_eq!(post(&app, BOOT, &signed_in, body).await.0, StatusCode::OK);
    }
    assert_eq!(post(&app, BOOT, &[HOST], json!({"client": "tv"})).await.0, StatusCode::UNAUTHORIZED);
}
