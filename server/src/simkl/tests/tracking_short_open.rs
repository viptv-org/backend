use super::tracking_fixture::*;
use super::*;

const MOVIE: &str = "simkl:movie:10";
const LENGTH: u64 = 100_000;
const EVENTS: &str = "/api/profiles/1/playback-events";

fn event(attempt: &str, sequence: u64, action: &str, position: u64, duration: u64) -> Value {
    json!({"attempt_id":attempt,"sequence":sequence,"identity":media_identity(MOVIE,"movie",None),"event":action,"position_millis":position,"duration_millis":duration})
}

async fn send(app: &App, event: Value) -> Value {
    let (status, answer) = request(app, "member-token-1", "POST", EVENTS, event).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    answer
}

#[tokio::test]
async fn a_short_open_of_a_finished_title_never_reaches_a_tracker_and_a_rewatch_does() {
    let (app, task, writes) = tracking_server().await;
    let progress = "/api/profiles/1/progress";
    let sent = || writes.lock().unwrap().iter().map(|write| write["path"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
    assert_eq!(send(&app, event("first", 1, "start", 0, LENGTH)).await["state"], "recorded");
    assert_eq!(request(&app, "member-token-1", "PUT", progress, history_body(MOVIE, 95_000, LENGTH)).await.0, StatusCode::OK);
    receipt(&app, MOVIE, "done").await;
    assert_eq!(send(&app, event("first", 2, "stop", 95_000, LENGTH)).await["completed"], true);
    assert_eq!(sent(), ["start", "history"]);

    for (sequence, action, position, duration) in [(1, "start", 0, 0), (2, "pause", 3_000, LENGTH), (3, "start", 3_000, LENGTH), (4, "stop", 4_999, LENGTH)] {
        assert_eq!(request(&app, "member-token-1", "PUT", progress, history_body(MOVIE, position, duration)).await.0, StatusCode::OK);
        let answer = send(&app, event("second", sequence, action, position, duration)).await;
        assert_eq!(answer, json!({"state":"ignored","provider_id":"simkl","reason":"finished_title"}), "{action} at {position}");
    }
    assert_eq!(sent(), ["start", "history"]);

    assert_eq!(send(&app, event("third", 1, "start", 0, LENGTH)).await["state"], "ignored");
    assert_eq!(request(&app, "member-token-1", "PUT", progress, history_body(MOVIE, 5_000, LENGTH)).await.0, StatusCode::OK);
    assert_eq!(send(&app, event("third", 2, "pause", 5_000, LENGTH)).await["state"], "recorded");
    assert_eq!(send(&app, event("third", 3, "start", 2_000, LENGTH)).await["state"], "recorded");
    assert_eq!(sent(), ["start", "history", "pause", "start"]);
    task.abort();
}
