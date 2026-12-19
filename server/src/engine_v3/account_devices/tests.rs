use crate::{auth_integration_tests::fixture, test_support::request, *};
use axum::{body::Body, http::Request};
use tower::ServiceExt;

fn session(app: &App, id: &str, account: i64, kind: &str) {
    session_with_origin(app, id, account, kind, None)
}
fn session_with_origin(app: &App, id: &str, account: i64, kind: &str, origin: Option<&str>) {
    app.db.lock().unwrap().execute("INSERT INTO auth_sessions(id,account_id,access_hash,refresh_hash,csrf_hash,kind,origin,device_name,access_expires,refresh_expires,created_at) VALUES(?1,?2,?3,?4,'unused',?5,?6,'Fixture device',?7,?7,1)",params![id,account,auth::hash(id),format!("refresh-{id}"),kind,origin,auth::now()+3600]).unwrap();
}
fn session_at(app: &App, id: &str, account: i64, kind: &str, created_at: i64) {
    app.db.lock().unwrap().execute("INSERT INTO auth_sessions(id,account_id,access_hash,refresh_hash,csrf_hash,kind,device_name,access_expires,refresh_expires,created_at) VALUES(?1,?2,?3,?4,'unused',?5,'Fixture device',?6,?6,?7)",params![id,account,auth::hash(id),format!("refresh-{id}"),kind,auth::now()+3600,created_at]).unwrap();
}

