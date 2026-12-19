use super::*;
use crate::test_support::{app, configure_vault, vault};
use crate::{router, App};
use axum::{
    body::{to_bytes, Body},
    http::{header, Request, StatusCode},
};
use std::collections::BTreeMap;
use tower::ServiceExt;

#[derive(Default)]
struct Browser {
    cookies: BTreeMap<String, String>,
    csrf: String,
}

async fn call(app: &App, browser: &mut Browser, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, "tv.example")
        .header(header::CONTENT_TYPE, "application/json");
    if !browser.cookies.is_empty() {
        let cookies = browser.cookies.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("; ");
        request = request.header(header::COOKIE, cookies);
    }
    if method != "GET" {
        request = request.header(header::ORIGIN, "https://tv.example");
        if !browser.csrf.is_empty() {
            request = request.header("x-csrf-token", &browser.csrf);
        }
    }
    let body = if body.is_null() { Body::empty() } else { Body::from(body.to_string()) };
    let response = router(app.clone()).oneshot(request.body(body).unwrap()).await.unwrap();
    let status = response.status();
    for cookie in response.headers().get_all(header::SET_COOKIE) {
        let (name, value) = cookie.to_str().unwrap().split(';').next().unwrap().split_once('=').unwrap();
        browser.cookies.insert(name.into(), value.into());
    }
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    if let Some(csrf) = value.get("csrf_token").and_then(Value::as_str) {
        browser.csrf = csrf.into();
    }
    (status, value)
}

fn credentials(username: &str) -> Value {
    json!({"username": username, "name": username, "password": format!("secure-password-for-{username}")})
}

async fn register(app: &App, username: &str) -> (Browser, i64) {
    let mut browser = Browser::default();
    let (status, body) = call(app, &mut browser, "POST", "/api/auth/register", credentials(username)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    (browser, body["account_id"].as_i64().unwrap())
}

fn installed(app: &App, account: i64) -> Vec<(String, Value)> {
    app.addons
        .clone()
        .for_account(account)
        .entries()
        .unwrap()
        .into_iter()
        .map(|(_, url, manifest)| (url, manifest))
        .collect()
}

fn rows(app: &App, account: i64) -> i64 {
    app.db
        .lock()
        .unwrap()
        .query_row("SELECT count(*) FROM addons WHERE account_id=?1", [account], |r| r.get(0))
        .unwrap()
}

fn vaulted() -> App {
    let mut app = app();
    configure_vault(&mut app);
    app
}

#[tokio::test]
async fn a_fresh_database_has_no_unowned_addons() {
    let app = app();
    let count: i64 = app.db.lock().unwrap().query_row("SELECT count(*) FROM addons", [], |r| r.get(0)).unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn registration_installs_cinemeta_for_each_new_account() {
    let app = vaulted();
    let (mut first, first_id) = register(&app, "first.viewer").await;
    let (_, second_id) = register(&app, "second.viewer").await;
    for account in [first_id, second_id] {
        assert_eq!(installed(&app, account), vec![(cinemeta::MANIFEST_URL.to_owned(), cinemeta::manifest())]);
    }
    let (status, profile) = call(&app, &mut first, "POST", "/api/profiles", json!({"name":"Viewer","avatar_id":"vynxc"})).await;
    assert_eq!(status, StatusCode::OK, "{profile}");
    let (status, _) = call(&app, &mut first, "POST", "/api/auth/profile", json!({"profile_id": profile["id"]})).await;
    assert_eq!(status, StatusCode::OK);
    let (status, listed) = call(&app, &mut first, "GET", "/api/addons", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let items = listed["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["name"], "Cinemeta");
    assert_eq!(items[0]["enabled"], true);
    assert_eq!(items[0]["credentials_encrypted"], true);
}

#[tokio::test]
async fn a_removed_cinemeta_stays_removed() {
    let app = vaulted();
    let (mut browser, account) = register(&app, "removes.cinemeta").await;
    let id: i64 = app.db.lock().unwrap().query_row("SELECT id FROM addons WHERE account_id=?1", [account], |r| r.get(0)).unwrap();
    let (status, body) = call(&app, &mut browser, "DELETE", &format!("/api/addons/{id}"), Value::Null).await;
    assert!(status.is_success(), "{status} {body}");
    assert_eq!(rows(&app, account), 0);
    let (status, _) = call(&app, &mut browser, "POST", "/api/profiles", json!({"name":"Another","avatar_id":"vynxc"})).await;
    assert_eq!(status, StatusCode::OK);
    let mut again = Browser::default();
    let (status, _) = call(&app, &mut again, "POST", "/api/auth/login", credentials("removes.cinemeta")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(rows(&app, account), 0);
}

#[tokio::test]
async fn registration_without_a_secret_store_installs_nothing() {
    let app = app();
    let (_, account) = register(&app, "no.vault").await;
    assert_eq!(rows(&app, account), 0);
}

#[tokio::test]
async fn the_offline_owner_starts_with_cinemeta_and_seeding_is_idempotent() {
    let app = vaulted();
    let vault = vault();
    let mut db = app.db.lock().unwrap();
    crate::auth::create_owner(&mut db, Some(&vault), "owner", "Owner", "secure-owner-password").unwrap();
    let owner: i64 = db.query_row("SELECT id FROM auth_accounts WHERE role='owner'", [], |r| r.get(0)).unwrap();
    cinemeta::seed(&db, Some(&vault), owner).unwrap();
    drop(db);
    assert_eq!(rows(&app, owner), 1);
    assert_eq!(installed(&app, owner), vec![(cinemeta::MANIFEST_URL.to_owned(), cinemeta::manifest())]);
}
