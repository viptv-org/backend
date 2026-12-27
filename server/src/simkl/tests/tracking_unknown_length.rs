use super::tracking_fixture::*;
use super::*;

const MOVIE: &str = "simkl:movie:10";
const PROGRESS: &str = "/api/profiles/1/progress";
const EVENTS: &str = "/api/profiles/1/playback-events";

type Writes = Arc<Mutex<Vec<Value>>>;

async fn save(app: &App, id: &str, position: u64, duration: u64, ended: bool) {
    let mut body = history_body(id, position, duration);
    body["ended"] = json!(ended);
    let (status, answer) = request(app, "member-token-1", "PUT", PROGRESS, body).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
}

async fn send(app: &App, sequence: u64, action: &str, position: u64, ended: bool) -> Value {
    let event = json!({"attempt_id":"attempt","sequence":sequence,"identity":media_identity(MOVIE,"movie",None),"event":action,"position_millis":position,"duration_millis":0,"ended":ended});
    let (status, answer) = request(app, "member-token-1", "POST", EVENTS, event).await;
    assert_eq!(status, StatusCode::OK, "{action} at {position}: {answer}");
    answer
}

fn sent(writes: &Writes) -> Vec<String> {
    writes.lock().unwrap().iter().map(|write| write["path"].as_str().unwrap().to_owned()).collect()
}

fn receipts(app: &App) -> i64 {
    app.db.lock().unwrap().query_row("SELECT count(*) FROM simkl_tracking_receipts", [], |row| row.get(0)).unwrap()
}

fn no_length() -> Value {
    json!({"state":"unavailable","provider_id":"simkl","reason":"runtime_unavailable"})
}

#[tokio::test]
async fn a_title_that_ended_is_exported_without_a_length() {
    for (id, ids) in [(MOVIE, json!({"simkl":10})), ("tt1234567", json!({"imdb":"tt1234567"}))] {
        let (app, task, writes) = tracking_server().await;
        save(&app, id, 42_125, 0, true).await;
        receipt(&app, id, "done").await;
        assert_eq!(sent(&writes), ["history"], "{id}");
        let movie = writes.lock().unwrap()[0]["body"]["movies"][0].clone();
        assert_eq!(movie["ids"], ids);
        assert!(movie["watched_at"].is_string(), "{movie}");
        let place = app
            .db
            .lock()
            .unwrap()
            .query_row("SELECT position,duration FROM progress WHERE id=?1", [id], |row| Ok((row.get::<_, f64>(0)?, row.get::<_, f64>(1)?)))
            .unwrap();
        assert_eq!(place, (42.125, 0.0), "{id}");
        task.abort();
    }
}

#[tokio::test]
async fn a_title_that_ended_short_of_its_length_is_exported() {
    let (app, task, writes) = tracking_server().await;
    save(&app, MOVIE, 90_000, 100_000, true).await;
    receipt(&app, MOVIE, "done").await;
    assert_eq!(sent(&writes), ["history"]);
    task.abort();
}

#[tokio::test]
async fn a_save_without_a_length_that_did_not_end_is_not_exported() {
    let (app, task, writes) = tracking_server().await;
    save(&app, MOVIE, 42_125, 0, false).await;
    assert_eq!((receipts(&app), app.simkl.tracking.pending_count()), (0, 0));
    assert!(sent(&writes).is_empty());
    task.abort();
}

#[tokio::test]
async fn a_stop_that_ended_without_a_length_counts_as_watched() {
    for (started, expected) in [(0, vec!["start", "stop"]), (600_000, vec!["stop"])] {
        let (app, task, writes) = tracking_server().await;
        send(&app, 1, "start", started, false).await;
        let answer = send(&app, 2, "stop", 2_400_000, true).await;
        assert_eq!((&answer["state"], &answer["completed"]), (&json!("recorded"), &json!(true)), "started at {started}: {answer}");
        assert_eq!(sent(&writes), expected, "started at {started}");
        assert_eq!(writes.lock().unwrap().last().unwrap()["body"]["progress"], 100.0);
        receipt(&app, MOVIE, "done").await;
        task.abort();
    }
}

#[tokio::test]
async fn a_pause_or_stop_without_a_length_stays_unsent() {
    let (app, task, writes) = tracking_server().await;
    send(&app, 1, "start", 0, false).await;
    for (sequence, action, position) in [(2, "pause", 42_125), (3, "start", 42_125), (4, "stop", 2_400_000)] {
        assert_eq!(send(&app, sequence, action, position, false).await, no_length(), "{action} at {position}");
    }
    assert_eq!(sent(&writes), ["start"]);
    assert_eq!(receipts(&app), 0);
    task.abort();
}

#[tokio::test]
async fn a_title_that_ended_without_a_length_is_exported_once() {
    let (app, task, writes) = tracking_server().await;
    send(&app, 1, "start", 0, false).await;
    save(&app, MOVIE, 2_400_000, 0, true).await;
    receipt(&app, MOVIE, "done").await;
    let answer = send(&app, 2, "stop", 2_400_000, true).await;
    assert_eq!((&answer["completed"], &answer["deduplicated"]), (&json!(true), &json!(true)), "{answer}");
    assert_eq!(sent(&writes), ["start", "history"]);
    task.abort();

    let (app, task, writes) = tracking_server().await;
    send(&app, 1, "start", 0, false).await;
    send(&app, 2, "stop", 2_400_000, true).await;
    receipt(&app, MOVIE, "done").await;
    save(&app, MOVIE, 2_400_000, 0, true).await;
    assert_eq!(app.simkl.tracking.pending_count(), 0);
    assert_eq!(sent(&writes), ["start", "stop"]);
    task.abort();
}
