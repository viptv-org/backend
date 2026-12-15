use super::*;
use axum::body::{to_bytes, Body};
use tower::ServiceExt;

const ORIGIN: &str = "https://tv.example";

async fn send(app: &App, method: &str, path: &str, bearer: Option<&str>, body: Value) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, "tv.example")
        .header(header::ORIGIN, ORIGIN);
    if let Some(token) = bearer {
        req = req.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let req = if body.is_null() {
        req.body(Body::empty()).unwrap()
    } else {
        req.header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    };
    let response = crate::router(app.clone()).oneshot(req).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn native_body(username: &str) -> Value {
    json!({
        "username": username,
        "display_name": "Ada Lovelace",
        "password": "a-long-native-password",
        "device_name": "Pixel 9",
        "client_device_id": "install-0001",
    })
}

fn browser_body(username: &str) -> Value {
    json!({"username": username, "name": "Ada", "password": "a-long-browser-password"})
}

async fn native_register(app: &App, username: &str) -> Value {
    let (status, body) = send(app, "POST", "/api/auth/device/register", None, native_body(username)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

async fn make_owner(app: &App) -> String {
    let owner = native_register(app, "owner").await;
    app.db
        .lock()
        .unwrap()
        .execute("UPDATE auth_accounts SET role='owner' WHERE username='owner'", [])
        .unwrap();
    owner["access_token"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn native_register_returns_a_working_native_token_and_the_recovery_code() {
    let app = crate::test_support::app();
    let created = native_register(&app, "Ada.L").await;
    assert!(created["recovery_code"].as_str().is_some_and(|code| !code.is_empty()));
    assert_eq!(created["recovery_codes"], json!([created["recovery_code"]]));
    assert_eq!(created["profiles"], json!([]));
    assert!(created["profile_id"].is_null());
    assert!(created["refresh_token"].as_str().is_some());
    let access = created["access_token"].as_str().unwrap();

    let (status, me) = send(&app, "GET", "/api/auth/me", Some(access), Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{me}");
    assert_eq!(me["account"]["username"], "ada.l");
    assert_eq!(me["account"]["name"], "Ada Lovelace");
    assert_eq!(me["role"], "member");
    assert_eq!(me["profile_setup_required"], true);

    let (kind, origin, device): (String, Option<String>, String) = app
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT kind,origin,device_name FROM auth_sessions WHERE id=?1",
            [created["session_id"].as_str().unwrap()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!((kind.as_str(), origin.as_deref(), device.as_str()), ("device", Some("native"), "Pixel 9"));

    let (status, refreshed) = send(
        &app,
        "POST",
        "/api/auth/device/refresh",
        None,
        json!({"refresh_token": created["refresh_token"]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{refreshed}");
}

#[tokio::test]
async fn native_register_keeps_the_browser_rules() {
    let app = crate::test_support::app();
    for body in [
        json!({"username":"bad name","display_name":"A","password":"a-long-native-password","device_name":"Pixel"}),
        json!({"username":"short","display_name":"A","password":"too-short","device_name":"Pixel"}),
        json!({"username":"x".repeat(81),"display_name":"A","password":"a-long-native-password","device_name":"Pixel"}),
        json!({"username":"longname","display_name":"A","password":"p".repeat(257),"device_name":"Pixel"}),
        json!({"username":"nodevice","display_name":"A","password":"a-long-native-password","device_name":" "}),
        json!({"username":"badclient","display_name":"A","password":"a-long-native-password","device_name":"Pixel","client_device_id":""}),
    ] {
        let (status, error) = send(&app, "POST", "/api/auth/device/register", None, body.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body} -> {error}");
    }
    let count: i64 = app
        .db
        .lock()
        .unwrap()
        .query_row("SELECT count(*) FROM auth_accounts", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn a_taken_username_answers_409_username_taken_on_both_register_routes() {
    let app = crate::test_support::app();
    native_register(&app, "ada").await;
    for (path, body) in [
        ("/api/auth/device/register", native_body("ADA")),
        ("/api/auth/register", browser_body("ada")),
    ] {
        let (status, error) = send(&app, "POST", path, None, body).await;
        assert_eq!(status, StatusCode::CONFLICT, "{path}");
        assert_eq!(error["code"], CODE_USERNAME_TAKEN, "{path}");
        assert_eq!(error["error_code"], CODE_USERNAME_TAKEN, "{path}");
        assert_eq!(error["error"], MSG_USERNAME_TAKEN, "{path}");
    }
}

#[tokio::test]
async fn the_owner_turns_registration_off_and_both_register_routes_answer_403() {
    let app = crate::test_support::app();
    let (_, status_body) = send(&app, "GET", "/api/auth/status", None, Value::Null).await;
    assert_eq!(status_body["registration_enabled"], true);

    let owner = make_owner(&app).await;
    let member = native_register(&app, "member").await;
    let member = member["access_token"].as_str().unwrap();

    let (status, refused) = send(&app, "PATCH", "/api/auth/admin/settings", Some(member), json!({"registration_enabled": false})).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    let (status, _) = send(&app, "GET", "/api/auth/admin/settings", Some(member), Value::Null).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    for body in [json!({}), json!({"registration_enabled": "no"}), json!({"registration_enabled": false, "other": 1})] {
        let (status, _) = send(&app, "PATCH", "/api/auth/admin/settings", Some(&owner), body.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }

    let (status, saved) = send(&app, "PATCH", "/api/auth/admin/settings", Some(&owner), json!({"registration_enabled": false})).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved, json!({"registration_enabled": false}));
    let (_, read) = send(&app, "GET", "/api/auth/admin/settings", Some(&owner), Value::Null).await;
    assert_eq!(read, json!({"registration_enabled": false}));
    let (_, status_body) = send(&app, "GET", "/api/auth/status", None, Value::Null).await;
    assert_eq!(status_body["registration_enabled"], false);

    for (path, body) in [
        ("/api/auth/device/register", native_body("newcomer")),
        ("/api/auth/register", browser_body("newcomer")),
    ] {
        let (status, error) = send(&app, "POST", path, None, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
        assert_eq!(error["code"], CODE_REGISTRATION_DISABLED, "{path}");
    }

    let (status, _) = send(&app, "PATCH", "/api/auth/admin/settings", Some(&owner), json!({"registration_enabled": true})).await;
    assert_eq!(status, StatusCode::OK);
    native_register(&app, "newcomer").await;
}

#[tokio::test]
async fn creating_a_profile_with_a_catalog_avatar_clears_profile_setup_required() {
    let app = crate::test_support::app();
    let created = native_register(&app, "ada").await;
    let access = created["access_token"].as_str().unwrap();
    let (status, profile) = send(
        &app,
        "POST",
        "/api/profiles",
        Some(access),
        json!({"name": "Ada", "avatar_style": "disney", "avatar_choice": 3}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{profile}");
    assert_eq!(profile["setup_complete"], true);
    assert_eq!(profile["avatar_choice"], 3);
    let (status, me) = send(&app, "GET", "/api/auth/me", Some(access), Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{me}");
    assert_eq!(me["profile_setup_required"], false);
    assert_eq!(me["profiles"][0]["setup_complete"], true);
}
