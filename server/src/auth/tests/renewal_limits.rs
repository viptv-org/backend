use super::boot_renewal_limits::{full, holding, post, BOOT, HOST, REFRESH_PATH, ROW};
use super::renewal_refusal::{device, sessions};
use super::*;
use axum::http::{header, HeaderMap, StatusCode};

const ROUTES: [(&str, &str); 3] =
    [(BOOT, "/v4/boot"), (REFRESH_PATH, "/auth/device/refresh"), (ROW, "/v4/home-screen")];
const RENEWALS: [&str; 2] = [BOOT, REFRESH_PATH];

async fn send(app: &App, route: &str, token: &Value) -> (StatusCode, HeaderMap, Value) {
    let mut body = holding(token);
    if route == ROW {
        body["profile"] = json!("1");
    }
    post(app, route, &[HOST], body).await
}

async fn renewed(app: &App, route: &str, token: &Value) -> Value {
    let (status, _, mut body) = send(app, route, token).await;
    assert_eq!(status, StatusCode::OK, "{route}: {body}");
    if route == BOOT {
        body["tokens"]["refresh_token"].take()
    } else {
        body["refresh_token"].take()
    }
}

async fn starts_renews_and_asks(app: &App, tv: &Value) {
    let token = renewed(app, BOOT, &tv["refresh_token"]).await;
    let token = renewed(app, REFRESH_PATH, &token).await;
    let (status, _, body) = send(app, ROW, &token).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

async fn too_many(app: &App, route: &str, token: &Value) {
    let (status, headers, body) = send(app, route, token).await;
    assert_eq!((status, &body["error_code"]), (StatusCode::TOO_MANY_REQUESTS, &json!("rate_limited")), "{route}");
    assert!(headers.contains_key(header::RETRY_AFTER), "{route}");
}

fn signed_in(app: &App, tv: &Value) -> bool {
    sessions(app).iter().any(|id| tv["session_id"] == json!(id))
}

fn change(app: &App, sql: &str) {
    app.db.lock().unwrap().execute_batch(sql).unwrap();
}

fn counts(app: &App) -> Vec<(String, i64)> {
    let db = app.db.lock().unwrap();
    let mut query = db.prepare("SELECT bucket,count FROM auth_limits ORDER BY bucket").unwrap();
    let rows = query.query_map([], |row| Ok((row.get(0)?, row.get(1)?))).unwrap();
    rows.collect::<Result<_, _>>().unwrap()
}

#[tokio::test]
async fn a_valid_sign_in_goes_on_when_unknown_tokens_used_up_the_server_wide_limit() {
    let app = crate::auth_integration_tests::fixture();
    let tv = device(&app, "TV");
    for (route, bucket) in ROUTES {
        full(&app, bucket);
        change(&app, "UPDATE auth_limits SET count=1198 WHERE count=1200");
        for token in ["unknown-1", "unknown-2"] {
            assert_eq!(send(&app, route, &json!(token)).await.0, StatusCode::UNAUTHORIZED, "{route}");
        }
        too_many(&app, route, &json!("unknown-3")).await;
    }
    starts_renews_and_asks(&app, &tv).await;
    for (route, _) in ROUTES {
        too_many(&app, route, &json!("unknown-4")).await;
    }
}

#[tokio::test]
async fn a_full_table_of_counts_refuses_no_valid_sign_in() {
    for others in ["auth:subject:other-", "auth:fail:account:"] {
        let app = crate::auth_integration_tests::fixture();
        let tv = device(&app, "TV");
        change(
            &app,
            &format!(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<{MAX_AUTH_BUCKETS})
                 INSERT INTO auth_limits(bucket,count,expires) SELECT '{others}'||i,1,{} FROM n",
                now() + 300
            ),
        );
        for (_, bucket) in ROUTES {
            full(&app, bucket);
        }
        starts_renews_and_asks(&app, &tv).await;
        for (route, _) in ROUTES {
            too_many(&app, route, &json!("unknown")).await;
        }
    }
}