#[tokio::test]
async fn account_devices_list_the_calling_session_first_then_most_recent() {
    let app = fixture();
    session_at(&app, "oldest-browser", 1, "browser", 100);
    session_at(&app, "newest-browser", 1, "browser", 300);
    session_at(&app, "middle-device", 1, "device", 200);
    let (status, data) = request(
        &app,
        "oldest-browser",
        "GET",
        "/api/account/devices",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{data}");
    let devices = data["devices"].as_array().unwrap();
    let ids = devices
        .iter()
        .map(|device| device["id"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        ids,
        [
            "oldest-browser",
            "newest-browser",
            "middle-device",
            "s1"
        ]
    );
    assert_eq!(devices[0]["current"], true);
    assert_eq!(devices[0]["can_sign_out"], false);
    assert!(devices[1..]
        .iter()
        .all(|device| device["current"] == false && device["can_sign_out"] == true));
    let (status, data) = request(
        &app,
        "newest-browser",
        "GET",
        "/api/account/devices",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{data}");
    let devices = data["devices"].as_array().unwrap();
    let ids = devices
        .iter()
        .map(|device| device["id"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        ids,
        [
            "newest-browser",
            "oldest-browser",
            "middle-device",
            "s1"
        ]
    );
    assert_eq!(devices[0]["current"], true);
}

#[tokio::test]
async fn native_and_paired_sessions_both_list_the_account_devices() {
    let app = fixture();
    session_with_origin(&app, "paired-tv", 1, "device", Some("tv"));
    session_with_origin(&app, "own-phone", 1, "device", Some("native"));
    let (status, data) = request(&app, "own-phone", "GET", "/api/account/devices", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{data}");
    let devices = data["devices"].as_array().unwrap();
    assert!(devices
        .iter()
        .any(|device| device["id"] == "own-phone" && device["current"] == true));
    assert!(devices.iter().any(|device| device["id"] == "paired-tv"));
    let (status, data) = request(&app, "paired-tv", "GET", "/api/account/devices", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{data}");
    assert!(data["devices"]
        .as_array()
        .unwrap()
        .iter()
        .any(|device| device["id"] == "paired-tv" && device["current"] == true));
}

#[tokio::test]
async fn account_devices_include_both_kinds_and_preserve_family_scope() {
    let app = fixture();
    session(&app, "own-tv", 1, "device");
    session(&app, "other-browser", 1, "browser");
    let (status, data) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/account/devices",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{data}");
    let devices = data["devices"].as_array().unwrap();
    assert_eq!(devices.len(), 3);
    let current = devices
        .iter()
        .find(|device| device["current"] == true)
        .unwrap();
    assert_eq!(current["id"], "s1");
    assert_eq!(current["can_sign_out"], false);
    assert!(devices
        .iter()
        .any(|device| device["id"] == "own-tv" && device["kind"] == "device"));
    assert_eq!(data["account"]["id"], "1");
    assert!(!data.to_string().contains("hash"));
    assert!(!data.to_string().contains("member-token"));
    assert_eq!(
        request(
            &app,
            "own-tv",
            "GET",
            "/api/account/devices",
            Value::Null
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "DELETE",
            "/api/account/devices/s2",
            Value::Null
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "DELETE",
            "/api/account/devices/s1",
            Value::Null
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "DELETE",
            "/api/account/devices/other-browser",
            Value::Null
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        request(&app, "other-browser", "GET", "/api/auth/me", Value::Null)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "DELETE",
            "/api/account/devices/own-tv",
            Value::Null
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        request(&app, "own-tv", "GET", "/api/auth/me", Value::Null)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        request(&app, "member-token-2", "GET", "/api/auth/me", Value::Null)
            .await
            .0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn account_devices_sign_out_all_is_atomic_and_keeps_account_content() {
    let app = fixture();
    session(&app, "own-tv", 1, "device");
    let profile_count: i64 = app
        .db
        .lock()
        .unwrap()
        .query_row("SELECT count(*) FROM profiles", [], |row| row.get(0))
        .unwrap();
    {
        let db = app.db.lock().unwrap();
        db.execute("INSERT INTO favorites(profile_id,id,type,name) VALUES(1,'saved-title','movie','Saved')",[]).unwrap();
        db.execute("INSERT INTO progress(profile_id,id,type,name,position,duration,updated_at) VALUES(1,'watched-episode','series','Episode',123,900,1)",[]).unwrap();
        db.execute("INSERT INTO auth_pairings(code_hash,device_hash,device_name,expires,account_id) VALUES('approved-code','approved-device','Pending TV',?1,1)",[auth::now()+600]).unwrap();
    }
    let (status, body) = request(
        &app,
        "member-token-1",
        "DELETE",
        "/api/account/devices",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["signed_out"], true);
    assert_eq!(
        request(&app, "member-token-1", "GET", "/api/auth/me", Value::Null)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        request(&app, "own-tv", "GET", "/api/auth/me", Value::Null)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        request(&app, "member-token-2", "GET", "/api/auth/me", Value::Null)
            .await
            .0,
        StatusCode::OK
    );
    let db = app.db.lock().unwrap();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM auth_pairings WHERE account_id=1",
            [],
            |row| row.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM profiles", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        profile_count
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM auth_accounts", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        2
    );
    assert_eq!(
        db.query_row(
            "SELECT position FROM progress WHERE profile_id=1 AND id='watched-episode'",
            [],
            |row| row.get::<_, f64>(0)
        )
        .unwrap(),
        123.0
    );
    assert_eq!(
        db.query_row(
            "SELECT name FROM favorites WHERE profile_id=1 AND id='saved-title'",
            [],
            |row| row.get::<_, String>(0)
        )
        .unwrap(),
        "Saved"
    );
}

#[tokio::test]
async fn account_devices_cookie_mutations_require_csrf_and_clear_cookies() {
    let app = fixture();
    app.db
        .lock()
        .unwrap()
        .execute(
            "UPDATE auth_sessions SET csrf_hash=?1 WHERE id='s1'",
            [auth::hash("fixture-csrf")],
        )
        .unwrap();
    for csrf in [None, Some("fixture-csrf")] {
        let mut builder = Request::builder()
            .method("DELETE")
            .uri("/api/account/devices")
            .header("cookie", "viptv_session=member-token-1")
            .header("host", "fixture.invalid")
            .header("origin", "https://fixture.invalid");
        if let Some(value) = csrf {
            builder = builder.header("x-csrf-token", value);
        }
        let response = router(app.clone())
            .oneshot(builder.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            if csrf.is_some() {
                StatusCode::OK
            } else {
                StatusCode::FORBIDDEN
            }
        );
        if csrf.is_some() {
            assert_eq!(
                response
                    .headers()
                    .get_all(header::SET_COOKIE)
                    .iter()
                    .count(),
                2
            );
            assert!(response
                .headers()
                .get_all(header::SET_COOKIE)
                .iter()
                .all(|value| value.to_str().unwrap().contains("Max-Age=0")));
        }
    }
}

#[tokio::test]
async fn account_devices_kids_profile_reads_but_cannot_write() {
    let app = fixture();
    session(&app, "own-tv", 1, "device");
    app.db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO kids_profiles(profile_id,enabled) VALUES(1,1)",
            [],
        )
        .unwrap();
    let (status, data) = request(&app, "member-token-1", "GET", "/api/account/devices", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{data}");
    assert_eq!(data["can_sign_out_all"], false);
    assert_eq!(data["can_sign_out_others"], false);
    assert!(data["devices"].as_array().unwrap().iter().all(|device| device["can_rename"] == false && device["can_sign_out"] == false));
    let (_, me) = request(&app, "member-token-1", "GET", "/api/auth/me", Value::Null).await;
    assert_eq!(me["capabilities"]["manage_own_account"], false, "{me}");
    for (method, path, body) in [
        ("DELETE", "/api/account/devices/own-tv", Value::Null),
        ("DELETE", "/api/account/devices", Value::Null),
        ("POST", "/api/account/devices/sign-out-others", Value::Null),
        ("PATCH", "/api/account/devices/own-tv", json!({"name":"Den TV"})),
    ] {
        let (status, error) = request(&app, "member-token-1", method, path, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
        assert_eq!(error["error_code"], "parent_required", "{method} {path}");
    }
    let db = app.db.lock().unwrap();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM auth_sessions WHERE account_id=1 AND device_name='Fixture device'",
            [],
            |row| row.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM auth_sessions WHERE account_id=1",
            [],
            |row| row.get::<_, i64>(0)
        )
        .unwrap(),
        2
    );
}

#[tokio::test]
async fn account_devices_project_activity_platform_and_profile() {
    let app = fixture();
    session_with_origin(&app, "own-tv", 1, "device", Some("tv"));
    {
        let db = app.db.lock().unwrap();
        db.execute("UPDATE auth_sessions SET profile_id=1,device_name='Fire TV' WHERE id='own-tv'", []).unwrap();
        db.execute("INSERT INTO auth_session_activity(session_id,client,last_request,last_progress) VALUES('own-tv','android-tv/0.9.1',100,250)", []).unwrap();
    }
    let (status, data) = request(&app, "member-token-1", "GET", "/api/account/devices", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{data}");
    let tv = data["devices"].as_array().unwrap().iter().find(|device| device["id"] == "own-tv").unwrap().clone();
    assert_eq!(tv["name"], "Fire TV");
    assert_eq!(tv["origin"], "tv");
    assert_eq!(tv["client"], "android-tv/0.9.1");
    assert_eq!(tv["last_active_at"], 250);
    assert_eq!(tv["created_at"], 1);
    assert_eq!(tv["profile_id"], "1");
    assert_eq!(tv["profile_name"], "Owned");
    assert_eq!(tv["can_rename"], true);
    assert_eq!(tv["can_sign_out"], true);
    let current = &data["devices"][0];
    assert_eq!(current["id"], "s1");
    assert!(current["last_active_at"].as_i64().unwrap() > 0, "{current}");
    for leaked in ["hash", "refresh", "member-token", "client_device_id", "ip"] {
        assert!(!data["devices"].to_string().contains(&format!("\"{leaked}")), "{leaked}");
    }
}

#[tokio::test]
async fn account_devices_rename_own_sessions_for_owner_and_member() {
    let app = fixture();
    session(&app, "owner-tv", 1, "device");
    session(&app, "member-phone", 2, "device");
    for (token, id) in [("member-token-1", "owner-tv"), ("member-token-2", "member-phone"), ("member-token-2", "s2")] {
        let (status, data) = request(&app, token, "PATCH", &format!("/api/account/devices/{id}"), json!({"name":"  Bedroom\u{7} TV  "})).await;
        assert_eq!(status, StatusCode::OK, "{token} {id} {data}");
        assert_eq!(data["device"]["id"], id);
        assert_eq!(data["device"]["name"], "Bedroom TV");
        assert_eq!(data["device"]["current"], id == "s2");
    }
    let custom: i64 = app.db.lock().unwrap().query_row("SELECT count(*) FROM auth_sessions WHERE name_custom=1 AND device_name='Bedroom TV'", [], |row| row.get(0)).unwrap();
    assert_eq!(custom, 3);
    for (id, body, status, code) in [
        ("owner-tv", json!({"name":"Mine now"}), StatusCode::NOT_FOUND, "device_not_found"),
        ("missing", json!({"name":"Nothing"}), StatusCode::NOT_FOUND, "device_not_found"),
        ("member-phone", json!({"name":"   "}), StatusCode::BAD_REQUEST, "device_name_invalid"),
        ("member-phone", json!({"name":"x".repeat(81)}), StatusCode::BAD_REQUEST, "device_name_invalid"),
        ("member-phone", json!({"label":"Den"}), StatusCode::BAD_REQUEST, "device_name_invalid"),
    ] {
        let (actual, error) = request(&app, "member-token-2", "PATCH", &format!("/api/account/devices/{id}"), body).await;
        assert_eq!(actual, status, "{id} {error}");
        assert_eq!(error["error_code"], code, "{id} {error}");
    }
    let (status, data) = request(&app, "member-token-2", "PATCH", "/api/account/devices/member-phone", json!({"name":"x".repeat(80)})).await;
    assert_eq!(status, StatusCode::OK, "{data}");
    let owner_name: String = app.db.lock().unwrap().query_row("SELECT device_name FROM auth_sessions WHERE id='owner-tv'", [], |row| row.get(0)).unwrap();
    assert_eq!(owner_name, "Bedroom TV");
}

#[tokio::test]
async fn account_devices_members_sign_out_only_their_own_devices() {
    let app = fixture();
    session(&app, "owner-tv", 1, "device");
    session(&app, "member-phone", 2, "device");
    session(&app, "member-tv", 2, "device");
    let (status, error) = request(&app, "member-token-2", "DELETE", "/api/account/devices/owner-tv", Value::Null).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(error["error_code"], "device_not_found");
    let (status, data) = request(&app, "member-token-2", "DELETE", "/api/account/devices/member-phone", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{data}");
    {
        let db = app.db.lock().unwrap();
        db.execute("INSERT INTO auth_pairings(code_hash,device_hash,device_name,expires,account_id) VALUES('member-code','member-device','Pending TV',?1,2)", [auth::now() + 600]).unwrap();
        db.execute("INSERT INTO auth_pairings(code_hash,device_hash,device_name,expires,account_id) VALUES('owner-code','owner-device','Pending TV',?1,1)", [auth::now() + 600]).unwrap();
    }
    let (status, data) = request(&app, "member-token-2", "POST", "/api/account/devices/sign-out-others", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{data}");
    assert_eq!(data["signed_out"], true);
    assert_eq!(data["sessions"], 1);
    assert_eq!(request(&app, "member-token-2", "GET", "/api/auth/me", Value::Null).await.0, StatusCode::OK);
    assert_eq!(request(&app, "member-tv", "GET", "/api/auth/me", Value::Null).await.0, StatusCode::UNAUTHORIZED);
    for live in ["owner-tv", "member-token-1"] {
        assert_eq!(request(&app, live, "GET", "/api/auth/me", Value::Null).await.0, StatusCode::OK, "{live}");
    }
    let db = app.db.lock().unwrap();
    let pairings: Vec<i64> = db.prepare("SELECT account_id FROM auth_pairings").unwrap().query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
    assert_eq!(pairings, [1]);
}
