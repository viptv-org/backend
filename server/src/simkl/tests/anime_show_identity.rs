use super::tracking_fixture::receipt;
use super::{anime_season_numbering as numbering, *};
use crate::test_support::encrypt_fixture_sources;
use axum::routing::{get, post};

const SHOW: &str = "tt2560140";
const SEASON: &str = "simkl:anime:5000";

fn videos() -> Value {
    Value::Array(
        [(1u64, 5u64), (2, 3), (3, 22)]
            .into_iter()
            .flat_map(|(season, count)| {
                (1..=count).map(move |episode| {
                    json!({"id":format!("{SHOW}:{season}:{episode}"),"season":season,"episode":episode,"name":format!("Episode {season}x{episode}")})
                })
            })
            .collect(),
    )
}

async fn addon_meta(Path((_, _, id)): Path<(i64, String, String)>) -> axum::Json<Value> {
    let id = id.trim_end_matches(".json");
    if let Some(document) = numbering::document(id) {
        return axum::Json(document);
    }
    axum::Json(match id {
        SHOW => json!({"meta":{"id":SHOW,"type":"series","name":"Attack on Titan","tvdb_id":"267440","moviedb_id":"1429","videos":videos()}}),
        SEASON => {
            let videos: Vec<Value> = (13..=22)
                .map(|episode| json!({"id":format!("{SEASON}:3:{episode}"),"season":3,"episode":episode,"name":format!("Episode 3x{episode}")}))
                .collect();
            json!({"meta":{"id":SEASON,"type":"series","name":"Attack on Titan","imdb_id":SHOW,"videos":videos}})
        }
        _ => json!({}),
    })
}

async fn simkl_title(Path(id): Path<String>) -> axum::Json<Value> {
    if let Some(title) = numbering::simkl_title(&id) {
        return axum::Json(title);
    }
    axum::Json(match id.as_str() {
        "5000" => json!({"title":"Attack on Titan Season 3 Part 2","type":"anime","anime_type":"tv","ids":{"simkl":5000,"mal":"38524","imdb":SHOW,"tmdb":"1429","tvdb":"267440"}}),
        _ => Value::Null,
    })
}

async fn simkl_episodes(Path(id): Path<String>) -> axum::Json<Value> {
    if let Some(rows) = numbering::simkl_episodes(&id) {
        return axum::Json(rows);
    }
    axum::Json(match id.as_str() {
        "5000" => Value::Array(
            (1..=10)
                .map(|number| {
                    json!({"type":"episode","episode":number,"aired":true,"tvdb":{"season":3,"episode":12+number},"ids":{"simkl_id":5000+number}})
                })
                .collect(),
        ),
        _ => json!([]),
    })
}

async fn simkl_redirect(
    Query(query): Query<HashMap<String, String>>,
) -> axum::response::Response {
    crate::simkl::redirect::fixture::answer(match query.get("mal").map(String::as_str) {
        Some("38524") => "anime/5000/attack-on-titan-s3p2",
        Some("88002") => "anime/8002/shifted-show-2",
        _ => "",
    })
}

async fn stack() -> (App, tokio::task::JoinHandle<()>, Arc<Mutex<Vec<Value>>>) {
    stack_with(None).await
}

pub(super) async fn stack_with_seasons() -> (App, tokio::task::JoinHandle<()>) {
    let (app, task, _) = tracked_seasons().await;
    (app, task)
}

async fn tracked_seasons() -> (App, tokio::task::JoinHandle<()>, Arc<Mutex<Vec<Value>>>) {
    let manifest = json!({"id":"seasons","name":"Season Metadata","resources":["meta"],"types":["series"],"idPrefixes":["simkl:"]});
    stack_with(Some((16, "Season Metadata", manifest))).await
}

