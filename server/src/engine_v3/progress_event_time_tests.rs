use crate::{auth_integration_tests::fixture, test_support::request, *};

const SERIES: &str = "tt0000363";
const DURATION: u64 = 1_431_063;
const HOUR: u64 = 3_600_000;

async fn stack() -> (App, tokio::task::JoinHandle<()>, Vec<Value>) {
    let router = Router::new().route(
        "/meta/series/:file",
        get(|Path(file): Path<String>| async move {
            let id = file.trim_end_matches(".json").to_owned();
            let videos = (1..=21)
                .map(|episode| json!({"id":format!("{id}:1:{episode}"),"season":1,"episode":episode,"title":format!("Episode {episode}"),"released":"2020-01-01T00:00:00Z"}))
                .collect::<Vec<_>>();
            axum::Json(json!({"meta":{"id":id,"type":"series","name":"Event time fixture","videos":videos}}))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut app = fixture();
    app.addons.allow_test_loopback = true;
    app.db.lock().unwrap().execute("INSERT INTO addons(id,name,manifest_url,manifest,account_id) VALUES(101,'Metadata',?1,?2,1)",params![format!("http://{address}/manifest.json"),json!({"id":"fixture","name":"Metadata","version":"1","resources":["meta"],"types":["series"]}).to_string()]).unwrap();
    crate::test_support::encrypt_fixture_sources(&app);
    let episodes = series(&app, SERIES).await;
    (app, task, episodes)
}

async fn series(app: &App, id: &str) -> Vec<Value> {
    let path = format!("/api/meta/series/{id}?provider_id=stremio&addon_id=101");
    let (status, detail) = request(app, "member-token-1", "GET", &path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    let mut episodes = detail["episodes"].as_array().unwrap().clone();
    episodes.sort_by_key(|card| card["identity"]["episode"]["episode"].as_u64().unwrap());
    assert_eq!(episodes.len(), 21);
    episodes
}

fn now() -> u64 {
    util::now_millis() as u64
}

async fn write(app: &App, card: &Value, position: u64, at: u64, ended: bool) {
    let record = json!({"identity":card["identity"],"metadata_origin":card["metadata_origin"],"parent_identity":card["parent_identity"],"provider_id":card["provider_id"],"title":card["title"],"poster":null,"landscape":null,"position_millis":position,"duration_millis":DURATION,"updated_at_millis":at,"completed_at_millis":null,"presentation":card});
    let (status, body) = request(app, "member-token-1", "PUT", "/api/profiles/1/progress",
        json!({"record":record,"parent_identity":card["parent_identity"],"ended":ended})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

fn stored(app: &App, card: &Value) -> (u64, Value) {
    let (updated, raw): (u64, String) = app.db.lock().unwrap().query_row(
        "SELECT updated_at_millis,value FROM engine_scoped_records WHERE profile_id=1 AND record_kind='playback' AND identity_id=?1",
        [card["identity"]["id"].as_str().unwrap()], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    (updated, serde_json::from_str(&raw).unwrap())
}

async fn continuation(app: &App) -> Value {
    let (status, page) = request(app, "member-token-1", "GET", "/api/profiles/1/continue", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["entries"].as_array().unwrap().len(), 1, "{page}");
    page["entries"][0].clone()
}

async fn next_up(app: &App, anchor: &Value) -> Value {
    let (status, next) = request(app, "member-token-1", "POST", "/api/profiles/1/continue/next",
        json!({"identity":anchor["identity"],"parent_identity":anchor["parent_identity"]})).await;
    assert_eq!(status, StatusCode::OK, "{next}");
    next
}

fn number(value: &Value) -> u64 {
    value["identity"]["episode"]["episode"].as_u64().unwrap()
}

#[tokio::test]
async fn a_replayed_stale_snapshot_never_reopens_a_finished_episode() {
    let (app, task, episodes) = stack().await;
    let start = now() - 30 * HOUR;
    let e16 = &episodes[15];
    write(&app, e16, 833_467, start, false).await;
    write(&app, e16, 1_427_772, start + HOUR, false).await;
    for (offset, card) in episodes[16..20].iter().enumerate() {
        write(&app, card, DURATION, start + (offset as u64 + 2) * HOUR, true).await;
    }
    let (finished_at, finished) = stored(&app, e16);
    for _ in 0..31 {
        write(&app, e16, 833_467, start, false).await;
    }
    let (updated, record) = stored(&app, e16);
    assert_eq!(updated, finished_at);
    assert_eq!(record, finished);
    assert_eq!(record["position_millis"], 1_427_772);
    assert_eq!(record["completed_at_millis"], start + HOUR);
    let entry = continuation(&app).await;
    assert_eq!(number(&entry["record"]), 20, "{entry}");
    assert_eq!(entry["status"], "Pending", "{entry}");
    let next = next_up(&app, &entry["record"]).await;
    assert_eq!(next["status"], "Next", "{next}");
    assert_eq!(number(&next["item"]), 21, "{next}");
    task.abort();
}

#[tokio::test]
async fn an_older_episode_synced_last_does_not_become_the_series_point() {
    let (app, task, episodes) = stack().await;
    let start = now() - 30 * HOUR;
    for (offset, card) in episodes[16..20].iter().enumerate() {
        write(&app, card, DURATION, start + (offset as u64 + 1) * HOUR, true).await;
    }
    write(&app, &episodes[15], DURATION, start, true).await;
    assert_eq!(stored(&app, &episodes[15]).0, start);
    let entry = continuation(&app).await;
    assert_eq!(number(&entry["record"]), 20, "{entry}");
    assert_eq!(number(&next_up(&app, &entry["record"]).await["item"]), 21);
    task.abort();
}

#[tokio::test]
async fn a_completed_rewatch_of_an_older_episode_keeps_the_furthest_point() {
    let (app, task, episodes) = stack().await;
    let start = now() - 30 * HOUR;
    for (offset, card) in episodes[16..20].iter().enumerate() {
        write(&app, card, DURATION, start + offset as u64 * HOUR, true).await;
    }
    write(&app, &episodes[2], DURATION, 0, true).await;
    let entry = continuation(&app).await;
    assert_eq!(number(&entry["record"]), 20, "{entry}");
    task.abort();
}

#[tokio::test]
async fn a_stale_write_never_lowers_progress_or_clears_completion() {
    let (app, task, episodes) = stack().await;
    let start = now() - 30 * HOUR;
    let card = &episodes[4];
    write(&app, card, DURATION, start + HOUR, true).await;
    let (updated, finished) = stored(&app, card);
    write(&app, card, 10_000, start, false).await;
    write(&app, card, DURATION, start, true).await;
    assert_eq!(stored(&app, card), (updated, finished));
    task.abort();
}

#[tokio::test]
async fn a_late_completion_still_marks_an_unfinished_record_completed() {
    let (app, task, episodes) = stack().await;
    let start = now() - 30 * HOUR;
    let card = &episodes[4];
    write(&app, card, 400_000, start + HOUR, false).await;
    write(&app, card, DURATION, start, true).await;
    let (updated, record) = stored(&app, card);
    assert_eq!(updated, start + HOUR);
    assert_eq!(record["position_millis"], 400_000);
    assert_eq!(record["completed_at_millis"], start);
    assert_eq!(record["times_watched"], 1);
    task.abort();
}

#[tokio::test]
async fn missing_or_future_event_times_use_server_time() {
    let (app, task, episodes) = stack().await;
    for (card, at) in [(&episodes[0], 0), (&episodes[1], now() + 24 * HOUR)] {
        let before = now();
        write(&app, card, 400_000, at, false).await;
        let (updated, record) = stored(&app, card);
        assert!(updated >= before && updated <= now(), "{updated}");
        assert_eq!(record["updated_at_millis"], updated);
    }
    let slow = now() - 10 * 60_000;
    write(&app, &episodes[2], 400_000, slow, false).await;
    assert_eq!(stored(&app, &episodes[2]).0, slow);
    task.abort();
}

#[tokio::test]
async fn a_genuine_rewatch_of_an_older_episode_shows_that_episode() {
    let (app, task, episodes) = stack().await;
    let start = now() - 30 * HOUR;
    for (offset, card) in episodes[..20].iter().enumerate() {
        write(&app, card, DURATION, start + offset as u64 * 60_000, true).await;
    }
    write(&app, &episodes[2], 30_000, 0, false).await;
    let entry = continuation(&app).await;
    assert_eq!(number(&entry["record"]), 3, "{entry}");
    assert_eq!(entry["status"], "Resume", "{entry}");
    assert_eq!(entry["record"]["position_millis"], 30_000);
    write(&app, &episodes[2], 400_000, 0, false).await;
    let entry = continuation(&app).await;
    assert_eq!(number(&entry["record"]), 3, "{entry}");
    assert_eq!(entry["record"]["position_millis"], 400_000);
    task.abort();
}

#[tokio::test]
async fn a_live_write_from_a_device_a_few_minutes_behind_is_kept() {
    let (app, task, episodes) = stack().await;
    let card = &episodes[0];
    write(&app, card, 400_000, now(), false).await;
    let before = now();
    write(&app, card, 500_000, now() - 3 * 60_000, false).await;
    let (updated, record) = stored(&app, card);
    assert_eq!(record["position_millis"], 500_000);
    assert!(updated >= before, "{updated}");
    task.abort();
}

#[tokio::test]
async fn any_activity_in_a_series_moves_it_to_the_front() {
    let (app, task, episodes) = stack().await;
    let other = series(&app, "tt0000364").await;
    let start = now() - 30 * HOUR;
    write(&app, &episodes[19], DURATION, start, true).await;
    write(&app, &other[0], DURATION, start + HOUR, true).await;
    write(&app, &episodes[2], DURATION, start + 2 * HOUR, true).await;
    let (status, page) = request(&app, "member-token-1", "GET", "/api/profiles/1/continue", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let entries = page["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2, "{page}");
    assert_eq!(entries[0]["record"]["parent_identity"]["id"], SERIES, "{page}");
    assert_eq!(number(&entries[0]["record"]), 20, "{page}");
    assert_eq!(entries[1]["record"]["parent_identity"]["id"], "tt0000364", "{page}");
    task.abort();
}

#[tokio::test]
async fn a_stale_mid_episode_write_at_server_time_never_reopens_a_finished_episode() {
    use tracing::instrument::WithSubscriber;
    let (app, task, episodes) = stack().await;
    let e16 = &episodes[15];
    write(&app, e16, 833_467, 0, false).await;
    write(&app, e16, 1_427_772, 0, false).await;
    for card in &episodes[16..20] {
        write(&app, card, DURATION, 0, true).await;
    }
    let (finished_at, finished) = stored(&app, e16);
    let (subscriber, captured) = crate::test_support::capture_logs(tracing::Level::INFO);
    for _ in 0..8 {
        write(&app, e16, 833_467, 0, false).with_subscriber(subscriber.clone()).await;
    }
    assert_eq!(stored(&app, e16), (finished_at, finished));
    let logs = captured.text();
    let line = logs.lines().find(|line| line.contains("stale_resume_ignored")).expect(&logs);
    assert!(line.contains("record_tag="), "{line}");
    assert!(!logs.contains(SERIES), "{logs}");
    let entry = continuation(&app).await;
    assert_eq!(number(&entry["record"]), 20, "{entry}");
    assert_eq!(number(&next_up(&app, &entry["record"]).await["item"]), 21);
    task.abort();
}

#[tokio::test]
async fn a_write_near_the_start_of_a_finished_episode_is_activity() {
    let (app, task, episodes) = stack().await;
    let start = now() - 30 * HOUR;
    let card = &episodes[4];
    write(&app, card, DURATION, start, true).await;
    for position in [170_000, 60_000] {
        write(&app, card, DURATION, 0, true).await;
        let before = now();
        write(&app, card, position, 0, false).await;
        let (updated, record) = stored(&app, card);
        assert!(updated >= before, "{position}: {updated}");
        assert_eq!(record["position_millis"], position);
    }
    task.abort();
}

#[tokio::test]
async fn a_repeated_identical_position_does_not_reorder_series() {
    let (app, task, episodes) = stack().await;
    let other = series(&app, "tt0000364").await;
    let start = now() - 30 * HOUR;
    write(&app, &episodes[4], 400_000, start, false).await;
    write(&app, &other[0], 400_000, start + HOUR, false).await;
    for _ in 0..3 {
        write(&app, &episodes[4], 400_000, 0, false).await;
    }
    assert_eq!(stored(&app, &episodes[4]).0, start);
    let (status, page) = request(&app, "member-token-1", "GET", "/api/profiles/1/continue", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let entries = page["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2, "{page}");
    assert_eq!(entries[0]["record"]["parent_identity"]["id"], "tt0000364", "{page}");
    task.abort();
}