#[tokio::test]
async fn unknown_tokens_share_one_count() {
    for (route, bucket) in ROUTES {
        let app = crate::auth_integration_tests::fixture();
        for token in 0..40 {
            assert_eq!(send(&app, route, &json!(format!("unknown-{token}"))).await.0, StatusCode::UNAUTHORIZED);
        }
        assert_eq!(counts(&app), [(format!("auth:global:{bucket}"), 40)], "{route}");
    }
}

#[tokio::test]
async fn a_sign_in_has_one_count_for_all_the_tokens_it_gets() {
    for route in RENEWALS {
        let app = crate::auth_integration_tests::fixture();
        let (tv, other) = (device(&app, "TV"), device(&app, "Other"));
        let mut token = tv["refresh_token"].clone();
        for _ in 0..30 {
            token = renewed(&app, route, &token).await;
        }
        too_many(&app, route, &token).await;
        assert!(signed_in(&app, &tv), "{route}");
        renewed(&app, route, &other["refresh_token"]).await;

        change(&app, "UPDATE auth_limits SET expires=1");
        renewed(&app, route, &token).await;
    }
}

#[tokio::test]
async fn a_token_that_may_renew_again_has_the_limit_of_its_sign_in() {
    for route in RENEWALS {
        let app = crate::auth_integration_tests::fixture();
        let tv = device(&app, "TV");
        for (_, bucket) in ROUTES {
            full(&app, bucket);
        }
        for _ in 0..30 {
            renewed(&app, route, &tv["refresh_token"]).await;
        }
        too_many(&app, route, &tv["refresh_token"]).await;
        assert!(signed_in(&app, &tv), "{route}");
    }
}

#[tokio::test]
async fn a_used_token_ends_its_sign_in_below_the_server_wide_limit() {
    for route in RENEWALS {
        let app = crate::auth_integration_tests::fixture();
        let tv = device(&app, "TV");
        let token = renewed(&app, route, &tv["refresh_token"]).await;
        assert_eq!(send(&app, ROW, &token).await.0, StatusCode::OK, "{route}");

        for (_, bucket) in ROUTES {
            full(&app, bucket);
        }
        too_many(&app, route, &tv["refresh_token"]).await;
        assert!(signed_in(&app, &tv), "{route}");
        assert_eq!(send(&app, ROW, &token).await.0, StatusCode::OK, "{route}");

        change(&app, "DELETE FROM auth_limits");
        assert_eq!(send(&app, route, &tv["refresh_token"]).await.0, StatusCode::UNAUTHORIZED, "{route}");
        assert!(!signed_in(&app, &tv), "{route}");
    }
}

#[tokio::test]
async fn a_used_token_ends_a_sign_in_that_reached_its_own_limit() {
    for route in RENEWALS {
        let app = crate::auth_integration_tests::fixture();
        let tv = device(&app, "TV");
        let mut token = tv["refresh_token"].clone();
        for _ in 0..30 {
            token = renewed(&app, route, &token).await;
        }
        too_many(&app, route, &token).await;
        assert_eq!(send(&app, route, &tv["refresh_token"]).await.0, StatusCode::UNAUTHORIZED, "{route}");
        assert!(!signed_in(&app, &tv), "{route}");
    }
}

#[tokio::test]
async fn a_token_of_a_sign_in_that_ended_counts_as_an_unknown_one() {
    for ended in [
        "UPDATE auth_sessions SET refresh_expires=1",
        "UPDATE auth_accounts SET disabled=1",
        "DELETE FROM auth_sessions",
    ] {
        let app = crate::auth_integration_tests::fixture();
        let tv = device(&app, "TV");
        change(&app, ended);
        for (route, bucket) in ROUTES {
            full(&app, bucket);
            too_many(&app, route, &tv["refresh_token"]).await;
        }
    }
}
