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
    recovery_code: String,
}

async fn send(
    router: &Router,
    path: &str,
    creds: Option<&Creds>,
    body: Value,
) -> (StatusCode, HeaderMap, Value) {
    send_as(router, "POST", path, creds, body).await
}

async fn send_as(
    router: &Router,
    method: &str,
    path: &str,
    creds: Option<&Creds>,
    body: Value,
) -> (StatusCode, HeaderMap, Value) {
    let mut req = Request::builder()
        .method(method)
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
        recovery_code: body["recovery_code"].as_str().unwrap().to_owned(),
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
    burst_as(router, "POST", path, creds, body).await
}

async fn burst_as(router: &Router, method: &str, path: &str, creds: Option<&Creds>, body: Value) -> Vec<(StatusCode, HeaderMap, Value)> {
    AUTH_CPU.add_permits(BURST);
    let responses = futures::future::join_all(
        (0..BURST).map(|_| send_as(router, method, path, creds, body.clone())),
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
        assert_eq!(body["error"], retry_message(retry), "{body}");
    }
}

#[test]
fn retry_message_reads_the_wait_in_minutes() {
    assert_eq!(retry_message(1), "Too many attempts. Wait 1 minute and try again.");
    assert_eq!(retry_message(60), "Too many attempts. Wait 1 minute and try again.");
    assert_eq!(retry_message(61), "Too many attempts. Wait 2 minutes and try again.");
    assert_eq!(retry_message(800), "Too many attempts. Wait 14 minutes and try again.");
    assert_eq!(retry_message(840), "Too many attempts. Wait 14 minutes and try again.");
    assert_eq!(retry_message(841), "Too many attempts. Wait 15 minutes and try again.");
    assert_eq!(retry_message(900), "Too many attempts. Wait 15 minutes and try again.");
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
            &app,
            &principal,
            creds.account_id,
            &creds.session_id,
            false,
            &json!({}),
        );
        statuses.push(result.unwrap_err().0 .0);
    }
    let correct = super::passkeys::commit_step_up_password(
        &mut db,
        &app,
        &principal,
        creds.account_id,
        &creds.session_id,
        true,
        &json!({}),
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

fn totp_secret(base32: &str) -> Vec<u8> {
    let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let (mut out, mut buffer, mut bits) = (Vec::new(), 0u64, 0u32);
    for c in base32.bytes() {
        buffer = (buffer << 5) | alphabet.iter().position(|a| *a == c).unwrap() as u64;
        bits += 5;
        if bits >= 8 {
            out.push((buffer >> (bits - 8)) as u8);
            bits -= 8;
            buffer &= (1 << bits) - 1;
        }
    }
    out
}

fn wrong_totp_code(secret: &[u8]) -> String {
    let step = now() / 30;
    let valid: Vec<String> = (step - 2..=step + 2)
        .map(|s| super::totp::code_at(secret, s))
        .collect();
    (0..).map(|n| format!("{n:06}")).find(|c| !valid.contains(c)).unwrap()
}

fn seed_lock(app: &App, bucket: &str, retry_after_secs: i64) {
    let db = app.db.lock().unwrap();
    db.execute(
        "INSERT INTO auth_limits(bucket,count,expires) VALUES(?1,?2,?3)
         ON CONFLICT(bucket) DO UPDATE SET count=excluded.count,expires=excluded.expires",
        params![bucket, MAX_FAILURES, now() + retry_after_secs],
    )
    .unwrap();
}

fn assert_locked_wait(response: &(StatusCode, HeaderMap, Value), max_retry: i64) -> i64 {
    let (status, headers, body) = response;
    assert_eq!(*status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert_eq!(body["error_code"], "rate_limited", "{body}");
    let retry: i64 = headers[header::RETRY_AFTER].to_str().unwrap().parse().unwrap();
    assert!(retry > max_retry - 20 && retry <= max_retry, "{retry} vs {max_retry}");
    assert_eq!(body["error"], retry_message(retry), "{body}");
    retry
}

#[tokio::test]
async fn locked_bucket_wait_is_the_same_on_every_entry_point() {
    let app = crate::test_support::app();
    let router = crate::router(app.clone());
    let creds = register(&router, "locked_wait", "locked-wait-password").await;
    let bucket = account_bucket(creds.account_id);
    let stored = |app: &App| -> (String, i64) {
        app.db
            .lock()
            .unwrap()
            .query_row(
                "SELECT password_hash,(SELECT count(*) FROM auth_accounts) FROM auth_accounts WHERE id=?1",
                [creds.account_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap()
    };
    let before = stored(&app);
    seed_lock(&app, &bucket, 840);

    let login = send(
        &router,
        "/api/auth/login",
        None,
        json!({"username": "locked_wait", "password": "locked-wait-password"}),
    )
    .await;
    let retry = assert_locked_wait(&login, 840);
    assert_eq!(login.2["error"], "Too many attempts. Wait 14 minutes and try again.");
    assert!(retry > 800 && retry <= 840, "{retry}");

    let device = send(
        &router,
        "/api/auth/device/login",
        None,
        json!({"username": "locked_wait", "password": "locked-wait-password", "device_name": "TV"}),
    )
    .await;
    assert_locked_wait(&device, 840);

    let step_up = send(
        &router,
        "/api/auth/step-up",
        Some(&creds),
        json!({"password": "locked-wait-password"}),
    )
    .await;
    assert_locked_wait(&step_up, 840);

    let token = "locked-totp-challenge";
    {
        let db = app.db.lock().unwrap();
        let password_hash: String = db
            .query_row(
                "SELECT password_hash FROM auth_accounts WHERE id=?1",
                [creds.account_id],
                |row| row.get(0),
            )
            .unwrap();
        db.execute(
            "INSERT INTO auth_totp(account_id,secret,enabled_at,last_step) VALUES(?1,'sealed',?2,0)",
            params![creds.account_id, now()],
        )
        .unwrap();
        db.execute(
            "INSERT INTO auth_totp_challenges(token_hash,account_id,password_digest,kind,device_name,failures,expires,created_at)
             VALUES(?1,?2,?3,'browser','',0,?4,?5)",
            params![hash(token), creds.account_id, hash(&password_hash), now() + 300, now()],
        )
        .unwrap();
    }
    let totp = send(
        &router,
        "/api/auth/login/totp",
        None,
        json!({"challenge_token": token, "code": "000000"}),
    )
    .await;
    assert_locked_wait(&totp, 840);

    let password = send(
        &router,
        "/api/auth/password",
        Some(&creds),
        json!({"current_password": "locked-wait-password", "new_password": "locked-wait-next-password"}),
    )
    .await;
    assert_locked_wait(&password, 840);

    let recover = send(
        &router,
        "/api/auth/recover",
        None,
        json!({"username": "locked_wait", "recovery_code": creds.recovery_code, "password": "locked-wait-next-password"}),
    )
    .await;
    assert_locked_wait(&recover, 840);
    assert!(recover.1.get(header::SET_COOKIE).is_none());

    let delete = send_as(
        &router,
        "DELETE",
        "/api/auth/account",
        Some(&creds),
        json!({"username": "locked_wait", "password": "locked-wait-password"}),
    )
    .await;
    assert_locked_wait(&delete, 840);

    assert_eq!(stored(&app), before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn password_change_burst_of_wrong_current_passwords_gets_at_most_five_judged() {
    let app = crate::test_support::app();
    let router = crate::router(app.clone());
    let creds = register(&router, "burst_change", "burst-change-password").await;
    let responses = burst(
        &router,
        "/api/auth/password",
        Some(&creds),
        json!({"current_password": "wrong-password-guess", "new_password": "burst-change-next-password"}),
    )
    .await;
    assert_at_most_five_judged(&responses, StatusCode::BAD_REQUEST);
    assert_eq!(failures(&app, &account_bucket(creds.account_id)), MAX_FAILURES);

    let (status, _, body) = send(
        &router,
        "/api/auth/password",
        Some(&creds),
        json!({"current_password": "burst-change-password", "new_password": "burst-change-next-password"}),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    let (status, _, body) = send(
        &router,
        "/api/auth/login",
        None,
        json!({"username": "burst_change", "password": "burst-change-next-password"}),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recovery_burst_of_wrong_codes_gets_at_most_five_judged() {
    let app = crate::test_support::app();
    let router = crate::router(app.clone());
    let creds = register(&router, "burst_recover", "burst-recover-password").await;
    let responses = burst(
        &router,
        "/api/auth/recover",
        None,
        json!({"username": "burst_recover", "recovery_code": "wrong-recovery-code", "password": "burst-recover-next-password"}),
    )
    .await;
    assert_at_most_five_judged(&responses, StatusCode::UNAUTHORIZED);
    assert_eq!(failures(&app, &account_bucket(creds.account_id)), MAX_FAILURES);

    let (status, headers, body) = send(
        &router,
        "/api/auth/recover",
        None,
        json!({"username": "burst_recover", "recovery_code": creds.recovery_code, "password": "burst-recover-next-password"}),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert!(headers.get(header::SET_COOKIE).is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn account_delete_burst_of_wrong_passwords_gets_at_most_five_judged() {
    let app = crate::test_support::app();
    let router = crate::router(app.clone());
    let creds = register(&router, "burst_delete", "burst-delete-password").await;
    let responses = burst_as(
        &router,
        "DELETE",
        "/api/auth/account",
        Some(&creds),
        json!({"username": "burst_delete", "password": "wrong-password-guess"}),
    )
    .await;
    assert_at_most_five_judged(&responses, StatusCode::BAD_REQUEST);
    assert_eq!(failures(&app, &account_bucket(creds.account_id)), MAX_FAILURES);

    let (status, _, body) = send_as(
        &router,
        "DELETE",
        "/api/auth/account",
        Some(&creds),
        json!({"username": "burst_delete", "password": "burst-delete-password"}),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    let accounts: i64 = app
        .db
        .lock()
        .unwrap()
        .query_row("SELECT count(*) FROM auth_accounts", [], |r| r.get(0))
        .unwrap();
    assert_eq!(accounts, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn locked_recovery_looks_the_same_for_unknown_usernames() {
    let app = crate::test_support::app();
    let router = crate::router(app.clone());
    register(&router, "recover_real", "recover-real-password").await;
    let attempt = |name: &str| {
        json!({"username": name, "recovery_code": "wrong-recovery-code", "password": "recover-next-password"})
    };
    let real = burst(&router, "/api/auth/recover", None, attempt("recover_real")).await;
    let ghost = burst(&router, "/api/auth/recover", None, attempt("recover_ghost")).await;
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
async fn a_correct_secret_clears_earlier_failures_on_every_entry_point() {
    let app = crate::test_support::app();
    let router = crate::router(app.clone());
    let creds = register(&router, "clears_all", "clears-all-password").await;
    let bucket = account_bucket(creds.account_id);
    let wrong = || async {
        for _ in 0..MAX_FAILURES - 1 {
            send(
                &router,
                "/api/auth/login",
                None,
                json!({"username": "clears_all", "password": "wrong-password-guess"}),
            )
            .await;
        }
        assert_eq!(failures(&app, &bucket), MAX_FAILURES - 1);
    };

    wrong().await;
    let (status, _, body) = send(
        &router,
        "/api/auth/password",
        Some(&creds),
        json!({"current_password": "clears-all-password", "new_password": "clears-all-second-password"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(failures(&app, &bucket), 0);

    wrong().await;
    let (status, _, body) = send(
        &router,
        "/api/auth/recover",
        None,
        json!({"username": "clears_all", "recovery_code": creds.recovery_code, "password": "clears-all-third-password"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(failures(&app, &bucket), 0);
}

#[tokio::test]
async fn short_lockout_uses_the_singular_minute_message() {
    let app = crate::test_support::app();
    let router = crate::router(app.clone());
    let creds = register(&router, "short_wait", "short-wait-password").await;
    seed_lock(&app, &account_bucket(creds.account_id), 45);
    let response = send(
        &router,
        "/api/auth/login",
        None,
        json!({"username": "short_wait", "password": "short-wait-password"}),
    )
    .await;
    assert_eq!(response.0, StatusCode::TOO_MANY_REQUESTS, "{}", response.2);
    let retry: i64 = response.1[header::RETRY_AFTER].to_str().unwrap().parse().unwrap();
    assert!(retry > 0 && retry <= 45, "{retry}");
    assert_eq!(response.2["error"], "Too many attempts. Wait 1 minute and try again.");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wrong_totp_codes_share_the_bucket_and_a_locked_account_gets_429_at_the_code_step() {
    let mut app = crate::test_support::app();
    crate::test_support::configure_vault(&mut app);
    let router = crate::router(app.clone());
    let creds = register(&router, "totp_burst", "totp-burst-password").await;
    let (status, _, body) = send(&router, "/api/auth/step-up", Some(&creds), json!({"password": "totp-burst-password"})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, _, setup) = send(&router, "/api/auth/totp/setup", Some(&creds), json!({})).await;
    assert_eq!(status, StatusCode::OK, "{setup}");
    let secret = totp_secret(setup["secret_base32"].as_str().unwrap());
    let code = super::totp::code_at(&secret, now() / 30);
    let (status, _, body) = send(&router, "/api/auth/totp/verify", Some(&creds), json!({"code": code})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    app.db.lock().unwrap().execute("DELETE FROM auth_session_step_up", []).unwrap();

    let (status, _, challenge) = send(
        &router,
        "/api/auth/login",
        None,
        json!({"username": "totp_burst", "password": "totp-burst-password"}),
    )
    .await;
    assert_eq!((status, challenge["error_code"].clone()), (StatusCode::UNAUTHORIZED, json!("totp_required")));
    let token = challenge["challenge_token"].as_str().unwrap().to_owned();

    let responses = burst(
        &router,
        "/api/auth/step-up",
        Some(&creds),
        json!({"password": "totp-burst-password", "code": wrong_totp_code(&secret)}),
    )
    .await;
    assert_at_most_five_judged(&responses, StatusCode::BAD_REQUEST);
    for (status, _, body) in &responses {
        if *status == StatusCode::BAD_REQUEST {
            assert_eq!(body["error_code"], "totp_incorrect");
        }
    }
    assert_eq!(failures(&app, &account_bucket(creds.account_id)), MAX_FAILURES);

    let (status, headers, body) = send(
        &router,
        "/api/auth/login/totp",
        None,
        json!({"challenge_token": token, "code": super::totp::code_at(&secret, now() / 30)}),
    )
    .await;
    assert_eq!((status, body["error_code"].clone()), (StatusCode::TOO_MANY_REQUESTS, json!("rate_limited")));
    assert!(headers.contains_key(header::RETRY_AFTER));
    assert!(headers.get(header::SET_COOKIE).is_none());
    assert_eq!(failures(&app, &account_bucket(creds.account_id)), MAX_FAILURES);
}
