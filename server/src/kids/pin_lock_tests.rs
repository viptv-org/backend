use super::*;
use argon2::{
    password_hash::{rand_core::OsRng, PasswordHasher, SaltString},
    Argon2,
};
use axum::body::{to_bytes, Body};
use axum::http::{HeaderMap, Request};
use serde_json::json;
use tower::ServiceExt;

const TOKEN: &str = "member-token-1";
const PASSWORD: &str = "pin-lock-fixture-password";
const PARENT_PIN: &str = "7248";
const LEAVE_PIN: &str = "4821";
const WRONG_PIN: &str = "1111";

#[derive(Clone, Copy, Debug)]
enum Route {
    ParentUnlock,
    ParentPinChange,
    LeavePinChange,
    ProfileLeave,
    AccountDeletion,
}
const ROUTES: [Route; 5] = [
    Route::ParentUnlock,
    Route::ParentPinChange,
    Route::LeavePinChange,
    Route::ProfileLeave,
    Route::AccountDeletion,
];

struct Attempt {
    method: &'static str,
    path: String,
    body: Value,
}

async fn send(app: &App, attempt: &Attempt) -> (StatusCode, HeaderMap, Value) {
    let response = crate::router(app.clone())
        .oneshot(
            Request::builder()
                .method(attempt.method)
                .uri(&attempt.path)
                .header("authorization", format!("Bearer {TOKEN}"))
                .header("content-type", "application/json")
                .body(Body::from(attempt.body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    (status, headers, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn ok(app: &App, method: &'static str, path: &str, body: Value) -> Value {
    let attempt = Attempt {
        method,
        path: path.into(),
        body,
    };
    let (status, _, body) = send(app, &attempt).await;
    assert_eq!(status, StatusCode::OK, "{method} {path}: {body}");
    body
}

async fn unlock(app: &App) {
    ok(app, "POST", "/api/parent/unlock", json!({"pin":PARENT_PIN})).await;
}

async fn kids_profile(app: &App) -> String {
    let child = ok(app, "POST", "/api/profiles", json!({"name":"Kids"})).await;
    let id = child["id"].as_str().unwrap().to_owned();
    ok(app, "PUT", "/api/parent/pin", json!({"pin":PARENT_PIN})).await;
    ok(
        app,
        "PUT",
        &format!("/api/profiles/{id}/kids"),
        json!({"enabled":true,"max_age":12}),
    )
    .await;
    ok(
        app,
        "PUT",
        &format!("/api/profiles/{id}/pin"),
        json!({"pin":LEAVE_PIN}),
    )
    .await;
    id
}

fn leave(pin: &str) -> Attempt {
    Attempt {
        method: "POST",
        path: "/api/auth/profile".into(),
        body: json!({"profile_id":"1","pin":pin}),
    }
}

async fn prepare(app: &App, route: Route) -> (Attempt, Attempt) {
    let kids = kids_profile(app).await;
    unlock(app).await;
    let attempt = |method, path: &str, body| Attempt {
        method,
        path: path.into(),
        body,
    };
    match route {
        Route::ParentUnlock => (
            attempt("POST", "/api/parent/unlock", json!({"pin":WRONG_PIN})),
            attempt("POST", "/api/parent/unlock", json!({"pin":PARENT_PIN})),
        ),
        Route::ParentPinChange => (
            attempt(
                "PUT",
                "/api/parent/pin",
                json!({"pin":"5555","current_pin":WRONG_PIN}),
            ),
            attempt(
                "PUT",
                "/api/parent/pin",
                json!({"pin":"5555","current_pin":PARENT_PIN}),
            ),
        ),
        Route::LeavePinChange => {
            let path = format!("/api/profiles/{kids}/pin");
            (
                attempt("PUT", &path, json!({"pin":"9999","current_pin":WRONG_PIN})),
                attempt("PUT", &path, json!({"pin":"9999","current_pin":LEAVE_PIN})),
            )
        }
        Route::ProfileLeave => {
            ok(app, "POST", "/api/auth/profile", json!({"profile_id":kids})).await;
            unlock(app).await;
            (leave(WRONG_PIN), leave(LEAVE_PIN))
        }
        Route::AccountDeletion => {
            let hash = Argon2::default()
                .hash_password(PASSWORD.as_bytes(), &SaltString::generate(&mut OsRng))
                .unwrap()
                .to_string();
            app.db
                .lock()
                .unwrap()
                .execute(
                    "UPDATE auth_accounts SET password_hash=?1 WHERE id=1",
                    [hash],
                )
                .unwrap();
            let body = |pin| json!({"username":"member1","password":PASSWORD,"pin":pin});
            (
                attempt("DELETE", "/api/auth/account", body(WRONG_PIN)),
                attempt("DELETE", "/api/auth/account", body(PARENT_PIN)),
            )
        }
    }
}

fn assert_locked(route: Route, status: StatusCode, headers: &HeaderMap, body: &Value) {
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{route:?}: {body}");
    assert_eq!(body["error_code"], "rate_limited", "{route:?}: {body}");
    let retry: i64 = headers
        .get(header::RETRY_AFTER)
        .unwrap_or_else(|| panic!("{route:?} answers 429 without Retry-After"))
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((1..=300).contains(&retry), "{route:?}: {retry}");
}

#[tokio::test]
async fn every_pin_judging_route_locks_after_a_burst_of_wrong_pins() {
    for route in ROUTES {
        let app = crate::auth_integration_tests::fixture();
        let (wrong, right) = prepare(&app, route).await;
        for attempt in 1..=5 {
            let (status, _, body) = send(&app, &wrong).await;
            assert!(
                matches!(status, StatusCode::FORBIDDEN | StatusCode::BAD_REQUEST),
                "{route:?} attempt {attempt}: {status} {body}"
            );
        }
        let (status, headers, body) = send(&app, &right).await;
        assert_locked(route, status, &headers, &body);
        if let Route::LeavePinChange = route {
            let kids = right.path.split('/').nth(3).unwrap().to_owned();
            ok(&app, "POST", "/api/auth/profile", json!({"profile_id":kids})).await;
            unlock(&app).await;
            let (status, headers, body) = send(&app, &leave(LEAVE_PIN)).await;
            assert_locked(route, status, &headers, &body);
        }
    }
}

#[tokio::test]
async fn wrong_leave_pin_changes_and_wrong_leaves_share_one_counter() {
    let app = crate::auth_integration_tests::fixture();
    let (wrong, right) = prepare(&app, Route::LeavePinChange).await;
    for _ in 0..3 {
        assert_eq!(send(&app, &wrong).await.0, StatusCode::FORBIDDEN);
    }
    let kids = right.path.split('/').nth(3).unwrap().to_owned();
    ok(&app, "POST", "/api/auth/profile", json!({"profile_id":kids})).await;
    unlock(&app).await;
    for _ in 0..2 {
        let (status, _, body) = send(&app, &leave(WRONG_PIN)).await;
        assert_eq!(body["error_code"], "leave_pin_invalid", "{status} {body}");
    }
    let (status, headers, body) = send(&app, &leave(LEAVE_PIN)).await;
    assert_locked(Route::ProfileLeave, status, &headers, &body);
}
