use super::renewal_refusal::{device, renew, sessions, RENEWALS};
use super::*;
use crate::test_support::request;
use axum::http::StatusCode;

const OWNER: &str = "member-token-1";
const REFRESH_PATH: &str = "/api/auth/device/refresh";

fn answer(path: &str, body: &Value) -> Value {
    if path == REFRESH_PATH { body.clone() } else { body["tokens"].clone() }
}

async fn renewed(app: &App, path: &str, token: &Value) -> Value {
    let (status, body) = renew(app, path, token).await;
    assert_eq!(status, StatusCode::OK, "{path}: {body}");
    answer(path, &body)
}

async fn refused(app: &App, path: &str, token: &Value) {
    let (status, body) = renew(app, path, token).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}: {body}");
}

fn signed_in(app: &App, device: &Value) -> bool {
    sessions(app).iter().any(|id| device["session_id"] == json!(id))
}

fn access(answer: &Value) -> &str {
    answer["access_token"].as_str().unwrap()
}

fn change(app: &App, sql: &str) {
    app.db.lock().unwrap().execute_batch(sql).unwrap();
}

fn events(app: &App, kind: &str) -> i64 {
    let db = app.db.lock().unwrap();
    db.query_row("SELECT count(*) FROM auth_events WHERE kind=?1", [kind], |row| row.get(0)).unwrap()
}

#[tokio::test]
async fn a_device_that_never_got_the_answer_renews_again_with_the_old_token() {
    for first in RENEWALS {
        for again in RENEWALS {
            let app = crate::auth_integration_tests::fixture();
            let tv = device(&app, "TV");
            let lost = renewed(&app, first, &tv["refresh_token"]).await;
            let arrived = renewed(&app, again, &tv["refresh_token"]).await;
            assert_eq!(arrived["session_id"], tv["session_id"], "{first} {again}");
            assert_ne!(arrived["refresh_token"], lost["refresh_token"], "{first} {again}");

            let (status, _) = request(&app, access(&lost), "GET", "/api/auth/me", Value::Null).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{first} {again}");
            let (status, me) = request(&app, access(&arrived), "GET", "/api/auth/me", Value::Null).await;
            assert_eq!(status, StatusCode::OK, "{first} {again}: {me}");
            renewed(&app, again, &arrived["refresh_token"]).await;
        }
    }
}

#[tokio::test]
async fn an_answer_lost_again_and_again_never_signs_the_device_out() {
    for path in RENEWALS {
        let app = crate::auth_integration_tests::fixture();
        let tv = device(&app, "TV");
        let mut arrived = renewed(&app, path, &tv["refresh_token"]).await;
        for _ in 0..5 {
            arrived = renewed(&app, path, &tv["refresh_token"]).await;
        }
        renewed(&app, path, &arrived["refresh_token"]).await;
    }
}

#[tokio::test]
async fn once_the_answer_was_used_the_old_token_ends_the_sign_in() {
    for path in RENEWALS {
        for used_by in ["renewal", "boot renewal", "request", "boot", "home screen"] {
            let app = crate::auth_integration_tests::fixture();
            let (tv, other) = (device(&app, "TV"), device(&app, "Other"));
            let arrived = renewed(&app, path, &tv["refresh_token"]).await;
            let (route, method, bearer, body) = match used_by {
                "renewal" => (REFRESH_PATH, "POST", "", json!({"refresh_token":arrived["refresh_token"]})),
                "boot renewal" => ("/api/v4/boot", "POST", "", json!({"refresh_token":arrived["refresh_token"]})),
                "request" => ("/api/auth/me", "GET", access(&arrived), Value::Null),
                "boot" => ("/api/v4/boot", "POST", access(&arrived), json!({})),
                _ => ("/api/v4/home-screen", "POST", "", json!({"refresh_token":arrived["refresh_token"],"profile":"1"})),
            };
            let (status, body) = request(&app, bearer, method, route, body).await;
            assert_eq!(status, StatusCode::OK, "{path} {used_by}: {body}");

            refused(&app, path, &tv["refresh_token"]).await;
            assert!(!signed_in(&app, &tv), "{path} {used_by}");
            assert_eq!(events(&app, "refresh_replay"), 1, "{path} {used_by}");
            assert!(signed_in(&app, &other), "{path} {used_by}");
        }
    }
}

