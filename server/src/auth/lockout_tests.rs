use super::lockout::*;
use super::*;
use axum::body::Body;
use axum::http::HeaderMap;
use tower::ServiceExt;

const BURST: usize = 12;

struct Creds {
    cookie: String,
    csrf: String,
    account_id: i64,
    session_id: String,
}

async fn send(
    router: &Router,
    path: &str,
    creds: Option<&Creds>,
    body: Value,
) -> (StatusCode, HeaderMap, Value) {
    let mut req = Request::builder()
        .method("POST")
        .uri(path)
        .header(header::HOST, "tv.example")
        .header(header::ORIGIN, "https://tv.example")
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(creds) = creds {
        req = req
            .header(header::COOKIE, format!("viptv_session={}", creds.cookie))
            .header("x-csrf-token", &creds.csrf);
    }
    let resp = router
        .clone()
        .oneshot(req.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, headers, json)
}

async fn register(router: &Router, username: &str, password: &str) -> Creds {
    let (status, headers, body) = send(
        router,
        "/api/auth/register",
        None,
        json!({"username": username, "name": username, "password": password}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "register failed: {body}");
    let cookie = headers
        .get_all(header::SET_COOKIE)
        .iter()
        .find_map(|h| {
            let pair = h.to_str().ok()?.split(';').next()?;
            let (k, v) = pair.split_once('=')?;
            (k == "viptv_session").then(|| v.to_owned())
        })
        .unwrap();
    Creds {
        cookie,
        csrf: body["csrf_token"].as_str().unwrap().to_owned(),
        account_id: body["account_id"].as_i64().unwrap(),
        session_id: body["session_id"].as_str().unwrap().to_owned(),
    }
}

fn failures(app: &App, bucket: &str) -> i64 {
    let db = app.db.lock().unwrap();
    db.query_row(
        "SELECT count FROM auth_limits WHERE bucket=?1",
        [bucket],
        |r| r.get(0),
    )
    .optional()
    .unwrap()
    .unwrap_or(0)
}

async fn burst(router: &Router, path: &str, creds: Option<&Creds>, body: Value) -> Vec<(StatusCode, HeaderMap, Value)> {
    AUTH_CPU.add_permits(BURST);
    let responses = futures::future::join_all(
        (0..BURST).map(|_| send(router, path, creds, body.clone())),
    )
    .await;
    AUTH_CPU.forget_permits(BURST);
    responses
}

fn assert_at_most_five_judged(responses: &[(StatusCode, HeaderMap, Value)], wrong: StatusCode) {
    let wrong_answers = responses.iter().filter(|(s, _, _)| *s == wrong).count();
    let locked: Vec<_> = responses
        .iter()
        .filter(|(s, _, _)| *s == StatusCode::TOO_MANY_REQUESTS)
        .collect();
    assert_eq!(wrong_answers, (MAX_FAILURES - 1) as usize, "{responses:?}");
    assert_eq!(locked.len(), BURST - wrong_answers, "{responses:?}");
    for (_, headers, body) in locked {
        assert_eq!(body["error_code"], "rate_limited");
        let retry: i64 = headers[header::RETRY_AFTER].to_str().unwrap().parse().unwrap();
        assert!(retry > 0 && retry <= FAIL_WINDOW_SECS, "{retry}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sign_in_burst_of_wrong_passwords_gets_at_most_five_judged() {
    let app = crate::test_support::app();
    let router = crate::router(app.clone());
    let creds = register(&router, "burst_login", "burst-login-password").await;
    let responses = burst(
        &router,
        "/api/auth/login",
        None,
        json!({"username": "burst_login", "password": "wrong-password-guess"}),
    )
    .await;
    assert_at_most_five_judged(&responses, StatusCode::UNAUTHORIZED);
    assert_eq!(failures(&app, &account_bucket(creds.account_id)), MAX_FAILURES);

    let (status, headers, _) = send(
        &router,
        "/api/auth/login",
        None,
        json!({"username": "burst_login", "password": "burst-login-password"}),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(headers.get(header::SET_COOKIE).is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn step_up_burst_of_wrong_passwords_gets_at_most_five_judged() {
    let app = crate::test_support::app();
    let router = crate::router(app.clone());
    let creds = register(&router, "burst_stepup", "burst-stepup-password").await;
    let responses = burst(
        &router,
        "/api/auth/step-up",
        Some(&creds),
        json!({"password": "wrong-password-guess"}),
    )
    .await;
    assert_at_most_five_judged(&responses, StatusCode::BAD_REQUEST);
    assert_eq!(failures(&app, &account_bucket(creds.account_id)), MAX_FAILURES);

    let (status, _, body) = send(
        &router,
        "/api/auth/step-up",
        Some(&creds),
        json!({"password": "burst-stepup-password"}),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert!(body.get("step_up_until").is_none());
}

#[tokio::test]
async fn step_up_attempts_that_passed_the_precheck_are_rejudged_under_the_lock() {
    let app = crate::test_support::app();
    let router = crate::router(app.clone());
    let creds = register(&router, "stale_stepup", "stale-stepup-password").await;
    let principal = {
        let db = app.db.lock().unwrap();
        let (role, profile_id): (String, Option<i64>) = db
            .query_row(
                "SELECT a.role,s.profile_id FROM auth_sessions s JOIN auth_accounts a ON a.id=s.account_id WHERE s.id=?1",
                [&creds.session_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        Principal::Account {
            account_id: creds.account_id,
            role,
            profile_id,
            session_id: Some(creds.session_id.clone()),
        }
    };
    let mut db = app.db.lock().unwrap();
    let mut statuses = Vec::new();
    for _ in 0..BURST {
        let result = super::passkeys::commit_step_up_password(
            &mut db,
            &principal,
            creds.account_id,
            &creds.session_id,
            false,
        );
        statuses.push(result.unwrap_err().0 .0);
    }
    let correct = super::passkeys::commit_step_up_password(
        &mut db,
        &principal,
        creds.account_id,
        &creds.session_id,
        true,
    );
    let judged = statuses
        .iter()
        .filter(|s| **s == StatusCode::BAD_REQUEST)
        .count();
    assert_eq!(judged, (MAX_FAILURES - 1) as usize, "{statuses:?}");
    let (error, retry) = correct.unwrap_err();
    assert_eq!(error.0, StatusCode::TOO_MANY_REQUESTS);
    assert!(retry.is_some());
    let count: i64 = db
        .query_row(
            "SELECT count FROM auth_limits WHERE bucket=?1",
            [account_bucket(creds.account_id)],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, MAX_FAILURES);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn locked_sign_in_looks_the_same_for_unknown_usernames() {
    let app = crate::test_support::app();
    let router = crate::router(app.clone());
    register(&router, "real_person", "real-person-password").await;
    let real = burst(
        &router,
        "/api/auth/login",
        None,
        json!({"username": "real_person", "password": "wrong-password-guess"}),
    )
    .await;
    let ghost = burst(
        &router,
        "/api/auth/login",
        None,
        json!({"username": "ghost_person", "password": "wrong-password-guess"}),
    )
    .await;
    assert_at_most_five_judged(&real, StatusCode::UNAUTHORIZED);
    assert_at_most_five_judged(&ghost, StatusCode::UNAUTHORIZED);
    let shape = |responses: &[(StatusCode, HeaderMap, Value)]| {
        let mut bodies: Vec<_> = responses
            .iter()
            .map(|(s, _, b)| (s.as_u16(), b.to_string()))
            .collect();
        bodies.sort();
        bodies
    };
    assert_eq!(shape(&real), shape(&ghost));
}

#[tokio::test]
async fn sign_in_and_step_up_share_one_failure_bucket() {
    let app = crate::test_support::app();
    let router = crate::router(app.clone());
    let creds = register(&router, "shared_bucket", "shared-bucket-password").await;
    for _ in 0..MAX_FAILURES {
        send(
            &router,
            "/api/auth/login",
            None,
            json!({"username": "shared_bucket", "password": "wrong-password-guess"}),
        )
        .await;
    }
    let (status, headers, body) = send(
        &router,
        "/api/auth/step-up",
        Some(&creds),
        json!({"password": "shared-bucket-password"}),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert!(headers.contains_key(header::RETRY_AFTER));
}

#[tokio::test]
async fn a_correct_sign_in_clears_earlier_failures() {
    let app = crate::test_support::app();
    let router = crate::router(app.clone());
    let creds = register(&router, "clears_bucket", "clears-bucket-password").await;
    for _ in 0..MAX_FAILURES - 1 {
        send(
            &router,
            "/api/auth/login",
            None,
            json!({"username": "clears_bucket", "password": "wrong-password-guess"}),
        )
        .await;
    }
    let (status, _, body) = send(
        &router,
        "/api/auth/login",
        None,
        json!({"username": "clears_bucket", "password": "clears-bucket-password"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(failures(&app, &account_bucket(creds.account_id)), 0);
}
