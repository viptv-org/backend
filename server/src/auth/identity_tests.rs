use super::*;
use crate::test_support::app;
use argon2::{
    password_hash::{rand_core::OsRng, PasswordHasher, SaltString},
    Argon2,
};
use axum::{
    body::{to_bytes, Body},
    http::{HeaderMap, StatusCode},
};
use std::sync::LazyLock;
use tower::ServiceExt;

const PASSWORD: &str = "identity-fixture-password";
const WRONG: &str = "not-the-fixture-password";

static PASSWORD_HASH: LazyLock<String> = LazyLock::new(|| {
    Argon2::default()
        .hash_password(PASSWORD.as_bytes(), &SaltString::generate(&mut OsRng))
        .unwrap()
        .to_string()
});

fn account(app: &App, id: i64, username: &str, role: &str) {
    app.db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO auth_accounts(id,username,name,password_hash,role,recovery_hash,created_at) VALUES(?1,?2,?2,?3,?4,'legacy-recovery',0)",
            params![id, username, PASSWORD_HASH.as_str(), role],
        )
        .unwrap();
}

fn session(app: &App, id: &str, account: i64, kind: &str, profile: Option<i64>) -> String {
    let access = format!("{id}-access");
    app.db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO auth_sessions(id,account_id,access_hash,refresh_hash,csrf_hash,profile_id,kind,origin,device_name,access_expires,refresh_expires,created_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,'Fixture',?9,?9,0)",
            params![
                id,
                account,
                hash(&access),
                hash(&format!("{id}-refresh")),
                hash(&format!("{id}-csrf")),
                profile,
                kind,
                if kind == "device" { Some("native") } else { None },
                now() + 3600
            ],
        )
        .unwrap();
    access
}

fn household() -> (App, String, String, String) {
    let a = app();
    account(&a, 1, "member1", "owner");
    account(&a, 2, "member2", "member");
    let first = session(&a, "first", 1, "browser", None);
    let second = session(&a, "second", 1, "device", None);
    let other = session(&a, "other", 2, "browser", None);
    (a, first, second, other)
}

