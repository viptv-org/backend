use super::release_ratings::revision_of;
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

const SHOW: &str = "show";

type Rating = Arc<Mutex<&'static str>>;

async fn stack() -> (App, Rating, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    let mut a = crate::auth_integration_tests::fixture();
    a.addons.allow_test_loopback = true;
    let rating: Rating = Arc::new(Mutex::new("PG"));
    let calls = Arc::new(AtomicUsize::new(0));
    let (served, counted) = (rating.clone(), calls.clone());
    let meta = get(
        move |AxumPath((_, kind, id)): AxumPath<(String, String, String)>| {
            let rating = *served.lock().unwrap();
            let counted = counted.clone();
            async move {
                counted.fetch_add(1, Ordering::SeqCst);
                let id = id.trim_end_matches(".json").to_owned();
                Json(json!({"meta":{"id":id,"type":kind,"name":"Show","certification":rating,
                    "videos":[
                        {"id":format!("{id}:1:1"),"season":1,"episode":1,"released":"2020-01-01T00:00:00Z"},
                        {"id":format!("{id}:1:2"),"season":1,"episode":2,"released":"2020-01-08T00:00:00Z"}
                    ]}}))
            }
        },
    );
    let metas = get(
        |AxumPath((_, kind, _)): AxumPath<(String, String, String)>| async move {
            Json(json!({"metas":[{"id":SHOW,"type":kind,"name":"Show"}]}))
        },
    );
    let routes = Router::new()
        .route("/a/:addon/meta/:kind/:id", meta)
        .route("/a/:addon/catalog/:kind/:catalog", metas.clone())
        .route("/a/:addon/catalog/:kind/:catalog/:extra", metas)
        .fallback(|method: axum::http::Method, uri: axum::http::Uri| async move {
            if crate::test_support::is_port_probe(&method, uri.path()) {
                StatusCode::OK
            } else {
                StatusCode::NOT_FOUND
            }
        });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = crate::test_support::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    a.db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO addons(id,name,manifest_url,manifest,account_id)VALUES(1,'Shows',?1,?2,1)",
            params![
                format!("http://{address}/a/1/manifest.json"),
                json!({"id":"shows","name":"Shows","resources":["meta","catalog"],"types":["series"],"catalogs":[{"id":"shows","type":"series"}]}).to_string()
            ],
        )
        .unwrap();
    crate::test_support::encrypt_fixture_sources(&a);
    (a, rating, calls, task)
}

async fn scoped_progress(a: &App, profile: &str, item: &Value, episode: &Value) {
    let record = json!({
        "identity": episode["identity"],
        "parent_identity": item["identity"],
        "metadata_origin": item["metadata_origin"],
        "provider_id": item["provider_id"],
        "title": item["title"],
        "poster": null,
        "landscape": null,
        "presentation": episode,
        "position_millis": 30_000,
        "duration_millis": 100_000,
        "updated_at_millis": 0,
        "completed_at_millis": null,
    });
    let (status, body) = request(
        a,
        "member-token-1",
        "PUT",
        &format!("/api/profiles/{profile}/progress"),
        json!({"record": record}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "progress: {body}");
}

async fn continue_entries(a: &App, profile: &str) -> Vec<Value> {
    let (status, page) = request(
        a,
        "member-token-1",
        "GET",
        &format!("/api/profiles/{profile}/continue"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    page["entries"].as_array().cloned().unwrap_or_default()
}

#[tokio::test]
async fn a_higher_rating_read_in_the_background_hides_the_series_and_moves_the_policy_revision_once() {
    let (a, rating, calls, task) = stack().await;
    let card = card_of(&catalog(&a, "series").await, SHOW);
    let (status, opened) = detail(&a, "series", &card).await;
    assert_eq!(status, StatusCode::OK, "details: {opened}");
    let item = opened["item"].clone();
    let episode = opened["episodes"][0].clone();
    let child = create_kids(&a, json!({"max_age":12})).await;
    let profile: i64 = child.parse().unwrap();
    switch(&a, &child).await;
    scoped_progress(&a, &child, &item, &episode).await;
    crate::engine_v3::continuation::releases::wait(&a, profile).await;
    assert_eq!(continue_entries(&a, &child).await.len(), 1, "the series is in Continue Watching at PG");
    let start = revision_of(&a, &child);
    let fetched = calls.load(Ordering::SeqCst);
    *rating.lock().unwrap() = "R";
    a.db
        .lock()
        .unwrap()
        .execute("DELETE FROM continuation_releases WHERE profile_id=?1", [profile])
        .unwrap();
    let (status, rows) = request(
        &a,
        "member-token-1",
        "GET",
        &format!("/api/v4/profiles/{child}/home/rows"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{rows}");
    crate::engine_v3::continuation::releases::wait(&a, profile).await;
    assert!(calls.load(Ordering::SeqCst) > fetched, "the refresh read the changed document");
    let listed = continue_entries(&a, &child).await;
    let moved = revision_of(&a, &child) - start;
    assert_eq!((listed.len(), moved), (0, 1), "listed entries, and how far the policy revision moved");
    task.abort();
}