async fn stack_with(addon: Option<(i64, &str, Value)>) -> (App, tokio::task::JoinHandle<()>, Arc<Mutex<Vec<Value>>>) {
    let (mut app, token_server, _) = server().await;
    link(&app).await;
    token_server.abort();
    let writes = Arc::new(Mutex::new(Vec::<Value>::new()));
    let history = writes.clone();
    let scrobble = writes.clone();
    let routes = Router::new()
        .route("/a/:addon/meta/:kind/:id", get(addon_meta))
        .route("/anime/:id", get(simkl_title))
        .route("/anime/episodes/:id", get(simkl_episodes))
        .route("/redirect", get(simkl_redirect))
        .route(
            "/sync/history",
            post(
                move |headers: axum::http::HeaderMap, axum::Json(body): axum::Json<Value>| {
                    let history = history.clone();
                    async move {
                        assert_eq!(
                            headers[header::AUTHORIZATION],
                            "Bearer fixture-private-token"
                        );
                        history.lock().unwrap().push(json!({"path":"history","body":body}));
                        axum::Json(json!({"added":{"episodes":1}}))
                    }
                },
            ),
        )
        .route(
            "/scrobble/:action",
            post(
                move |Path(action): Path<String>,
                      headers: axum::http::HeaderMap,
                      axum::Json(body): axum::Json<Value>| {
                    let scrobble = scrobble.clone();
                    async move {
                        assert_eq!(
                            headers[header::AUTHORIZATION],
                            "Bearer fixture-private-token"
                        );
                        scrobble.lock().unwrap().push(json!({"path":action,"body":body.clone()}));
                        let action = if action == "stop" { "scrobble" } else { action.as_str() };
                        axum::Json(json!({"action":action,"show":body["show"],"episode":body["episode"]}))
                    }
                },
            ),
        )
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
    app.addons = app.addons.clone().for_account(1);
    app.addons.allow_test_loopback = true;
    app.simkl = Arc::new(crate::simkl::Service::fixture(&format!("http://{address}")));
    for (id, name, manifest) in [
        (
            4i64,
            "Cinemeta",
            json!({"id":"cinemeta","name":"Cinemeta","resources":["meta"],"types":["movie","series"],"idPrefixes":["tt"]}),
        ),
        (
            15i64,
            "AIO Metadata",
            json!({"id":"aio","name":"AIO Metadata","resources":["meta"],"types":["movie","series"],"idPrefixes":["mal"]}),
        ),
    ]
    .into_iter()
    .chain(addon)
    {
        app.db
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO addons(id,name,manifest_url,manifest,account_id)VALUES(?1,?2,?3,?4,1)",
                params![
                    id,
                    name,
                    format!("http://{address}/a/{id}/manifest.json"),
                    manifest.to_string()
                ],
            )
            .unwrap();
    }
    encrypt_fixture_sources(&app);
    (app, task, writes)
}

fn episode_identity(id: &str, season: u64, episode: u64) -> Value {
    json!({"id":id,"kind":"series","ids":[],"episode":{"order":"aired","season":season,"episode":episode},"edition":null})
}

fn series_identity(id: &str, ids: Value) -> Value {
    json!({"id":id,"kind":"series","ids":ids,"episode":null,"edition":null})
}

fn cour_episode() -> Value {
    json!({"record":{"identity":episode_identity(&format!("{SHOW}:2:3"),2,3),"provider_id":"stremio","title":"Episode 2x3","poster":null,"landscape":null,"position_millis":95_000,"duration_millis":100_000,"updated_at_millis":0,"completed_at_millis":null},"parent_identity":series_identity("simkl:anime:5000",json!([])),"ended":false})
}

fn show_identity() -> Value {
    series_identity(
        SHOW,
        json!([
            {"namespace":"imdb","value":SHOW},
            {"namespace":"tvdb","value":"267440"},
            {"namespace":"tmdb","value":"1429"},
            {"namespace":"mal","value":"38524"}
        ]),
    )
}

