use super::tracking_fixture::*;
use super::*;

const EVENTS: &str = "/api/profiles/1/playback-events";
const EPISODE: &str = "simkl:anime:41:2:4";

fn event(sequence: u64, action: &str, id: &str, parent: Option<&str>) -> Value {
    let kind = if parent.is_some() { "series" } else { "movie" };
    let episode = parent.map(|_| json!({"order":"aired","season":2,"episode":4}));
    let mut event = json!({"attempt_id":id.replace(':',"-"),"sequence":sequence,"identity":media_identity(id,kind,episode),"event":action,"position_millis":if action=="stop" {95_000} else {0},"duration_millis":100_000,"ended":false});
    if let Some(parent) = parent {
        event["parent_identity"] = media_identity(parent, kind, None);
    }
    event
}

fn titled(key: &str, tvdb: &str, episode: Value) -> Value {
    let mut answer = json!({"id":1,"progress":95,"episode":episode});
    answer[key] = json!({"title":"Mapped Anime","ids":{"simkl":41,"imdb":"tt7654321","tmdb":"1429","tvdb":tvdb}});
    answer
}

fn receipts(app: &App) -> i64 {
    app.db.lock().unwrap().query_row("SELECT count(*) FROM simkl_tracking_receipts", [], |row| row.get(0)).unwrap()
}

#[tokio::test]
async fn a_mapped_episode_simkl_names_as_anime_is_recorded_once() {
    let answers = Arc::new(Mutex::new(Value::Null));
    let (app, task, writes) = tracking_server_with(false, answers.clone()).await;
    let cour = json!({"season":1,"number":36,"tvdb_season":2,"tvdb_number":4});
    answers.lock().unwrap()["scrobble"] = titled("anime", "267440", cour);
    for (sequence, action) in [(1, "start"), (2, "stop")] {
        let (status, answer) = request(&app, "member-token-1", "POST", EVENTS, event(sequence, action, EPISODE, Some("simkl:anime:41"))).await;
        assert_eq!((status, &answer["state"]), (StatusCode::OK, &json!("recorded")), "{answer}");
    }
    receipt(&app, EPISODE, "done").await;
    let watched = json!({"record":{"identity":media_identity(EPISODE,"series",Some(json!({"order":"aired","season":2,"episode":4}))),"provider_id":"simkl","title":"Episode","poster":null,"landscape":null,"position_millis":96_000,"duration_millis":100_000,"updated_at_millis":0,"completed_at_millis":null},"parent_identity":media_identity("simkl:anime:41","series",None),"ended":false});
    let (status, answer) = request(&app, "member-token-1", "PUT", "/api/profiles/1/progress", watched).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let paths: Vec<_> = writes.lock().unwrap().iter().map(|write| write["path"].clone()).collect();
    assert_eq!(paths, [json!("start"), json!("stop")]);
    task.abort();
}

#[tokio::test]
async fn another_show_or_episode_is_never_taken_for_the_one_played() {
    let answers = Arc::new(Mutex::new(Value::Null));
    let (app, task, writes) = tracking_server_with(false, answers.clone()).await;
    let (status, answer) = request(&app, "member-token-1", "POST", EVENTS, event(1, "start", EPISODE, Some("simkl:anime:41"))).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let mut sequence = 1;
    for key in ["show", "anime"] {
        for (tvdb, episode) in [
            ("348545", json!({"season":1,"number":36,"tvdb_season":2,"tvdb_number":4})),
            ("267440", json!({"season":1,"number":37,"tvdb_season":2,"tvdb_number":5})),
            ("267440", json!({"season":2,"number":4,"tvdb_season":3,"tvdb_number":4})),
            ("267440", json!({"season":1,"number":36})),
        ] {
            sequence += 1;
            let named = titled(key, tvdb, episode);
            answers.lock().unwrap()["scrobble"] = named.clone();
            let (status, answer) = request(&app, "member-token-1", "POST", EVENTS, event(sequence, "stop", EPISODE, Some("simkl:anime:41"))).await;
            assert_eq!(status, StatusCode::BAD_GATEWAY, "{named}: {answer}");
        }
    }
    assert_eq!(writes.lock().unwrap().len(), 9);
    assert_eq!(receipts(&app), 0);
    task.abort();
}

