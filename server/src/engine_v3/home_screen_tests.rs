use crate::{auth_integration_tests::fixture, test_support::request, *};
use axum::{
    body::{to_bytes, Body},
    http::{HeaderMap, Request},
};
use tower::ServiceExt;
use tracing::instrument::WithSubscriber;

const OWNER: &str = "member-token-1";
const ROW: &str = "/api/v4/home-screen";
const RENEW: &str = "/api/auth/device/refresh";

async fn post(app: &App, path: &str, body: Value) -> (StatusCode, HeaderMap, Value) {
    let request = Request::builder()
        .method("POST")
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = router(app.clone()).oneshot(request).await.unwrap();
    let (status, headers) = (response.status(), response.headers().clone());
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (status, headers, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn question(token: &str, profile: &str, known: &Value) -> Value {
    json!({"refresh_token":token,"profile":profile,"known_revisions":known})
}

async fn ask(app: &App, token: &str, profile: &str, known: &Value) -> Value {
    let (status, _, body) = post(app, ROW, question(token, profile, known)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

async fn refused(app: &App, token: &str) {
    let (status, _, body) = post(app, ROW, question(token, "1", &json!({}))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["error_code"], "unauthorized", "{body}");
    assert!(!body.to_string().contains("Fixture Film"), "{body}");
}

async fn renew(app: &App, token: &str) -> (StatusCode, Value) {
    let (status, _, body) = post(app, RENEW, json!({"refresh_token":token})).await;
    (status, body)
}

fn tv(app: &App, profile: i64) -> String {
    let db = app.db.lock().unwrap();
    let (session, _) = auth::session_from(&db, 1, Some(profile), "device", "TV", Some("native"), None).unwrap();
    session["refresh_token"].as_str().unwrap().to_owned()
}

fn change(app: &App, sql: &str) {
    app.db.lock().unwrap().execute_batch(sql).unwrap();
}

async fn ok(app: &App, method: &str, path: &str, body: Value) -> Value {
    let (status, value) = request(app, OWNER, method, path, body).await;
    assert_eq!(status, StatusCode::OK, "{method} {path}: {value}");
    value
}

async fn watch(app: &App, position: u64) {
    ok(app, "PUT", "/api/profiles/1/progress", json!({"ended":false,"record":{
        "identity":{"id":"tt7654321","kind":"movie","ids":[{"namespace":"imdb","value":"tt7654321"}],"edition":null,"episode":null},
        "parent_identity":null,"provider_id":"stremio","title":"Fixture Film","poster":null,"landscape":null,
        "position_millis":position,"duration_millis":100_000,"updated_at_millis":1,"completed_at_millis":null}})).await;
}

async fn watching() -> (App, String) {
    let app = fixture();
    watch(&app, 30_000).await;
    let token = tv(&app, 1);
    (app, token)
}

fn sign_ins(app: &App) -> Vec<Vec<rusqlite::types::Value>> {
    let db = app.db.lock().unwrap();
    ["auth_sessions", "auth_refresh_used", "auth_session_activity", "auth_events"]
        .into_iter()
        .flat_map(|table| {
            let mut query = db.prepare(&format!("SELECT * FROM {table} ORDER BY rowid")).unwrap();
            let columns = query.column_count();
            let rows = query.query_map([], |row| (0..columns).map(|at| row.get(at)).collect()).unwrap();
            rows.collect::<Result<Vec<_>, _>>().unwrap()
        })
        .collect()
}

#[tokio::test]
async fn titles_are_the_continue_watching_page_with_the_revisions_it_was_read_at() {
    let (app, token) = watching().await;
    let answer = ask(&app, &token, "1", &json!({})).await;
    let page = ok(&app, "GET", "/api/profiles/1/continue?limit=24", Value::Null).await;
    assert_eq!(page["entries"][0]["card"]["title"], "Fixture Film", "{page}");
    let current = ok(&app, "GET", "/api/profiles/1/revisions", Value::Null).await;
    let revisions = json!({"library":current["library"],"configuration":current["configuration"],
        "addons":current["addons"],"policy":current["policy"]});
    assert_eq!(answer, json!({"row":"titles","revisions":revisions,"continuation":page}));
}

#[tokio::test]
async fn known_revisions_are_unchanged_until_one_of_them_moves() {
    let (app, token) = watching().await;
    let mut known = ask(&app, &token, "1", &json!({})).await["revisions"].take();
    for moved in ["library", "configuration", "addons", "policy"] {
        assert_eq!(ask(&app, &token, "1", &known).await, json!({"row":"unchanged"}));
        match moved {
            "library" => watch(&app, 60_000).await,
            "configuration" => {
                ok(&app, "PUT", "/api/profiles/1/integrations", json!({"revision":0,"browsing_plugin":"stremio","assignments":[]})).await;
            }
            "addons" => change(&app, "INSERT INTO addons(name,manifest_url,manifest,account_id) VALUES('Row','https://row.invalid/manifest.json','{}',1)"),
            _ => {
                ok(&app, "PUT", "/api/profiles/1/kids", json!({"enabled":false,"max_age":9})).await;
            }
        }
        let mut answer = ask(&app, &token, "1", &known).await;
        assert_eq!(answer["row"], "titles", "{moved}: {answer}");
        let now = answer["revisions"].take();
        let differs: Vec<_> = now.as_object().unwrap().keys().filter(|key| now[*key] != known[*key]).collect();
        assert_eq!(differs, [moved]);
        known = now;
    }
}

#[tokio::test]
async fn a_kids_profile_is_cleared_even_while_a_parent_has_it_unlocked() {
    let (app, token) = watching().await;
    let known = ask(&app, &token, "1", &json!({})).await["revisions"].take();
    ok(&app, "PUT", "/api/parent/pin", json!({"pin":"7248"})).await;
    ok(&app, "PUT", "/api/profiles/1/kids", json!({"enabled":true,"max_age":9})).await;
    assert_eq!(ask(&app, &token, "1", &known).await, json!({"row":"clear"}));
    change(&app, "INSERT INTO parent_grants(session_id,expires) SELECT id,4102444800 FROM auth_sessions");
    assert_eq!(ask(&app, &token, "1", &known).await, json!({"row":"clear"}));
}

#[tokio::test]
async fn a_profile_the_device_is_not_on_gets_the_answer_of_a_deleted_one() {
    let (app, token) = watching().await;
    change(&app, "INSERT INTO profiles(id,name,avatar_seed,presentation_complete) VALUES(2,'Other account','fixture-two',1),(3,'Guest','fixture-three',1);
        INSERT INTO profile_owners(profile_id,account_id,created_at) VALUES(2,2,0),(3,1,0);");
    for profile in ["2", "3", "99", "", "Owned"] {
        assert_eq!(ask(&app, &token, profile, &json!({})).await, json!({"row":"clear"}), "{profile}");
    }
    let guest = tv(&app, 3);
    assert_eq!(ask(&app, &guest, "3", &json!({})).await["row"], "titles");
    assert_eq!(ask(&app, &guest, "1", &json!({})).await, json!({"row":"clear"}));
    ok(&app, "DELETE", "/api/profiles/3", Value::Null).await;
    assert_eq!(ask(&app, &guest, "3", &json!({})).await, json!({"row":"clear"}));
}

#[tokio::test]
async fn a_used_token_is_refused_and_its_sign_in_stays() {
    let (app, token) = watching().await;
    let (status, renewed) = renew(&app, &token).await;
    assert_eq!(status, StatusCode::OK, "{renewed}");
    let before = sign_ins(&app);
    refused(&app, &token).await;
    assert_eq!(sign_ins(&app), before);
    let current = renewed["refresh_token"].as_str().unwrap();
    assert_eq!(ask(&app, current, "1", &json!({})).await["row"], "titles");
    assert_eq!(renew(&app, current).await.0, StatusCode::OK);
}

#[tokio::test]
async fn unknown_expired_browser_and_disabled_tokens_are_refused() {
    let (app, token) = watching().await;
    refused(&app, "unknown").await;
    refused(&app, "").await;
    refused(&app, OWNER).await;
    for (off, on) in [
        ("UPDATE auth_sessions SET kind='browser' WHERE kind='device'", "UPDATE auth_sessions SET kind='device' WHERE device_name='TV'"),
        ("UPDATE auth_accounts SET disabled=1", "UPDATE auth_accounts SET disabled=0"),
        ("UPDATE auth_sessions SET refresh_expires=1 WHERE kind='device'", "UPDATE auth_sessions SET refresh_expires=4102444800"),
    ] {
        change(&app, off);
        refused(&app, &token).await;
        change(&app, on);
        assert_eq!(ask(&app, &token, "1", &json!({})).await["row"], "titles", "{on}");
    }
}

#[tokio::test]
async fn no_answer_changes_the_sign_in_and_the_token_still_renews() {
    let (app, token) = watching().await;
    let before = sign_ins(&app);
    let known = ask(&app, &token, "1", &json!({})).await["revisions"].take();
    assert_eq!(ask(&app, &token, "1", &known).await["row"], "unchanged");
    assert_eq!(ask(&app, &token, "2", &known).await["row"], "clear");
    refused(&app, "unknown").await;
    assert_eq!(sign_ins(&app), before);
    assert_eq!(renew(&app, &token).await.0, StatusCode::OK);
}

#[tokio::test]
async fn it_has_the_limits_of_a_renewal_and_a_count_of_its_own() {
    let (app, token) = watching().await;
    let limit = |path: &str, count: i64| {
        change(&app, &format!("INSERT INTO auth_limits(bucket,count,expires) VALUES('auth:global:{path}',{count},4102444800)
            ON CONFLICT(bucket) DO UPDATE SET count=excluded.count,expires=excluded.expires"));
    };
    let body = question(&token, "1", &json!({}));
    for asked in 1..=30 {
        assert_eq!(post(&app, ROW, body.clone()).await.0, StatusCode::OK, "{asked}");
    }
    let (status, headers, _) = post(&app, ROW, body).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(headers.contains_key(header::RETRY_AFTER));

    let other = tv(&app, 1);
    limit("/v4/home-screen", 1_199);
    refused(&app, "unknown").await;
    assert_eq!(post(&app, ROW, question("unknown", "1", &json!({}))).await.0, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(ask(&app, &other, "1", &json!({})).await["row"], "titles");
    assert_eq!(renew(&app, &token).await.0, StatusCode::OK);

    limit("/v4/home-screen", 0);
    limit("/auth/device/refresh", 1_200);
    refused(&app, "unknown").await;
    assert_eq!(renew(&app, "unknown").await.0, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn the_token_is_in_no_log_line_and_no_answer() {
    let (app, token) = watching().await;
    let (subscriber, logs) = crate::test_support::capture_logs(tracing::Level::TRACE);
    let answers = async {
        let mut answers = Vec::new();
        for body in [
            question(&token, "1", &json!({})),
            question(&token, "2", &json!({})),
            question(&format!("{token}-unknown"), "1", &json!({})),
            json!({"refresh_token":token}),
            json!({"refresh_token":[token],"profile":"1"}),
        ] {
            let (status, headers, answer) = post(&app, ROW, body).await;
            answers.push((status.as_u16(), format!("{headers:?}{answer}")));
        }
        answers
    }
    .with_subscriber(subscriber)
    .await;
    let statuses: Vec<_> = answers.iter().map(|(status, _)| *status).collect();
    assert_eq!(statuses, [200, 200, 401, 422, 422]);
    let logs = logs.text();
    assert_eq!(logs.matches("API request failed").count(), 3, "{logs}");
    assert!(!logs.contains(&token), "{logs}");
    assert!(answers.iter().all(|(_, answer)| !answer.contains(&token)), "{answers:?}");
}