#[tokio::test]
async fn an_episode_outside_the_opened_simkl_cour_writes_path_a_history() {
    let (app, task, writes) = stack().await;
    let (status, result) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/progress",
        cour_episode(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    receipt(&app, &format!("{SHOW}:2:3"), "done").await;
    assert_eq!(writes.lock().unwrap().len(), 1);
    let history = writes.lock().unwrap()[0]["body"].clone();
    assert!(history["anime"].is_null());
    let show = &history["shows"][0];
    assert_eq!(show["ids"]["tvdb"], "267440");
    assert_eq!(show["ids"]["tmdb"], "1429");
    assert_eq!(show["use_tvdb_anime_seasons"], true);
    assert_eq!(show["seasons"][0]["number"], 2);
    assert_eq!(show["seasons"][0]["episodes"][0]["number"], 3);
    task.abort();
}

#[tokio::test]
async fn an_episode_reduced_to_the_show_identity_still_writes_path_a_history() {
    let (app, task, writes) = stack().await;
    let mut body = cour_episode();
    body["parent_identity"] = show_identity();
    let (status, result) = request(&app, "member-token-1", "PUT", "/api/profiles/1/progress", body).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    receipt(&app, &format!("{SHOW}:2:3"), "done").await;
    assert_eq!(writes.lock().unwrap().len(), 1);
    let history = writes.lock().unwrap()[0]["body"].clone();
    let show = &history["shows"][0];
    assert_eq!(show["ids"]["tvdb"], "267440");
    assert_eq!(show["use_tvdb_anime_seasons"], true);
    assert_eq!(show["seasons"][0]["number"], 2);
    assert_eq!(show["seasons"][0]["episodes"][0]["number"], 3);
    task.abort();
}

#[tokio::test]
async fn an_episode_outside_the_opened_simkl_cour_scrobbles_path_a() {
    let (app, task, writes) = stack().await;
    let mut event = json!({"attempt_id":"cour","sequence":1,"identity":episode_identity(&format!("{SHOW}:2:3"),2,3),"parent_identity":series_identity("simkl:anime:5000",json!([])),"event":"start","position_millis":0,"duration_millis":100_000,"ended":false});
    let (status, response) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/profiles/1/playback-events",
        event.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["action"], "start");
    event["sequence"] = json!(2);
    event["event"] = json!("stop");
    event["position_millis"] = json!(95_000);
    let (status, response) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/profiles/1/playback-events",
        event,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["state"], "recorded");
    assert_eq!(response["action"], "stop");
    assert_eq!(writes.lock().unwrap().len(), 2);
    let scrobble = writes.lock().unwrap()[1].clone();
    assert_eq!(scrobble["path"], "stop");
    assert_eq!(scrobble["body"]["show"]["ids"]["tvdb"], "267440");
    assert_eq!(scrobble["body"]["episode"]["season"], 2);
    assert_eq!(scrobble["body"]["episode"]["number"], 3);
    task.abort();
}

