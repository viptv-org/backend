use super::tracking_fixture::*;
use super::*;

const MOVIE: &str = "simkl:movie:10";
const LENGTH: u64 = 5_400_000;

fn event(sequence: u64, action: &str, position: u64, duration: u64, ended: bool) -> Value {
    json!({"attempt_id":"attempt","sequence":sequence,"identity":media_identity(MOVIE,"movie",None),"event":action,"position_millis":position,"duration_millis":duration,"ended":ended})
}

#[tokio::test]
async fn a_stand_in_clip_never_reaches_a_tracker_and_the_attempt_continues() {
    let (app, task, writes) = tracking_server().await;
    let events = "/api/profiles/1/playback-events";
    let progress = "/api/profiles/1/progress";
    let (status, _) = request(&app, "member-token-1", "PUT", progress, history_body(MOVIE, 467_100, LENGTH)).await;
    assert_eq!(status, StatusCode::OK);

    let mut finished = history_body(MOVIE, 30_000, 30_000);
    finished["ended"] = json!(true);
    let (status, _) = request(&app, "member-token-1", "PUT", progress, finished).await;
    assert_eq!(status, StatusCode::OK);
    for (sequence, action, position, ended) in [(1, "start", 0, false), (2, "pause", 12_000, false), (3, "stop", 30_000, true)] {
        let (status, answer) = request(&app, "member-token-1", "POST", events, event(sequence, action, position, 30_000, ended)).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(answer, json!({"state":"ignored","provider_id":"simkl","reason":"stand_in_clip"}));
    }
    let receipts: i64 = app.db.lock().unwrap().query_row("SELECT count(*) FROM simkl_tracking_receipts", [], |row| row.get(0)).unwrap();
    assert_eq!(receipts, 0);
    assert!(writes.lock().unwrap().is_empty());

    let (status, answer) = request(&app, "member-token-1", "POST", events, event(4, "pause", 480_000, LENGTH, false)).await;
    assert_eq!((status, &answer["state"]), (StatusCode::OK, &json!("recorded")), "{answer}");
    let paths = writes.lock().unwrap().iter().map(|write| write["path"].clone()).collect::<Vec<_>>();
    assert_eq!(paths, [json!("pause")]);
    task.abort();
}
