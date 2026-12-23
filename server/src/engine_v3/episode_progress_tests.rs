use crate::{auth_integration_tests::fixture, test_support::request, *};

const SERIES: &str = "tt38262097";

async fn stack() -> (App, tokio::task::JoinHandle<()>) {
    let videos = (1..=6)
        .map(|episode| json!({"id":format!("{SERIES}:1:{episode}"),"season":1,"episode":episode,"title":format!("Episode {episode}")}))
        .collect::<Vec<_>>();
    let router = Router::new().route(
        &format!("/meta/series/{SERIES}.json"),
        get(move || {
            let videos = videos.clone();
            async move {
                axum::Json(json!({"meta":{"id":SERIES,"type":"series","name":"Level 999 no Murabito","videos":videos}}))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = crate::test_support::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut app = fixture();
    app.addons.allow_test_loopback = true;
    app.db.lock().unwrap().execute("INSERT INTO addons(id,name,manifest_url,manifest,account_id) VALUES(101,'Metadata',?1,?2,1)",params![format!("http://{address}/manifest.json"),json!({"id":"fixture","name":"Metadata","version":"1","resources":["meta"],"types":["series"]}).to_string()]).unwrap();
    crate::test_support::encrypt_fixture_sources(&app);
    (app, task)
}

async fn episodes(app: &App, path: &str) -> Vec<Value> {
    let (status, detail) = request(app, "member-token-1", "GET", path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    detail["episodes"].as_array().unwrap().clone()
}

fn episode(episodes: &[Value], number: u64) -> &Value {
    episodes
        .iter()
        .find(|card| card["identity"]["episode"]["episode"] == number)
        .unwrap_or_else(|| panic!("episode {number} missing"))
}

fn watched(card: &Value) -> bool {
    card["badges"]
        .as_array()
        .is_some_and(|badges| badges.iter().any(|badge| badge == "Watched"))
}

fn seed_owner_rows(app: &App) {
    let db = app.db.lock().unwrap();
    for number in [1, 2] {
        db.execute("INSERT INTO progress(profile_id,id,type,name,poster,position,duration,updated_at,context,title_id) VALUES(1,?1,'series','Level 999 no Murabito',NULL,0,0,0,?2,?3)",
            params![format!("{SERIES}:1:{number}"),json!({"episode":number,"imdb_id":SERIES,"season":1,"series_id":SERIES,"stremio_completion_only":true,"stremio_import_watched":true,"stremio_watch_date_unknown":true,"watched_override":true}).to_string(),SERIES]).unwrap();
    }
    db.execute("INSERT INTO progress(profile_id,id,type,name,poster,position,duration,updated_at,context,title_id) VALUES(1,?1,'series','Level 999 no Murabito',NULL,934.737,1430.015,1792484717,?2,?3)",
        params![format!("{SERIES}:1:3"),json!({"episode":3,"imdb_id":SERIES,"season":1,"series_id":SERIES}).to_string(),SERIES]).unwrap();
    db.execute("INSERT INTO progress(profile_id,id,type,name,poster,position,duration,updated_at,context,title_id) VALUES(1,?1,'series','Level 999 no Murabito',NULL,1400,1430,1792484000,?2,?3)",
        params![format!("{SERIES}:1:4"),json!({"episode":4,"imdb_id":SERIES,"season":1,"series_id":SERIES}).to_string(),SERIES]).unwrap();
    db.execute("INSERT INTO progress(profile_id,id,type,name,poster,position,duration,updated_at,context,title_id) VALUES(1,?1,'series','Level 999 no Murabito',NULL,0.001,1420.01,1792484717,?2,?3)",
        params![format!("{SERIES}:1:5"),json!({"episode":5,"imdb_id":SERIES,"season":1,"series_id":SERIES,"stremio_import_watched":true}).to_string(),SERIES]).unwrap();
}

#[tokio::test]
async fn details_episodes_show_imported_completion_partial_progress_and_finished_playback() {
    let (app, task) = stack().await;
    seed_owner_rows(&app);
    for path in [
        format!("/api/meta/series/{SERIES}"),
        format!("/api/meta/series/{SERIES}?provider_id=stremio&addon_id=101"),
        format!("/api/meta/series/{SERIES}?offset=0&limit=96"),
    ] {
        let list = episodes(&app, &path).await;
        for number in [1, 2, 4, 5] {
            let card = episode(&list, number);
            assert!(watched(card), "{path}: E{number} must be watched: {card}");
            assert!(card["progress"].is_null(), "{path}: completed E{number} has no partial bar: {card}");
        }
        let partial = episode(&list, 3);
        assert!(!watched(partial), "{path}: E3 is in progress: {partial}");
        let fraction = partial["progress"].as_f64().unwrap_or_else(|| panic!("{path}: E3 progress: {partial}"));
        assert!((fraction - 934.737 / 1430.015).abs() < 1e-6, "{path}: {fraction}");
        let unseen = episode(&list, 6);
        assert!(!watched(unseen) && unseen["progress"].is_null(), "{path}: E6 is unseen: {unseen}");
    }
    task.abort();
}

#[tokio::test]
async fn a_resume_in_viptv_after_the_import_keeps_its_progress() {
    let (app, task) = stack().await;
    seed_owner_rows(&app);
    let list = episodes(&app, &format!("/api/meta/series/{SERIES}?provider_id=stremio&addon_id=101")).await;
    let seeded = episode(&list, 5).clone();
    let record = json!({"identity":seeded["identity"],"parent_identity":seeded["parent_identity"],"provider_id":"library","title":"Level 999 no Murabito","poster":null,"landscape":null,"position_millis":400_000,"duration_millis":1_420_000,"updated_at_millis":0,"completed_at_millis":null});
    let (status, body) = request(&app, "member-token-1", "PUT", "/api/profiles/1/progress", json!({"record":record})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let context: String = app.db.lock().unwrap().query_row("SELECT context FROM progress WHERE profile_id=1 AND type='series' AND id=?1", [format!("{SERIES}:1:5")], |r| r.get(0)).unwrap();
    assert!(serde_json::from_str::<Value>(&context).unwrap().get("stremio_import_watched").is_none(), "{context}");
    let list = episodes(&app, &format!("/api/meta/series/{SERIES}")).await;
    let card = episode(&list, 5);
    assert!(!watched(card), "{card}");
    let fraction = card["progress"].as_f64().unwrap_or_else(|| panic!("{card}"));
    assert!((fraction - 400.0 / 1420.0).abs() < 1e-6, "{fraction}");
    task.abort();
}

#[tokio::test]
async fn details_episode_state_is_private_to_the_selected_profile() {
    let (app, task) = stack().await;
    seed_owner_rows(&app);
    {
        let db = app.db.lock().unwrap();
        db.execute("INSERT INTO profiles(id,name,avatar_seed,presentation_complete) VALUES(2,'Other','fixture-two',1)", []).unwrap();
        db.execute("INSERT INTO profile_owners(profile_id,account_id,created_at) VALUES(2,1,0)", []).unwrap();
        db.execute("INSERT INTO auth_profiles VALUES(1,2)", []).unwrap();
        db.execute("UPDATE auth_sessions SET profile_id=2 WHERE account_id=1", []).unwrap();
    }
    let list = episodes(&app, &format!("/api/meta/series/{SERIES}")).await;
    assert_eq!(list.len(), 6);
    for card in &list {
        assert!(!watched(card) && card["progress"].is_null(), "another profile's state leaked: {card}");
    }
    task.abort();
}

#[tokio::test]
async fn details_episodes_reflect_origin_scoped_playback_records() {
    let (app, task) = stack().await;
    let path = format!("/api/meta/series/{SERIES}?provider_id=stremio&addon_id=101");
    let list = episodes(&app, &path).await;
    for (number, position, ended) in [(5, 40_000, false), (6, 10_000, true)] {
        let card = episode(&list, number).clone();
        assert!(!card["metadata_origin"].is_null(), "{card}");
        let record = json!({"identity":card["identity"],"metadata_origin":card["metadata_origin"],"parent_identity":card["parent_identity"],"provider_id":card["provider_id"],"title":card["title"],"poster":null,"landscape":null,"position_millis":position,"duration_millis":100_000,"updated_at_millis":0,"presentation":card});
        let (status, body) = request(&app, "member-token-1", "PUT", "/api/profiles/1/progress",
            json!({"record":record,"parent_identity":card["parent_identity"],"ended":ended})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    let scoped: i64 = app.db.lock().unwrap().query_row("SELECT count(*) FROM engine_scoped_records WHERE profile_id=1 AND record_kind='playback'", [], |r| r.get(0)).unwrap();
    assert_eq!(scoped, 2, "playback went through the origin-scoped store");
    let list = episodes(&app, &path).await;
    let partial = episode(&list, 5);
    assert_eq!(partial["progress"], 0.4, "{partial}");
    assert!(!watched(partial), "{partial}");
    let finished = episode(&list, 6);
    assert!(watched(finished) && finished["progress"].is_null(), "{finished}");
    task.abort();
}

const CREDITS_MILLIS: u64 = 1_329_000;
const EPISODE_MILLIS: u64 = 1_421_000;

async fn report(app: &App, card: &Value, position: u64, ended: bool) {
    let record = json!({"identity":card["identity"],"metadata_origin":card["metadata_origin"],"parent_identity":card["parent_identity"],"provider_id":card["provider_id"],"title":card["title"],"poster":null,"landscape":null,"position_millis":position,"duration_millis":EPISODE_MILLIS,"updated_at_millis":0,"presentation":card});
    let (status, body) = request(app, "member-token-1", "PUT", "/api/profiles/1/progress",
        json!({"record":record,"parent_identity":card["parent_identity"],"ended":ended})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn every_exit_in_the_end_credits_completes_on_every_surface() {
    let (app, task) = stack().await;
    let path = format!("/api/meta/series/{SERIES}?provider_id=stremio&addon_id=101");
    let list = episodes(&app, &path).await;
    let exits = [
        (1, "end of stream", EPISODE_MILLIS, true),
        (2, "Back or autoplay in the credits", CREDITS_MILLIS, true),
        (3, "app backgrounded or TV Home in the credits", CREDITS_MILLIS, false),
        (4, "last periodic save in the credits", 1_280_000, false),
    ];
    for (number, _, position, ended) in exits {
        report(&app, episode(&list, number), position, ended).await;
    }
    report(&app, episode(&list, 5), 1_270_000, false).await;
    let list = episodes(&app, &path).await;
    for (number, exit, _, _) in exits {
        let card = episode(&list, number);
        assert!(watched(card) && card["progress"].is_null(), "{exit}: E{number} shows watched: {card}");
    }
    let stopped = episode(&list, 5);
    assert!(!watched(stopped) && stopped["progress"].as_f64().is_some(), "E5 stopped before the credits: {stopped}");
    let (_, history) = request(&app, "member-token-1", "GET", "/api/profiles/1/history", Value::Null).await;
    for entry in history.as_array().unwrap() {
        let number = entry["card"]["identity"]["episode"]["episode"].as_u64().unwrap();
        assert_eq!(entry["completed_at_millis"].is_u64(), number != 5, "history E{number}: {entry}");
        assert_eq!(entry["card"]["subtitle"] == "Watched", number != 5, "history E{number}: {entry}");
    }
    let counted: i64 = app.db.lock().unwrap().query_row("SELECT count(*) FROM engine_scoped_records WHERE profile_id=1 AND record_kind='playback' AND json_extract(value,'$.times_watched')=1 AND json_extract(value,'$._current_completed')=1", [], |r| r.get(0)).unwrap();
    assert_eq!(counted, 4);
    let (_, home) = request(&app, "member-token-1", "GET", "/api/profiles/1/home", Value::Null).await;
    let resuming: Vec<&Value> = home["rows"].as_array().unwrap().iter()
        .flat_map(|row| row["cards"].as_array().unwrap().iter())
        .filter(|card| card["view"]["preview"]["action"] == "play" && card["view"]["preview"]["resume_position_millis"].is_u64())
        .collect();
    assert!(resuming.iter().all(|card| card["identity"]["episode"]["episode"] == 5 || card["identity"]["episode"]["episode"].is_null()), "only E5 resumes: {resuming:?}");
    task.abort();
}

#[tokio::test]
async fn credits_stops_saved_before_the_rule_complete_once_on_startup() {
    let (app, task) = stack().await;
    let path = format!("/api/meta/series/{SERIES}?provider_id=stremio&addon_id=101");
    let list = episodes(&app, &path).await;
    report(&app, episode(&list, 1), CREDITS_MILLIS, false).await;
    report(&app, episode(&list, 2), 1_200_000, false).await;
    let db = app.db.lock().unwrap();
    db.execute("UPDATE engine_scoped_records SET value=json_set(value,'$.completed_at_millis',json('null'),'$.times_watched',0,'$._current_completed',json('false')) WHERE record_kind='playback'", []).unwrap();
    db.execute("DELETE FROM schema_migrations WHERE version=6", []).unwrap();
    super::scoped_library::migrate_completion_rule(&db).unwrap();
    super::scoped_library::migrate_completion_rule(&db).unwrap();
    let state = |episode: u64| -> (Option<u64>, u64, bool) {
        db.query_row("SELECT json_extract(value,'$.completed_at_millis'),json_extract(value,'$.times_watched'),json_extract(value,'$._current_completed') FROM engine_scoped_records WHERE record_kind='playback' AND json_extract(value,'$.identity.episode.episode')=?1", [episode], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap()
    };
    let (completed, times, current) = state(1);
    assert!(completed.is_some() && times == 1 && current);
    assert_eq!(state(2), (None, 0, false));
    drop(db);
    task.abort();
}

fn place(app: &App, release: &str, count: usize) {
    let place = json!({
        "identity": {"id": SERIES, "kind": "series", "ids": [{"namespace":"imdb","value":SERIES}], "episode": null, "edition": null},
        "layout": {"Segments": {"release_season": 1, "segments": [{"season": 2, "first": 1, "last": count, "offset": 0}]}},
        "numbers": {"by_id": {}, "spans_seasons": false},
    });
    app.db.lock().unwrap().execute("INSERT INTO anime_season_places(account_id,release,place) VALUES(1,?1,?2)", params![release, place.to_string()]).unwrap();
}

fn card_of(title: &str, episode: usize) -> Value {
    let origin = if title.starts_with("simkl:") {
        json!({"provider_id":"simkl","connection_id":null,"incarnation":null})
    } else {
        json!({"provider_id":"stremio","connection_id":"addon:101","incarnation":"0123456789abcdef0123456789abcdef"})
    };
    json!({
        "identity": {"id": format!("{title}:{episode}"), "kind": "series", "ids": [], "episode": {"order": "aired", "season": 1, "episode": episode}, "edition": null},
        "parent_identity": {"id": title, "kind": "series", "ids": [{"namespace":"imdb","value":SERIES}], "episode": null, "edition": null},
        "metadata_origin": origin,
        "provider_id": "addon:101",
        "title": format!("Episode {episode}"),
        "badges": [],
    })
}

#[tokio::test]
async fn a_long_page_takes_as_many_queries_as_a_short_one() {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
    use std::sync::atomic::{AtomicUsize, Ordering};
    for (title, expected) in [("mal:900", 3), (SERIES, 2), ("simkl:tv:900", 3)] {
        let app = fixture();
        place(&app, "mal:900", 128);
        app.db.lock().unwrap().execute("INSERT INTO progress(profile_id,id,type,name,poster,position,duration,updated_at,context,title_id) VALUES(1,?1,'series','Show',NULL,50,100,1792484717,'{}',?2)", params![format!("{SERIES}:2:3"), SERIES]).unwrap();
        let queries = [3, 128].map(|length| {
            let mut page = json!({"episodes": (1..=length).map(|episode| card_of(title, episode)).collect::<Vec<_>>()});
            let counted = Arc::new(AtomicUsize::new(0));
            let seen = counted.clone();
            app.db.lock().unwrap().authorizer(Some(move |context: AuthContext<'_>| {
                if matches!(context.action, AuthAction::Select) {
                    seen.fetch_add(1, Ordering::Relaxed);
                }
                Authorization::Allow
            }));
            crate::engine_v3::episode_progress::mark(&app, 1, &mut page);
            app.db.lock().unwrap().authorizer(None::<fn(AuthContext<'_>) -> Authorization>);
            let started: Vec<usize> = (0..length).filter(|index| !page["episodes"][index]["progress"].is_null()).collect();
            assert_eq!(started, if title == "mal:900" { vec![2] } else { vec![] }, "{title}");
            counted.load(Ordering::Relaxed)
        });
        assert_eq!(queries, [expected; 2], "{title}");
    }
}