#[tokio::test]
async fn an_imdb_title_simkl_files_as_anime_is_recorded() {
    let answers = Arc::new(Mutex::new(Value::Null));
    let (app, task, _) = tracking_server_with(false, answers.clone()).await;
    let cour = json!({"season":1,"number":4,"tvdb_season":2,"tvdb_number":4});
    for (id, parent, episode) in [
        ("tt7654321:2:4", Some("tt7654321"), cour),
        ("tt7654321", None, Value::Null),
    ] {
        answers.lock().unwrap()["scrobble"] = titled("anime", "267440", episode);
        for (sequence, action) in [(1, "start"), (2, "stop")] {
            let (status, answer) = request(&app, "member-token-1", "POST", EVENTS, event(sequence, action, id, parent)).await;
            assert_eq!((status, &answer["state"]), (StatusCode::OK, &json!("recorded")), "{id}: {answer}");
        }
        receipt(&app, id, "done").await;
    }
    task.abort();
}

#[tokio::test]
async fn a_film_simkl_counts_as_an_anime_title_leaves_a_done_receipt() {
    let answers = Arc::new(Mutex::new(Value::Null));
    let (app, task, writes) = tracking_server_with(false, answers.clone()).await;
    answers.lock().unwrap()["history"] = json!({"added":{"movies":0,"shows":1,"episodes":0,"statuses":[{"response":{"status":"completed","simkl_type":"anime","anime_type":"movie"}}]},"not_found":{"movies":[],"shows":[],"episodes":[]}});
    let (status, answer) = request(&app, "member-token-1", "PUT", "/api/profiles/1/progress", history_body("simkl:movie:10", 95_000, 100_000)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    receipt(&app, "simkl:movie:10", "done").await;
    assert_eq!(writes.lock().unwrap()[0]["body"]["movies"][0]["ids"]["simkl"], 10);
    task.abort();
}

#[tokio::test]
async fn a_film_already_on_a_simkl_list_leaves_a_done_receipt() {
    let answers = Arc::new(Mutex::new(Value::Null));
    let (app, task, writes) = tracking_server_with(false, answers.clone()).await;
    answers.lock().unwrap()["history"] = json!({"added":{"movies":0,"shows":0,"episodes":0},"not_found":{"movies":[],"shows":[],"episodes":[]}});
    let endpoint = "/api/profiles/1/progress";
    let (status, answer) = request(&app, "member-token-1", "PUT", endpoint, history_body("simkl:movie:10", 95_000, 100_000)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    receipt(&app, "simkl:movie:10", "done").await;
    let (status, answer) = request(&app, "member-token-1", "PUT", endpoint, history_body("simkl:movie:10", 96_000, 100_000)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(writes.lock().unwrap().len(), 1);
    assert_eq!(writes.lock().unwrap()[0]["body"]["movies"][0]["ids"]["simkl"], 10);
    task.abort();
}

#[tokio::test]
async fn an_episode_already_watched_leaves_a_done_receipt() {
    let answers = Arc::new(Mutex::new(Value::Null));
    let (app, task, writes) = tracking_server_with(false, answers.clone()).await;
    answers.lock().unwrap()["history"] = json!({"added":{"movies":0,"shows":0,"episodes":0},"not_found":{"movies":[],"shows":[],"episodes":[]}});
    let mut body = history_body("simkl:tv:20:1:2", 95_000, 100_000);
    body["record"]["identity"] = media_identity("simkl:tv:20:1:2", "series", Some(json!({"order":"aired","season":1,"episode":2})));
    body["parent_identity"] = media_identity("simkl:tv:20", "series", None);
    let endpoint = "/api/profiles/1/progress";
    let (status, answer) = request(&app, "member-token-1", "PUT", endpoint, body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    receipt(&app, "simkl:tv:20:1:2", "done").await;
    assert_eq!(writes.lock().unwrap()[0]["body"]["shows"][0]["seasons"][0]["episodes"][0]["number"], 2);
    body["record"]["position_millis"] = json!(96_000);
    let (status, answer) = request(&app, "member-token-1", "PUT", endpoint, body).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(writes.lock().unwrap().len(), 1);
    task.abort();
}