async fn send(
    app: &App,
    method: &str,
    path: &str,
    headers: &[(&str, String)],
    body: Value,
) -> (StatusCode, HeaderMap, Value, String) {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json");
    for (name, value) in headers {
        builder = builder.header(*name, value);
    }
    let response = crate::router(app.clone())
        .oneshot(
            builder
                .body(if body.is_null() {
                    Body::empty()
                } else {
                    Body::from(body.to_string())
                })
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    (
        status,
        headers,
        serde_json::from_str(&text).unwrap_or(Value::Null),
        text,
    )
}

async fn call(app: &App, token: &str, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
    let (status, _, value, _) = send(
        app,
        method,
        path,
        &[("authorization", format!("Bearer {token}"))],
        body,
    )
    .await;
    (status, value)
}

async fn patch(app: &App, token: &str, body: Value) -> (StatusCode, Value) {
    call(app, token, "PATCH", "/api/auth/account", body).await
}

async fn step_up(app: &App, token: &str, password: &str) -> (StatusCode, Value) {
    call(app, token, "POST", "/api/auth/step-up", json!({"password": password})).await
}

async fn me(app: &App, token: &str) -> Value {
    let (status, body) = call(app, token, "GET", "/api/auth/me", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

fn stored(app: &App, id: i64) -> (String, String) {
    app.db
        .lock()
        .unwrap()
        .query_row(
            "SELECT username,name FROM auth_accounts WHERE id=?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap()
}

fn events(app: &App, kind: &str) -> i64 {
    app.db
        .lock()
        .unwrap()
        .query_row(
            "SELECT count(*) FROM auth_events WHERE kind=?1",
            [kind],
            |row| row.get(0),
        )
        .unwrap()
}

fn step_up_row(app: &App, session: &str) -> Option<i64> {
    app.db
        .lock()
        .unwrap()
        .query_row(
            "SELECT until FROM auth_step_up WHERE session_id=?1",
            [session],
            |row| row.get(0),
        )
        .optional()
        .unwrap()
}

#[tokio::test]
async fn display_name_saves_trimmed_without_a_step_up() {
    let (a, first, second, _) = household();
    let (status, body) = patch(&a, &first, json!({"name":"  Ana  "})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["account"]["name"], "Ana");
    assert_eq!(body["account"]["username"], "member1");
    assert_eq!(body["account"]["role"], "owner");
    assert_eq!(stored(&a, 1), ("member1".into(), "Ana".into()));
    assert_eq!(me(&a, &second).await["account"]["name"], "Ana");
    assert_eq!(events(&a, "name_changed"), 1);
    let (status, _) = patch(&a, &first, json!({"name":"Ana"})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(events(&a, "name_changed"), 1, "an unchanged name records nothing");
    let eighty = "é".repeat(40);
    let (status, body) = patch(&a, &first, json!({"name": eighty})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(stored(&a, 1).1, eighty);
}

#[tokio::test]
async fn invalid_identity_values_answer_400_with_a_code_and_change_nothing() {
    let (a, first, _, _) = household();
    for (body, code) in [
        (json!({"name":"   "}), "name_required"),
        (json!({"name":"é".repeat(40) + "a"}), "name_too_long"),
        (json!({"name":7}), "invalid_request"),
        (json!({}), "invalid_request"),
        (json!({"name":null,"username":null}), "invalid_request"),
        (json!({"username":"  "}), "username_required"),
        (json!({"username":"ana b"}), "username_invalid"),
        (json!({"username":"änna"}), "username_invalid"),
        (json!({"username":"a".repeat(81)}), "username_too_long"),
        (json!({"name":"Fine","username":"bad/name"}), "username_invalid"),
    ] {
        let (status, error) = patch(&a, &first, body.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {error}");
        assert_eq!(error["error_code"], code, "{body}: {error}");
        assert_eq!(stored(&a, 1), ("member1".into(), "member1".into()), "{body}");
    }
}

#[tokio::test]
async fn username_change_needs_a_step_up_bound_to_the_session_that_made_it() {
    let (a, first, second, other) = household();
    let (status, error) = patch(&a, &first, json!({"username":"Ana.B"})).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{error}");
    assert_eq!(error["error_code"], "step_up_required");
    assert!(me(&a, &first).await["security"].get("step_up_until").is_none());
    let (status, error) = step_up(&a, &first, WRONG).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["error_code"], "password_incorrect");
    assert_eq!(step_up_row(&a, "first"), None);
    let (status, granted) = step_up(&a, &first, PASSWORD).await;
    assert_eq!(status, StatusCode::OK, "{granted}");
    let until = granted["step_up_until"].as_i64().unwrap();
    assert!((now() + 295..=now() + 300).contains(&until), "{until}");
    assert_eq!(me(&a, &first).await["security"]["step_up_until"], until);
    assert!(me(&a, &second).await["security"].get("step_up_until").is_none());
    for token in [&second, &other] {
        let (status, error) = patch(&a, token, json!({"username":"elsewhere"})).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{token}");
        assert_eq!(error["error_code"], "step_up_required", "{token}");
    }
    let (status, body) = patch(&a, &first, json!({"username":"Ana.B"})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["account"]["username"], "ana.b");
    assert_eq!(stored(&a, 1).0, "ana.b");
    assert_eq!(stored(&a, 2).0, "member2");
    assert_eq!(events(&a, "username_changed"), 1);
    assert_eq!(me(&a, &second).await["account"]["username"], "ana.b", "other sessions stay signed in");
    let db = a.db.lock().unwrap();
    let login = |name: &str| {
        dispatch(
            &db,
            "/auth/login",
            None,
            &HeaderMap::new(),
            &json!({"username":name,"password":PASSWORD}),
            "",
        )
    };
    assert_eq!(login("member1").unwrap_err().0, StatusCode::UNAUTHORIZED);
    assert!(login("ana.b").is_ok());
}

#[tokio::test]
async fn the_current_username_in_any_case_needs_no_step_up() {
    let (a, first, _, _) = household();
    let (status, body) = patch(&a, &first, json!({"username":" MEMBER1 ","name":"Member One"})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(stored(&a, 1), ("member1".into(), "Member One".into()));
    assert_eq!(events(&a, "username_changed"), 0);
}

#[tokio::test]
async fn a_taken_username_answers_409_only_after_step_up_and_leaks_nothing() {
    let (a, first, _, _) = household();
    a.db.lock()
        .unwrap()
        .execute("UPDATE auth_accounts SET name='Secret Person' WHERE id=2", [])
        .unwrap();
    let (status, error) = patch(&a, &first, json!({"username":"MEMBER2"})).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "no step-up, no lookup: {error}");
    assert_eq!(error["error_code"], "step_up_required");
    assert_eq!(step_up(&a, &first, PASSWORD).await.0, StatusCode::OK);
    let (status, _, error, text) = send(
        &a,
        "PATCH",
        "/api/auth/account",
        &[("authorization", format!("Bearer {first}"))],
        json!({"username":" Member2 ","name":"Changed"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{text}");
    assert_eq!(error["error_code"], "username_taken");
    assert!(!text.contains("Secret Person") && !text.contains("\"2\""), "{text}");
    assert_eq!(stored(&a, 1), ("member1".into(), "member1".into()), "a refused write saves nothing");
    let count: i64 = a
        .db
        .lock()
        .unwrap()
        .query_row("SELECT count(*) FROM auth_username_changes", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 0, "a taken name uses no change");
}

#[tokio::test]
async fn three_username_changes_per_day_then_429() {
    let (a, first, _, _) = household();
    assert_eq!(step_up(&a, &first, PASSWORD).await.0, StatusCode::OK);
    for name in ["one", "two", "three"] {
        let (status, body) = patch(&a, &first, json!({"username":name})).await;
        assert_eq!(status, StatusCode::OK, "{name}: {body}");
    }
    let (status, error) = patch(&a, &first, json!({"username":"four"})).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{error}");
    assert_eq!(error["error_code"], "username_change_limited");
    assert_eq!(stored(&a, 1).0, "three");
    let (status, _) = patch(&a, &first, json!({"name":"Still editable"})).await;
    assert_eq!(status, StatusCode::OK, "the limit covers usernames only");
    a.db.lock()
        .unwrap()
        .execute(
            "UPDATE auth_username_changes SET changed_at=changed_at-86400 WHERE rowid=(SELECT min(rowid) FROM auth_username_changes)",
            [],
        )
        .unwrap();
    let (status, body) = patch(&a, &first, json!({"username":"four"})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn the_old_username_is_free_at_once() {
    let (a, first, _, other) = household();
    assert_eq!(step_up(&a, &first, PASSWORD).await.0, StatusCode::OK);
    assert_eq!(patch(&a, &first, json!({"username":"renamed"})).await.0, StatusCode::OK);
    assert_eq!(step_up(&a, &other, PASSWORD).await.0, StatusCode::OK);
    let (status, body) = patch(&a, &other, json!({"username":"member1"})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(stored(&a, 2).0, "member1");
}

#[tokio::test]
async fn an_expired_step_up_is_refused_and_rotation_or_sign_out_never_extend_it() {
    let (a, first, second, _) = household();
    assert_eq!(step_up(&a, &second, PASSWORD).await.0, StatusCode::OK);
    let until = step_up_row(&a, "second").unwrap();
    let (status, _, rotated, _) = send(
        &a,
        "POST",
        "/api/auth/device/refresh",
        &[],
        json!({"refresh_token":"second-refresh"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{rotated}");
    assert_eq!(step_up_row(&a, "second"), Some(until), "rotation keeps the window as it was");
    let rotated = rotated["access_token"].as_str().unwrap().to_owned();
    a.db.lock()
        .unwrap()
        .execute("UPDATE auth_step_up SET until=?1", [now() - 1])
        .unwrap();
    let (status, error) = patch(&a, &rotated, json!({"username":"late"})).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{error}");
    assert_eq!(error["error_code"], "step_up_required");
    assert!(me(&a, &rotated).await["security"].get("step_up_until").is_none());
    assert_eq!(step_up(&a, &first, PASSWORD).await.0, StatusCode::OK);
    let (status, _) = call(&a, &first, "POST", "/api/auth/logout", json!({})).await;
    assert!(status.is_success(), "{status}");
    assert_eq!(step_up_row(&a, "first"), None, "signing out ends the window");
}

#[tokio::test]
async fn five_wrong_passwords_in_15_minutes_lock_step_up_for_15_minutes() {
    let (a, first, second, other) = household();
    {
        let db = a.db.lock().unwrap();
        for _ in 0..4 {
            db.execute(
                "INSERT INTO auth_step_up_failures(account_id,at) VALUES(1,?1)",
                [now() - 901],
            )
            .unwrap();
        }
    }
    let (status, error) = step_up(&a, &first, WRONG).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "failures older than 15 minutes do not count: {error}");
    for attempt in 2..=5 {
        let (status, error) = step_up(&a, &first, WRONG).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "attempt {attempt}");
        assert_eq!(error["error_code"], "password_incorrect", "attempt {attempt}");
    }
    assert_eq!(events(&a, "step_up_locked"), 1);
    for token in [&first, &second] {
        let (status, headers, error, text) = send(
            &a,
            "POST",
            "/api/auth/step-up",
            &[("authorization", format!("Bearer {token}"))],
            json!({"password": PASSWORD}),
        )
        .await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{text}");
        assert_eq!(error["error_code"], "step_up_locked");
        let retry: i64 = headers["retry-after"].to_str().unwrap().parse().unwrap();
        assert!((890..=900).contains(&retry), "{retry}");
        assert!(!text.contains(PASSWORD));
    }
    assert_eq!(step_up_row(&a, "first"), None);
    assert_eq!(step_up_row(&a, "second"), None);
    assert_eq!(step_up(&a, &other, PASSWORD).await.0, StatusCode::OK, "the lock is per account");
    a.db.lock()
        .unwrap()
        .execute("UPDATE auth_step_up_locks SET until=?1", [now() - 1])
        .unwrap();
    assert_eq!(step_up(&a, &first, PASSWORD).await.0, StatusCode::OK);
}

#[tokio::test]
async fn step_up_rejects_a_missing_password_without_counting_it_and_never_echoes_one() {
    let (a, first, _, _) = household();
    for body in [json!({}), json!({"password":""}), json!({"password":7}), json!({"password":"x".repeat(257)})] {
        let (status, error) = call(&a, &first, "POST", "/api/auth/step-up", body.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(error["error_code"], "invalid_request", "{body}");
    }
    let (_, _, _, text) = send(
        &a,
        "POST",
        "/api/auth/step-up",
        &[("authorization", format!("Bearer {first}"))],
        json!({"password": WRONG}),
    )
    .await;
    assert!(!text.contains(WRONG), "{text}");
    let failures: i64 = a
        .db
        .lock()
        .unwrap()
        .query_row("SELECT count(*) FROM auth_step_up_failures", [], |row| row.get(0))
        .unwrap();
    assert_eq!(failures, 1);
}

#[tokio::test]
async fn a_locked_kids_profile_gets_parent_required_before_any_identity_write() {
    let (a, _, _, _) = household();
    {
        let db = a.db.lock().unwrap();
        db.execute(
            "INSERT INTO profiles(id,name,avatar_seed,presentation_complete) VALUES(10,'Kid','seed',1)",
            [],
        )
        .unwrap();
        db.execute("INSERT INTO profile_owners(profile_id,account_id,created_at) VALUES(10,1,0)", [])
            .unwrap();
        db.execute(
            "INSERT INTO kids_profiles(profile_id,enabled,max_age,revision) VALUES(10,1,12,1)",
            [],
        )
        .unwrap();
    }
    let kid = session(&a, "kid", 1, "device", Some(10));
    for (path, method, body) in [
        ("/api/auth/account", "PATCH", json!({"name":"Kid edit"})),
        ("/api/auth/account", "PATCH", json!({"username":"kid"})),
        ("/api/auth/step-up", "POST", json!({"password": PASSWORD})),
        ("/api/auth/recovery-codes", "POST", json!({})),
    ] {
        let (status, error) = call(&a, &kid, method, path, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {error}");
        assert_eq!(error["error_code"], "parent_required", "{path}: {error}");
    }
    assert_eq!(step_up_row(&a, "kid"), None);
    assert_eq!(stored(&a, 1), ("member1".into(), "member1".into()));
    assert_eq!(me(&a, &kid).await["account"]["username"], "member1", "reads stay open");
    a.db.lock()
        .unwrap()
        .execute("INSERT INTO parent_grants(session_id,expires) VALUES('kid',?1)", [now() + 60])
        .unwrap();
    assert_eq!(patch(&a, &kid, json!({"name":"Parent edit"})).await.0, StatusCode::OK);
    assert_eq!(step_up(&a, &kid, PASSWORD).await.0, StatusCode::OK);
}

#[tokio::test]
async fn recovery_codes_need_a_step_up_and_report_when_they_were_made() {
    let (a, first, _, _) = household();
    let security = me(&a, &first).await["security"].clone();
    assert_eq!(security["recovery_code_set"], true);
    assert_eq!(security["password_login"], true);
    assert_eq!(security["totp_enabled"], false);
    assert_eq!(security["passkeys"], 0);
    assert!(security.get("recovery_generated_at").is_none(), "{security}");
    let (status, error) = call(&a, &first, "POST", "/api/auth/recovery-codes", json!({})).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{error}");
    assert_eq!(error["error_code"], "step_up_required");
    let legacy: String = a
        .db
        .lock()
        .unwrap()
        .query_row("SELECT recovery_hash FROM auth_accounts WHERE id=1", [], |row| row.get(0))
        .unwrap();
    assert_eq!(legacy, "legacy-recovery", "a refused request keeps the current code");
    assert_eq!(step_up(&a, &first, PASSWORD).await.0, StatusCode::OK);
    let (status, codes) = call(&a, &first, "POST", "/api/auth/recovery-codes", json!({})).await;
    assert_eq!(status, StatusCode::OK, "{codes}");
    assert_eq!(codes["recovery_codes"].as_array().unwrap().len(), 1);
    let made = me(&a, &first).await["security"]["recovery_generated_at"]
        .as_i64()
        .unwrap();
    assert!((now() - 5..=now()).contains(&made), "{made}");
}

#[tokio::test]
async fn cookie_sessions_need_csrf_for_identity_writes() {
    let (a, _, _, _) = household();
    let cookie = "viptv_session=first-access".to_owned();
    let base = [
        ("host", "tv.example".to_owned()),
        ("origin", "https://tv.example".to_owned()),
        ("cookie", cookie),
    ];
    for path in ["/api/auth/account", "/api/auth/step-up"] {
        let method = if path.ends_with("account") { "PATCH" } else { "POST" };
        let (status, _, _, text) = send(&a, method, path, &base, json!({"name":"Forged","password":PASSWORD})).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {text}");
    }
    assert_eq!(stored(&a, 1).1, "member1");
    let mut with_csrf = base.to_vec();
    with_csrf.push(("x-csrf-token", "first-csrf".into()));
    let (status, _, _, text) = send(&a, "PATCH", "/api/auth/account", &with_csrf, json!({"name":"Real"})).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert_eq!(stored(&a, 1).1, "Real");
}

#[tokio::test]
async fn removing_an_account_removes_its_step_up_and_username_history() {
    let (a, first, _, _) = household();
    assert_eq!(step_up(&a, &first, PASSWORD).await.0, StatusCode::OK);
    assert_eq!(patch(&a, &first, json!({"username":"gone"})).await.0, StatusCode::OK);
    a.db.lock()
        .unwrap()
        .execute("INSERT INTO auth_step_up_failures(account_id,at) VALUES(1,?1)", [now()])
        .unwrap();
    a.db.lock().unwrap().execute("DELETE FROM auth_accounts WHERE id=1", []).unwrap();
    let db = a.db.lock().unwrap();
    for table in ["auth_step_up", "auth_step_up_failures", "auth_username_changes"] {
        let left: i64 = db
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| row.get(0))
            .unwrap();
        assert_eq!(left, 0, "{table}");
    }
}