#[tokio::test]
async fn a_replaced_answer_counts_as_a_used_token() {
    for path in RENEWALS {
        let app = crate::auth_integration_tests::fixture();
        let tv = device(&app, "TV");
        let replaced = renewed(&app, path, &tv["refresh_token"]).await;
        renewed(&app, path, &tv["refresh_token"]).await;
        refused(&app, path, &replaced["refresh_token"]).await;
        assert!(!signed_in(&app, &tv), "{path}");
        assert_eq!(events(&app, "refresh_replay"), 1, "{path}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn requests_at_the_same_moment_leave_one_living_answer() {
    for path in RENEWALS {
        let app = crate::auth_integration_tests::fixture();
        let tv = device(&app, "TV");
        let requests: Vec<_> = (0..6)
            .map(|_| {
                let (app, token) = (app.clone(), tv["refresh_token"].clone());
                crate::test_support::spawn(async move { renewed(&app, path, &token).await })
            })
            .collect();
        let mut answers = Vec::new();
        for request in requests {
            answers.push(request.await.unwrap());
        }
        let db = app.db.lock().unwrap();
        let count = |sql: &str, token: &Value| -> i64 {
            db.query_row(sql, [hash(token.as_str().unwrap())], |row| row.get(0)).unwrap()
        };
        let living = |answer: &&Value| count("SELECT count(*) FROM auth_sessions WHERE refresh_hash=?1", &answer["refresh_token"]) == 1;
        assert_eq!(answers.iter().filter(living).count(), 1, "{path}");
        let revoked = |answer: &&Value| count("SELECT count(*) FROM auth_refresh_used WHERE hash=?1", &answer["refresh_token"]) == 1;
        assert_eq!(answers.iter().filter(revoked).count(), 5, "{path}");
        assert!(answers.iter().all(|answer| living(&answer) != revoked(&answer)), "{path}");
    }
}

#[tokio::test]
async fn a_request_with_an_answer_that_was_just_replaced_is_refused() {
    let app = crate::auth_integration_tests::fixture();
    let tv = device(&app, "TV");
    let lost = renewed(&app, REFRESH_PATH, &tv["refresh_token"]).await;
    let read = {
        let db = app.db.lock().unwrap();
        crate::db_pool::lookup_session_and_lease(&db, &hash(access(&lost))).unwrap().unwrap()
    };
    let arrived = renewed(&app, REFRESH_PATH, &tv["refresh_token"]).await;
    assert_eq!(successor_used(&app, &read).unwrap_err().0, StatusCode::UNAUTHORIZED);
    renewed(&app, REFRESH_PATH, &arrived["refresh_token"]).await;
}

#[tokio::test]
async fn the_old_token_keeps_its_own_expiry() {
    for path in RENEWALS {
        let app = crate::auth_integration_tests::fixture();
        let tv = device(&app, "TV");
        let expiry = now() + 1000;
        change(&app, &format!("UPDATE auth_sessions SET refresh_expires={expiry} WHERE kind='device'"));
        renewed(&app, path, &tv["refresh_token"]).await;
        renewed(&app, path, &tv["refresh_token"]).await;
        let kept: i64 = {
            let db = app.db.lock().unwrap();
            db.query_row("SELECT exchanged_expires FROM auth_sessions WHERE kind='device'", [], |row| row.get(0)).unwrap()
        };
        assert_eq!(kept, expiry, "{path}");

        change(&app, "UPDATE auth_sessions SET exchanged_expires=1 WHERE kind='device'");
        refused(&app, path, &tv["refresh_token"]).await;
    }
}

#[tokio::test]
async fn a_paired_tv_renews_again_after_its_used_token_record_is_gone() {
    for path in RENEWALS {
        let app = crate::auth_integration_tests::fixture();
        let tv = device(&app, "TV");
        renewed(&app, path, &tv["refresh_token"]).await;
        change(&app, "DELETE FROM auth_refresh_used");
        let arrived = renewed(&app, path, &tv["refresh_token"]).await;
        renewed(&app, path, &arrived["refresh_token"]).await;
        refused(&app, path, &tv["refresh_token"]).await;
        assert_eq!(events(&app, "refresh_replay"), 1, "{path}");
    }
}

#[tokio::test]
async fn a_sign_out_or_a_revoked_device_ends_the_old_token() {
    for path in RENEWALS {
        for ended_by in ["revoked", "all signed out", "others signed out"] {
            let app = crate::auth_integration_tests::fixture();
            let tv = device(&app, "TV");
            renewed(&app, path, &tv["refresh_token"]).await;
            let (route, method, body) = match ended_by {
                "revoked" => ("/api/auth/device/revoke", "POST", json!({"session_id":tv["session_id"]})),
                "all signed out" => ("/api/account/devices", "DELETE", Value::Null),
                _ => ("/api/account/devices/sign-out-others", "POST", json!({})),
            };
            let (status, body) = request(&app, OWNER, method, route, body).await;
            assert_eq!(status, StatusCode::OK, "{path} {ended_by}: {body}");
            refused(&app, path, &tv["refresh_token"]).await;
            assert!(!signed_in(&app, &tv), "{path} {ended_by}");
        }
    }
}

#[tokio::test]
async fn a_device_that_signs_out_cannot_return_with_the_old_token() {
    for path in RENEWALS {
        let app = crate::auth_integration_tests::fixture();
        let tv = device(&app, "TV");
        renewed(&app, path, &tv["refresh_token"]).await;
        let arrived = renewed(&app, path, &tv["refresh_token"]).await;
        let (status, body) = request(&app, access(&arrived), "POST", "/api/auth/logout", json!({})).await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
        refused(&app, path, &tv["refresh_token"]).await;
        assert!(!signed_in(&app, &tv), "{path}");
    }
}

#[tokio::test]
async fn a_disabled_account_ends_the_old_token() {
    for path in RENEWALS {
        let app = crate::auth_integration_tests::fixture();
        let tv = device(&app, "TV");
        renewed(&app, path, &tv["refresh_token"]).await;
        change(&app, "UPDATE auth_accounts SET disabled=1 WHERE id=1");
        refused(&app, path, &tv["refresh_token"]).await;
        assert!(!signed_in(&app, &tv), "{path}");
    }
}

#[tokio::test]
async fn renewing_again_neither_lifts_a_lockout_nor_escapes_the_renewal_limit() {
    let app = crate::auth_integration_tests::fixture();
    let tv = device(&app, "TV");
    let bucket = super::super::lockout::account_bucket(1);
    for _ in 0..super::super::lockout::MAX_FAILURES {
        super::super::lockout::record_failure(&app.db.lock().unwrap(), &bucket).unwrap();
    }
    for _ in 0..30 {
        renewed(&app, REFRESH_PATH, &tv["refresh_token"]).await;
    }
    assert!(super::super::lockout::check(&app.db.lock().unwrap(), &bucket).is_err());
    let (status, body) = renew(&app, REFRESH_PATH, &tv["refresh_token"]).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
}

#[tokio::test]
async fn a_token_renewed_by_a_server_that_does_not_know_the_rule_counts_as_used() {
    for path in RENEWALS {
        let app = crate::auth_integration_tests::fixture();
        let tv = device(&app, "TV");
        renewed(&app, path, &tv["refresh_token"]).await;
        change(&app, "UPDATE auth_sessions SET refresh_hash='renewed elsewhere' WHERE kind='device'");
        refused(&app, path, &tv["refresh_token"]).await;
        assert!(!signed_in(&app, &tv), "{path}");
    }
}

#[tokio::test]
async fn a_pooled_server_notices_the_first_use_of_an_answer() {
    for used_by in ["/api/auth/me", "/api/v4/boot", "/api/v4/home-screen"] {
        let dir = tempfile::tempdir().unwrap();
        let db = Connection::open(dir.path().join("viptv.sqlite")).unwrap();
        let app = crate::auth_integration_tests::seeded(crate::App::new(db, reqwest::Client::new()).unwrap());
        assert!(app.read_pool.is_pooled());
        let tv = device(&app, "TV");
        renewed(&app, REFRESH_PATH, &tv["refresh_token"]).await;
        let arrived = renewed(&app, REFRESH_PATH, &tv["refresh_token"]).await;
        let (method, bearer, body) = match used_by {
            "/api/auth/me" => ("GET", access(&arrived), Value::Null),
            "/api/v4/boot" => ("POST", access(&arrived), json!({})),
            _ => ("POST", "", json!({"refresh_token":arrived["refresh_token"],"profile":"1"})),
        };
        let (status, body) = request(&app, bearer, method, used_by, body).await;
        assert_eq!(status, StatusCode::OK, "{used_by}: {body}");
        refused(&app, REFRESH_PATH, &tv["refresh_token"]).await;
        assert!(!signed_in(&app, &tv), "{used_by}");
    }
}

#[test]
fn a_password_change_ends_the_old_token() {
    let db = db();
    let (claimed, _) = claim(&db);
    let tv = session(&db, 1, Some(1), "device", "TV").unwrap().0;
    let renew = |token: &Value| {
        dispatch(&db, "/auth/device/refresh", None, &HeaderMap::new(), &json!({"refresh_token":token}), SESSION_TOKEN)
    };
    renew(&tv["refresh_token"]).unwrap();
    renew(&tv["refresh_token"]).unwrap();
    dispatch(
        &db,
        "/auth/password",
        Some(password_principal(claimed["session_id"].as_str().unwrap().to_owned())),
        &headers(),
        &json!({"current_password":"a-long-owner-password","new_password":"another-long-owner-password"}),
        SESSION_TOKEN,
    )
    .unwrap();
    assert_eq!(renew(&tv["refresh_token"]).unwrap_err().1, "Refresh token reuse detected");
}

#[test]
fn a_long_run_of_lost_answers_still_remembers_the_old_token_as_used() {
    let db = db();
    claim(&db);
    let tv = session(&db, 1, Some(1), "device", "TV").unwrap().0;
    let renew = |token: &Value| {
        dispatch(&db, "/auth/device/refresh", None, &HeaderMap::new(), &json!({"refresh_token":token}), SESSION_TOKEN)
    };
    let mut arrived = renew(&tv["refresh_token"]).unwrap().0;
    for _ in 0..MAX_REFRESH_TOMBSTONES_PER_FAMILY + 5 {
        arrived = renew(&tv["refresh_token"]).unwrap().0;
    }
    renew(&arrived["refresh_token"]).unwrap();
    assert_eq!(renew(&tv["refresh_token"]).unwrap_err().1, "Refresh token reuse detected");
}
