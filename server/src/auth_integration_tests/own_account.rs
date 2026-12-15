use super::*;

fn member_app() -> App {
    let app = fixture();
    app.db.lock().unwrap().execute_batch("INSERT INTO profiles(id,name,avatar_seed,presentation_complete) VALUES(2,'Member','fixture-two',1); INSERT INTO profile_owners(profile_id,account_id,created_at) VALUES(2,2,0); INSERT INTO auth_profiles VALUES(2,2); UPDATE auth_sessions SET profile_id=2 WHERE account_id=2;").unwrap();
    app
}

fn lock_member_on_kids_profile(app: &App, unlocked: bool) {
    let db = app.db.lock().unwrap();
    db.execute("INSERT INTO kids_profiles(profile_id,enabled) VALUES(2,1) ON CONFLICT(profile_id) DO UPDATE SET enabled=1", []).unwrap();
    db.execute("DELETE FROM parent_grants WHERE session_id='s2'", []).unwrap();
    if unlocked {
        db.execute("INSERT INTO parent_grants(session_id,expires) VALUES('s2',?1)", [util::now() + 120]).unwrap();
    }
}

fn sessions(app: &App, account: i64) -> Vec<String> {
    let db = app.db.lock().unwrap();
    let mut statement = db.prepare("SELECT id FROM auth_sessions WHERE account_id=?1 ORDER BY id").unwrap();
    statement.query_map([account], |row| row.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap()
}

fn pin_configured(app: &App, account: i64) -> bool {
    app.db.lock().unwrap().query_row("SELECT EXISTS(SELECT 1 FROM parent_controls WHERE account_id=?1)", [account], |row| row.get(0)).unwrap()
}

#[tokio::test]
async fn manage_own_account_is_true_for_every_account_session_and_false_on_a_locked_kids_profile() {
    let app = member_app();
    let tv = secondary_session(&app, "member-tv", 2, "device");
    for (token, admin) in [("member-token-1", true), ("member-token-2", false), (tv.as_str(), false)] {
        let (status, me) = request(&app, token, "GET", "/api/auth/me", Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{me}");
        assert_eq!(me["capabilities"]["manage_own_account"], true, "{token}");
        assert_eq!(me["capabilities"]["manage_account"], admin, "{token}");
        let (_, bootstrap) = request(&app, token, "GET", "/api/bootstrap", Value::Null).await;
        assert_eq!(bootstrap["capabilities"], me["capabilities"], "{token}");
    }
    lock_member_on_kids_profile(&app, false);
    let (_, me) = request(&app, "member-token-2", "GET", "/api/auth/me", Value::Null).await;
    assert_eq!(me["capabilities"]["manage_own_account"], false);
    lock_member_on_kids_profile(&app, true);
    let (_, me) = request(&app, "member-token-2", "GET", "/api/auth/me", Value::Null).await;
    assert_eq!(me["capabilities"]["manage_own_account"], true);
}

#[tokio::test]
async fn a_member_sets_changes_and_removes_its_own_household_pin() {
    let app = member_app();
    for (body, configured) in [
        (json!({"pin":"7248"}), true),
        (json!({"pin":"1357","current_pin":"7248"}), true),
        (json!({"pin":"","current_pin":"1357"}), false),
    ] {
        let (status, reply) = request(&app, "member-token-2", "PUT", "/api/parent/pin", body).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert_eq!(reply["pin_configured"], configured);
        assert_eq!(pin_configured(&app, 2), configured);
        assert!(!pin_configured(&app, 1));
    }
}

#[tokio::test]
async fn a_member_signs_out_its_own_devices_and_never_another_accounts() {
    let app = member_app();
    secondary_session(&app, "owner-browser", 1, "browser");
    secondary_session(&app, "owner-tv", 1, "device");
    secondary_session(&app, "member-browser", 2, "browser");
    secondary_session(&app, "member-tv", 2, "device");
    secondary_session(&app, "member-tv-two", 2, "device");
    let owner_sessions = sessions(&app, 1);
    for (method, path, body) in [
        ("DELETE", "/api/account/devices/owner-browser", Value::Null),
        ("DELETE", "/api/account/devices/owner-tv", Value::Null),
        ("DELETE", "/api/account/devices/missing", Value::Null),
        ("DELETE", "/api/devices/owner-tv", Value::Null),
        ("DELETE", "/api/devices/missing", Value::Null),
        ("POST", "/api/auth/device/revoke", json!({"session_id":"owner-tv"})),
        ("POST", "/api/device/revoke-own", json!({"session_id":"owner-tv"})),
        ("POST", "/api/auth/device/revoke", json!({"session_id":"missing"})),
    ] {
        let (status, error) = request(&app, "member-token-2", method, path, body).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {path}: {error}");
        assert_eq!(error["error_code"], "device_not_found", "{method} {path}");
    }
    assert_eq!(sessions(&app, 1), owner_sessions);
    for (method, path, body) in [
        ("DELETE", "/api/account/devices/member-browser", Value::Null),
        ("DELETE", "/api/devices/member-tv", Value::Null),
        ("POST", "/api/auth/device/revoke", json!({"session_id":"member-tv-two"})),
    ] {
        let (status, reply) = request(&app, "member-token-2", method, path, body).await;
        assert_eq!(status, StatusCode::OK, "{method} {path}: {reply}");
    }
    assert_eq!(sessions(&app, 2), vec!["s2".to_string()]);
    secondary_session(&app, "member-phone", 2, "device");
    let (status, reply) = request(&app, "member-token-2", "DELETE", "/api/account/devices", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert!(sessions(&app, 2).is_empty());
    assert_eq!(sessions(&app, 1), owner_sessions);
}

#[tokio::test]
async fn a_locked_kids_profile_gets_parent_required_on_every_own_account_write() {
    let app = member_app();
    secondary_session(&app, "member-browser", 2, "browser");
    secondary_session(&app, "member-tv", 2, "device");
    let gateway = json!({"name":"Kids","endpoint":"https://gateway.example","namespace":"main","integration_key":format!("pgk_{}", "a".repeat(64))});
    let writes = [
        ("PUT", "/api/parent/pin", json!({"pin":"7248"})),
        ("DELETE", "/api/account/devices/member-browser", Value::Null),
        ("DELETE", "/api/account/devices", Value::Null),
        ("DELETE", "/api/auth/sessions", Value::Null),
        ("DELETE", "/api/devices/member-tv", Value::Null),
        ("POST", "/api/auth/device/revoke", json!({"session_id":"member-tv"})),
        ("POST", "/api/gateways", gateway.clone()),
        ("PUT", "/api/gateways/unknown", gateway),
        ("PATCH", "/api/gateways/unknown", json!({"enabled":false})),
        ("DELETE", "/api/gateways/unknown", Value::Null),
        ("GET", "/api/gateways/unknown/grants", Value::Null),
        ("PUT", "/api/gateways/unknown/grants", json!({"account_id":1,"enabled":true})),
    ];
    let own: crate::gateway::registry::Registration = serde_json::from_value(json!({"name":"Kids","endpoint":"https://gateway.example","namespace":"kids","integration_key":format!("pgk_{}", "b".repeat(64))})).unwrap();
    crate::gateway::registry::register(&app.db.lock().unwrap(), app.secret_vault.as_ref().unwrap(), 2, own).unwrap();
    lock_member_on_kids_profile(&app, false);
    let before = sessions(&app, 2);
    for (method, path, body) in writes.clone() {
        let (status, error) = request(&app, "member-token-2", method, path, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}: {error}");
        assert_eq!(error["error_code"], "parent_required", "{method} {path}");
    }
    assert_eq!(sessions(&app, 2), before);
    assert!(!pin_configured(&app, 2));
    for path in ["/api/parent/status", "/api/account/devices"] {
        assert_eq!(request(&app, "member-token-2", "GET", path, Value::Null).await.0, StatusCode::OK, "{path}");
    }
    let (status, listed) = request(&app, "member-token-2", "GET", "/api/gateways", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(listed["items"].as_array().unwrap().len(), 1);
    assert_eq!(listed["items"][0]["can_manage"], false, "a locked kids profile reads its gateways without managing them");
    lock_member_on_kids_profile(&app, true);
    let (_, listed) = request(&app, "member-token-2", "GET", "/api/gateways", Value::Null).await;
    assert_eq!(listed["items"][0]["can_manage"], true);
    let (status, reply) = request(&app, "member-token-2", "PUT", "/api/parent/pin", json!({"pin":"7248"})).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    lock_member_on_kids_profile(&app, true);
    let (status, reply) = request(&app, "member-token-2", "DELETE", "/api/devices/member-tv", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    lock_member_on_kids_profile(&app, false);
    let (status, error) = request(&app, "member-token-2", "PUT", "/api/parent/pin", json!({"pin":"1357","current_pin":"7248"})).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "a known PIN does not stand in for unlocking: {error}");
    assert_eq!(error["error_code"], "parent_required");
    assert_eq!(request(&app, "member-token-2", "POST", "/api/auth/logout", json!({})).await.0, StatusCode::OK);
}

#[tokio::test]
async fn server_administration_answers_owner_required_to_a_member() {
    let app = member_app();
    secondary_session(&app, "member-tv", 2, "device");
    secondary_session(&app, "owner-tv", 1, "device");
    for (method, path) in [
        ("GET", "/api/auth/accounts"),
        ("GET", "/api/accounts"),
        ("GET", "/api/admin/devices"),
        ("GET", "/api/auth/events"),
        ("DELETE", "/api/admin/devices/owner-tv"),
        ("DELETE", "/api/admin/devices/member-tv"),
    ] {
        let (status, error) = request(&app, "member-token-2", method, path, Value::Null).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}: {error}");
        assert_eq!(error["error_code"], "owner_required", "{method} {path}");
    }
    assert!(sessions(&app, 1).contains(&"owner-tv".to_string()));
    for (method, path) in [
        ("GET", "/api/auth/accounts"),
        ("GET", "/api/admin/devices"),
        ("GET", "/api/auth/events"),
        ("DELETE", "/api/admin/devices/member-tv"),
    ] {
        let (status, reply) = request(&app, "member-token-1", method, path, Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{method} {path}: {reply}");
    }
    assert!(!sessions(&app, 2).contains(&"member-tv".to_string()));
}
