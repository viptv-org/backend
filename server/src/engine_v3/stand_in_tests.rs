use crate::{auth_integration_tests::fixture, test_support::request, *};
use tracing::instrument::WithSubscriber;

const SERIES: &str = "tt0000756";
const PROGRESS: &str = "/api/profiles/1/progress";

async fn stack() -> (App, tokio::task::JoinHandle<()>, Vec<Value>) {
    let router = Router::new().route(
        "/meta/series/:file",
        get(|| async {
            let video = |season: u32, episode: u32| json!({"id":format!("{SERIES}:{season}:{episode}"),"season":season,"episode":episode,"title":format!("Episode {season}x{episode}"),"released":"2020-01-01T00:00:00Z"});
            let mut videos = (1..=6).map(|episode| video(1, episode)).collect::<Vec<_>>();
            videos.push(video(0, 1));
            videos[5]["runtime"] = json!("24 min");
            axum::Json(json!({"meta":{"id":SERIES,"type":"series","name":"Stand-in fixture","videos":videos}}))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut app = fixture();
    app.addons.allow_test_loopback = true;
    app.db.lock().unwrap().execute("INSERT INTO addons(id,name,manifest_url,manifest,account_id) VALUES(101,'Metadata',?1,?2,1)",params![format!("http://{address}/manifest.json"),json!({"id":"fixture","name":"Metadata","version":"1","resources":["meta"],"types":["series"]}).to_string()]).unwrap();
    crate::test_support::encrypt_fixture_sources(&app);
    let (status, detail) = request(&app, "member-token-1", "GET", &format!("/api/meta/series/{SERIES}?provider_id=stremio&addon_id=101"), Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    let episodes = detail["episodes"].as_array().unwrap().clone();
    assert_eq!(episodes.len(), 7, "{detail}");
    (app, task, episodes)
}

fn episode(episodes: &[Value], season: u64, number: u64) -> Value {
    let found = episodes.iter().find(|card| {
        let at = &card["identity"]["episode"];
        at["season"] == season && at["episode"] == number
    });
    found.unwrap().clone()
}

fn legacy(card: &Value) -> Value {
    let mut card = card.clone();
    card.as_object_mut().unwrap().remove("metadata_origin");
    card
}

fn body(card: &Value, position: u64, duration: u64, ended: bool) -> Value {
    let mut record = json!({"identity":card["identity"],"metadata_origin":card["metadata_origin"],"parent_identity":card["parent_identity"],"provider_id":card["provider_id"],"title":card["title"],"poster":null,"landscape":null,"position_millis":position,"duration_millis":duration,"updated_at_millis":0,"completed_at_millis":null,"presentation":card});
    if card["metadata_origin"].is_null() {
        record.as_object_mut().unwrap().remove("metadata_origin");
    }
    json!({"record":record,"parent_identity":card["parent_identity"],"ended":ended})
}

async fn write(app: &App, card: &Value, position: u64, duration: u64, ended: bool) {
    let (status, answer) = request(app, "member-token-1", "PUT", PROGRESS, body(card, position, duration, ended)).await;
    assert_eq!((status, answer), (StatusCode::OK, json!({"ok":true})));
}

fn scoped(app: &App, card: &Value) -> Option<Value> {
    app.db.lock().unwrap().query_row(
        "SELECT value FROM engine_scoped_records WHERE profile_id=1 AND record_kind='playback' AND identity_id=?1",
        [card["identity"]["id"].as_str().unwrap()], |row| row.get::<_, String>(0)).optional().unwrap()
        .map(|raw| serde_json::from_str(&raw).unwrap())
}

fn plain(app: &App, card: &Value) -> Option<(f64, f64, i64)> {
    app.db.lock().unwrap().query_row("SELECT position,duration,updated_at FROM progress WHERE profile_id=1 AND id=?1",
        [card["identity"]["id"].as_str().unwrap()], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).optional().unwrap()
}

fn resume(app: &App, card: &Value) -> (&'static str, f64) {
    let card = serde_json::from_value(card.clone()).unwrap();
    let outcome = engine_v3::scoped_library::resume_outcome_db(&app.db.lock().unwrap(), 1, &card).unwrap();
    (outcome.reason, outcome.position)
}

#[tokio::test]
async fn the_reported_sequence_keeps_the_resume_point_and_logs_why() {
    let (app, task, episodes) = stack().await;
    let card = episode(&episodes, 1, 1);
    write(&app, &card, 467_100, 1_420_400, false).await;
    let before = scoped(&app, &card).unwrap();
    assert_eq!(resume(&app, &card), ("found", 467.1));

    let (subscriber, captured) = crate::test_support::capture_logs(tracing::Level::INFO);
    write(&app, &card, 30_000, 30_000, true).with_subscriber(subscriber).await;

    assert_eq!(scoped(&app, &card).unwrap(), before);
    assert_eq!(before["times_watched"], 0);
    assert_eq!(before["completed_at_millis"], Value::Null);
    assert_eq!(resume(&app, &card), ("found", 467.1));
    let (_, queue) = request(&app, "member-token-1", "GET", "/api/profiles/1/continue", Value::Null).await;
    assert_eq!(queue["entries"][0]["status"], "Resume", "{queue}");
    assert_eq!(queue["entries"][0]["record"]["position_millis"], 467_100, "{queue}");
    let logs = captured.text();
    let line = logs.lines().find(|line| line.contains("Stand-in clip ignored")).expect(&logs);
    for fact in ["ignored=\"stand_in_clip\"", "evidence=\"saved_length\"", "duration_ms=30000", "expected_ms=1420400"] {
        assert!(line.contains(fact), "missing {fact} in {line}");
    }
    assert!(!logs.contains(SERIES), "{logs}");

    write(&app, &card, 1_420_400, 1_420_400, true).await;
    assert_eq!(scoped(&app, &card).unwrap()["times_watched"], 1);
    task.abort();
}

#[tokio::test]
async fn a_clip_left_early_does_not_replace_the_position_either() {
    let (app, task, episodes) = stack().await;
    let card = episode(&episodes, 1, 1);
    write(&app, &card, 467_100, 1_420_400, false).await;
    for (position, duration) in [(4_000, 30_000), (7_900, 8_000), (15_000, 120_000)] {
        write(&app, &card, position, duration, false).await;
        assert_eq!(resume(&app, &card), ("found", 467.1), "{duration}");
    }
    task.abort();
}

#[tokio::test]
async fn a_finished_episode_is_not_counted_again_by_a_clip() {
    let (app, task, episodes) = stack().await;
    let card = episode(&episodes, 1, 1);
    write(&app, &card, 1_420_400, 1_420_400, true).await;
    write(&app, &card, 120_000, 1_420_400, false).await;
    write(&app, &card, 30_000, 30_000, true).await;
    let record = scoped(&app, &card).unwrap();
    assert_eq!((&record["times_watched"], &record["position_millis"]), (&json!(1), &json!(120_000)));
    task.abort();
}

#[tokio::test]
async fn an_episode_never_played_is_judged_by_its_season_or_runtime() {
    let (app, task, episodes) = stack().await;
    let described = episode(&episodes, 1, 6);
    write(&app, &described, 30_000, 30_000, true).await;
    assert_eq!(scoped(&app, &described), None);

    let unknown = episode(&episodes, 1, 1);
    write(&app, &unknown, 30_000, 30_000, true).await;
    assert!(scoped(&app, &unknown).is_some(), "nothing was known about it");

    write(&app, &episode(&episodes, 1, 2), 300_000, 1_431_000, false).await;
    write(&app, &episode(&episodes, 1, 3), 300_000, 1_420_000, false).await;
    let next = episode(&episodes, 1, 4);
    write(&app, &next, 30_000, 30_000, true).await;
    assert_eq!(scoped(&app, &next), None);
    task.abort();
}

#[tokio::test]
async fn real_short_episodes_and_specials_are_saved_as_watched() {
    let (app, task, episodes) = stack().await;
    write(&app, &episode(&episodes, 1, 2), 300_000, 1_431_000, false).await;
    write(&app, &episode(&episodes, 1, 3), 300_000, 1_420_000, false).await;
    for (card, duration) in [
        (episode(&episodes, 1, 4), 180_000),
        (episode(&episodes, 1, 5), 60_230),
        (episode(&episodes, 0, 1), 30_000),
    ] {
        write(&app, &card, duration / 2, duration, false).await;
        assert_eq!(resume(&app, &card), ("found", duration as f64 / 2000.0));
        write(&app, &card, duration, duration, true).await;
        assert_eq!(scoped(&app, &card).unwrap()["times_watched"], 1, "{duration}");
    }
    task.abort();
}

#[tokio::test]
async fn a_record_already_damaged_by_a_clip_heals_on_the_next_real_viewing() {
    let (app, task, episodes) = stack().await;
    let card = episode(&episodes, 1, 1);
    write(&app, &card, 30_000, 30_000, true).await;
    write(&app, &card, 467_100, 1_420_400, false).await;
    assert_eq!(resume(&app, &card), ("found", 467.1));
    task.abort();
}

#[tokio::test]
async fn progress_without_a_metadata_origin_is_guarded_too() {
    let (app, task, episodes) = stack().await;
    let card = legacy(&episode(&episodes, 1, 1));
    write(&app, &card, 467_100, 1_420_400, false).await;
    let before = plain(&app, &card).unwrap();
    assert_eq!((before.0, before.1), (467.1, 1420.4));
    write(&app, &card, 30_000, 30_000, true).await;
    assert_eq!(plain(&app, &card).unwrap(), before);

    let next = legacy(&episode(&episodes, 1, 2));
    write(&app, &next, 30_000, 30_000, true).await;
    assert_eq!(plain(&app, &next), None, "the season is known by now");
    write(&app, &next, 180_000, 180_000, true).await;
    assert_eq!(plain(&app, &next).unwrap().1, 180.0);
    task.abort();
}