#[tokio::test]
async fn a_show_identity_episode_scrobbles_with_its_imdb_id() {
    let (app, task, writes) = stack().await;
    let mut body = cour_episode();
    body["record"]["identity"] = episode_identity("tt0944947:1:1", 1, 1);
    body["parent_identity"] = series_identity(
        "tt0944947",
        json!([
            {"namespace":"imdb","value":"tt0944947"},
            {"namespace":"tvdb","value":"121361"}
        ]),
    );
    let (status, result) = request(&app, "member-token-1", "PUT", "/api/profiles/1/progress", body).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            if !writes.lock().unwrap().is_empty() {
                return;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let write = writes.lock().unwrap()[0].clone();
    assert_eq!(write["path"], "history");
    assert_eq!(write["body"]["shows"][0]["ids"]["imdb"], "tt0944947");
    assert_eq!(write["body"]["shows"][0]["seasons"][0]["number"], 1);
    assert_eq!(write["body"]["shows"][0]["seasons"][0]["episodes"][0]["number"], 1);
    task.abort();
}

pub(super) async fn call(app: &App, method: &str, path: &str, body: Value) -> Value {
    let (status, value) = request(app, "member-token-1", method, path, body).await;
    assert_eq!(status, StatusCode::OK, "{method} {path}: {value}");
    value
}

async fn season_detail(app: &App) -> Value {
    call(app, "GET", &format!("/api/meta/series/{SEASON}?provider_id=simkl"), Value::Null).await
}

fn season_episode(detail: &Value, number: u64) -> Value {
    let id = format!("{SEASON}:3:{number}");
    detail["episodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|card| card["identity"]["id"] == id)
        .unwrap_or_else(|| panic!("{id} missing: {detail}"))
        .clone()
}

pub(super) fn scoped_keys(app: &App) -> Vec<(String, String)> {
    let db = app.db.lock().unwrap();
    let mut query = db
        .prepare("SELECT record_kind,identity_id FROM engine_scoped_records WHERE profile_id=1 ORDER BY record_kind,identity_id")
        .unwrap();
    query
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
}

async fn play_season_episode(app: &App, number: u64, position: u64) {
    save_season_episode(app, number, position, 100_000, false).await;
}

async fn save_season_episode(app: &App, number: u64, position: u64, duration: u64, ended: bool) {
    let card = season_episode(&season_detail(app).await, number);
    call(
        app,
        "PUT",
        "/api/profiles/1/progress",
        json!({"ended":ended,"record":{"identity":card["identity"],"parent_identity":card["parent_identity"],"metadata_origin":card["metadata_origin"],"provider_id":card["provider_id"],"title":"Attack on Titan","poster":null,"landscape":null,"position_millis":position,"duration_millis":duration,"updated_at_millis":0,"completed_at_millis":null,"presentation":card}}),
    )
    .await;
}

#[tokio::test]
async fn a_season_played_from_simkl_stays_one_series_with_its_show() {
    let (app, task) = stack_with_seasons().await;
    play_season_episode(&app, 13, 40_000).await;
    crate::engine_v3::anime_show_migration::run(&app).await.unwrap();
    for (number, position) in [(13, 50_000), (14, 30_000)] {
        play_season_episode(&app, number, position).await;
        let entries = call(&app, "GET", "/api/profiles/1/continue", Value::Null).await["entries"].clone();
        assert_eq!(entries.as_array().unwrap().len(), 1, "{entries}");
        assert_eq!(entries[0]["record"]["position_millis"], position, "{entries}");
        let card = season_episode(&season_detail(&app).await, number);
        assert_eq!(card["progress"], position as f64 / 100_000.0, "{card}");
    }
    assert_eq!(
        scoped_keys(&app),
        [13, 14].map(|number| ("playback".to_owned(), format!("{SHOW}:3:{number}")))
    );
    task.abort();
}

#[tokio::test]
async fn a_season_episode_that_ended_without_a_length_is_exported() {
    let (app, task, writes) = tracked_seasons().await;
    save_season_episode(&app, 13, 42_125, 0, false).await;
    assert_eq!(app.simkl.tracking.pending_count(), 0);
    assert!(writes.lock().unwrap().is_empty());
    save_season_episode(&app, 13, 42_125, 0, true).await;
    receipt(&app, &format!("{SEASON}:3:13"), "done").await;
    let history = writes.lock().unwrap().clone();
    assert_eq!(history.len(), 1, "{history:?}");
    assert_eq!(history[0]["body"]["shows"][0]["seasons"][0]["number"], 3);
    assert_eq!(history[0]["body"]["shows"][0]["seasons"][0]["episodes"][0]["number"], 13);
    task.abort();
}

#[tokio::test]
async fn a_season_saved_from_simkl_is_saved_as_its_show() {
    let (app, task) = stack_with_seasons().await;
    let card = season_detail(&app).await["item"].clone();
    let saved = call(&app, "PUT", "/api/profiles/1/library", json!({"card":card})).await;
    assert_eq!(scoped_keys(&app), vec![("favorite".to_owned(), SHOW.to_owned())]);
    let identities = &saved["library_membership"]["identities"];
    assert_eq!(identities[0]["id"], SHOW, "{saved}");
    play_season_episode(&app, 13, 95_000).await;
    let library = call(&app, "GET", "/api/profiles/1/library", Value::Null).await;
    assert_eq!(library["cards"].as_array().unwrap().len(), 1, "{library}");
    assert_eq!(library["statistics"][0]["watched_episode_count"], 1, "{library}");
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("metadata_origin", &card["metadata_origin"].to_string())
        .append_pair("card", &card.to_string())
        .finish();
    let removed = call(&app, "DELETE", &format!("/api/profiles/1/library/series/{SEASON}?{query}"), Value::Null).await;
    assert_eq!(removed["library_membership"]["identities"], json!([]), "{removed}");
    task.abort();
}
