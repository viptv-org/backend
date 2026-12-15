use crate::{auth_integration_tests::fixture, test_support::request, *};
use std::sync::atomic::{AtomicUsize, Ordering};

const TOKEN: &str = "member-token-1";

struct MockServers {
    addon_url: String,
    addon_hits: Arc<AtomicUsize>,
    provider_url: String,
    provider_hits: Arc<AtomicUsize>,
    other_provider_url: String,
    other_provider_hits: Arc<AtomicUsize>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Drop for MockServers {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

async fn spawn_mocks() -> MockServers {
    let addon_hits = Arc::new(AtomicUsize::new(0));
    let addon_hits_meta = addon_hits.clone();
    let addon_hits_stream = addon_hits.clone();
    let addon_routes = Router::new()
        .route(
            "/addon/manifest.json",
            get(|| async {
                axum::Json(json!({
                    "id": "fixture.addon",
                    "name": "Sibling Addon",
                    "version": "1.0.0",
                    "resources": ["meta", "stream"],
                    "types": ["movie", "series"],
                    "idPrefixes": ["tt", "iptv"],
                    "catalogs": []
                }))
            }),
        )
        .route(
            "/addon/meta/:kind/:id",
            get(move |Path((kind, id)): Path<(String, String)>| {
                let hits = addon_hits_meta.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    let id = id.trim_end_matches(".json").to_owned();
                    axum::Json(json!({
                        "meta": {
                            "id": id,
                            "type": kind,
                            "name": "Cinemeta Title",
                            "releaseInfo": "2019",
                            "description": "Enriched overview."
                        }
                    }))
                }
            }),
        )
        .route(
            "/addon/stream/:kind/:id",
            get(move || {
                let hits = addon_hits_stream.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    axum::Json(json!({
                        "streams": [{"url": "https://addon.invalid/stream.mp4", "title": "Addon 1080p"}]
                    }))
                }
            }),
        );
    let addon_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addon_addr = addon_listener.local_addr().unwrap();
    let addon_task = crate::test_support::spawn(async move {
        axum::serve(addon_listener, addon_routes).await.unwrap();
    });

    let provider_hits = Arc::new(AtomicUsize::new(0));
    let provider_hits_api = provider_hits.clone();
    let provider_routes = Router::new()
        .route(
            "/player_api.php",
            get(move |Query(params): Query<HashMap<String, String>>| {
                let hits = provider_hits_api.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    match params.get("action").map(String::as_str) {
                        Some("get_series_info") => axum::Json(json!({
                            "info": {
                                "name": "Hidden Valley",
                                "plot": "Two towns, one river.",
                                "cover": "https://img.example/valley.jpg"
                            },
                            "episodes": {
                                "1": [
                                    {
                                        "id": "9001",
                                        "episode_num": 1,
                                        "title": "Arrival",
                                        "season": 1,
                                        "container_extension": "mkv",
                                        "info": {"plot": "They arrive.", "duration_secs": 2700}
                                    },
                                    {
                                        "id": "9002",
                                        "episode_num": 2,
                                        "title": "Flood",
                                        "season": 1,
                                        "container_extension": "mp4",
                                        "info": {"plot": "Waters rise.", "duration_secs": 2700}
                                    }
                                ],
                                "2": [
                                    {
                                        "id": "9101",
                                        "episode_num": 1,
                                        "title": "Return",
                                        "season": 2,
                                        "info": {}
                                    }
                                ]
                            }
                        })),
                        Some("get_vod_info") => axum::Json(json!({
                            "info": {
                                "name": "Hidden Harbor",
                                "plot": "A quiet port."
                            }
                        })),
                        _ => axum::Json(json!({})),
                    }
                }
            }),
        )
        .route(
            "/movie/:user/:pass/:file",
            get(|| async { ([("content-type", "video/mp4")], b"\x00\x00\x00\x18ftypmp42".to_vec()) }),
        )
        .route(
            "/series/:user/:pass/:file",
            get(|| async { ([("content-type", "video/x-matroska")], b"\x1a\x45\xdf\xa3".to_vec()) }),
        );
    let provider_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider_addr = provider_listener.local_addr().unwrap();
    let provider_task = crate::test_support::spawn(async move {
        axum::serve(provider_listener, provider_routes).await.unwrap();
    });

    let other_provider_hits = Arc::new(AtomicUsize::new(0));
    let other_hits_api = other_provider_hits.clone();
    let other_routes = Router::new().route(
        "/player_api.php",
        get(move || {
            let hits = other_hits_api.clone();
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                axum::Json(json!({"info": {}, "episodes": {}}))
            }
        }),
    );
    let other_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let other_addr = other_listener.local_addr().unwrap();
    let other_task = crate::test_support::spawn(async move {
        axum::serve(other_listener, other_routes).await.unwrap();
    });

    MockServers {
        addon_url: format!("http://{addon_addr}/addon/manifest.json"),
        addon_hits,
        provider_url: format!("http://{provider_addr}"),
        provider_hits,
        other_provider_url: format!("http://{other_addr}"),
        other_provider_hits,
        tasks: vec![addon_task, provider_task, other_task],
    }
}

fn seed(app: &mut App, mocks: &MockServers) {
    app.addons.allow_test_loopback = true;
    app.providers.allow_test_loopback = true;
    {
        let db = app.db.lock().unwrap();
        db.execute(
            "INSERT INTO addons(id,name,manifest_url,manifest,account_id,enabled) VALUES(301,'Sibling Addon',?1,?2,1,1)",
            params![
                mocks.addon_url,
                json!({
                    "id": "fixture.addon",
                    "name": "Sibling Addon",
                    "version": "1.0.0",
                    "resources": ["meta", "stream"],
                    "types": ["movie", "series"],
                    "idPrefixes": ["tt", "iptv"],
                    "catalogs": []
                })
                .to_string()
            ],
        )
        .unwrap();
        db.execute(
            "INSERT INTO providers(id,name,url,username,password,enabled,max_connections,enable_live,enable_movies,enable_series,filter_adult)
             VALUES(10,'Harbor TV',?1,'secret-user-10','secret-pass-10',1,1,0,1,1,1)",
            params![mocks.provider_url],
        )
        .unwrap();
        db.execute("INSERT INTO provider_ownership VALUES(10,1)", []).unwrap();
        db.execute(
            "INSERT INTO providers(id,name,url,username,password,enabled,max_connections,enable_live,enable_movies,enable_series,filter_adult)
             VALUES(11,'Foreign TV','http://foreign.invalid','foreign-user','foreign-pass',1,2,0,1,1,1)",
            [],
        )
        .unwrap();
        db.execute("INSERT INTO provider_ownership VALUES(11,2)", []).unwrap();
        db.execute(
            "INSERT INTO providers(id,name,url,username,password,enabled,max_connections,enable_live,enable_movies,enable_series,filter_adult)
             VALUES(12,'Sibling IPTV',?1,'other-user','other-pass',1,2,0,1,1,1)",
            params![mocks.other_provider_url],
        )
        .unwrap();
        db.execute("INSERT INTO provider_ownership VALUES(12,1)", []).unwrap();
        db.execute_batch(
            "INSERT INTO provider_vod_categories_v2(provider_id,kind,id,name,is_adult,ordinal) VALUES
                (10,'movie','drama','Drama',0,0),(10,'movie','xxx','Late night',1,1),(10,'series','regional','Regional',0,0);
            INSERT INTO provider_vod(id,provider_id,stream_id,kind,name,normalized,year,imdb_id,extension,poster,category_id,is_adult,details) VALUES
                ('iptv:10:movie:1',10,'4242','movie','Hidden Harbor','hidden harbor',2019,NULL,'mkv','https://img.example/harbor.jpg','drama',0,'{\"plot\":\"A quiet port.\"}'),
                ('iptv:10:movie:2',10,'4243','movie','Hidden Desire','hidden desire',2020,NULL,'mkv',NULL,'drama',1,'{}'),
                ('iptv:10:movie:3',10,'4244','movie','Hidden Night','hidden night',2021,NULL,'mkv',NULL,'xxx',0,'{}'),
                ('iptv:10:movie:4',10,'4245','movie','Matched Harbor','matched harbor',2019,'tt0111161','mp4','https://img.example/matched.jpg','drama',0,'{}'),
                ('iptv:10:series:77',10,'77','series','Hidden Valley','hidden valley',2018,NULL,'',NULL,'regional',0,'{}'),
                ('iptv:11:movie:1',11,'8888','movie','Foreign Harbor','foreign harbor',2019,NULL,'mkv',NULL,NULL,0,'{}'),
                ('iptv:12:movie:1',12,'9999','movie','Hidden Harbor','hidden harbor',2019,'tt0111161','mp4',NULL,NULL,0,'{}'),
                ('iptv:12:series:77',12,'77','series','Hidden Valley','hidden valley',2018,NULL,'',NULL,NULL,0,'{}');",
        )
        .unwrap();
    }
    crate::test_support::encrypt_fixture_sources(app);
}

async fn set_source_selection(app: &App, mode: &str) {
    let (status, current) = request(app, TOKEN, "GET", "/api/profiles/1/preferences", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{current}");
    let mut prefs = current["preferences"].clone();
    prefs["source_selection"] = json!(mode);
    let (status, updated) = request(
        app,
        TOKEN,
        "PUT",
        "/api/profiles/1/preferences",
        json!({"revision": current["revision"], "preferences": prefs}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
}

#[tokio::test]
async fn direct_movie_resolution_uses_exact_stream_and_extension_with_zero_addon_fanout() {
    let mocks = spawn_mocks().await;
    let mut app = fixture();
    seed(&mut app, &mocks);
    set_source_selection(&app, "ask").await;

    let (status, search) = request(&app, TOKEN, "GET", "/api/search?query=hidden", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{search}");
    let movie_card = search["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "iptv:10:movie")
        .unwrap()["cards"][0]
        .clone();
    assert_eq!(movie_card["direct_play"], true);

    let (status, discover) = request(
        &app,
        TOKEN,
        "GET",
        "/api/discover?type=movie&catalog=iptv:10:movie",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{discover}");
    assert!(discover["cards"]
        .as_array()
        .unwrap()
        .iter()
        .all(|card| card["direct_play"] == true));

    let (status, action) = request(
        &app,
        TOKEN,
        "POST",
        "/api/profiles/1/viewing-action",
        json!({"card": movie_card}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{action}");
    assert_eq!(action["direct_play"], true);
    assert_eq!(action["card"]["direct_play"], true);
    assert_eq!(action["source_selection"], "best");
    assert_eq!(action["label"], "Play");
    assert_eq!(mocks.addon_hits.load(Ordering::SeqCst), 0);

    mocks.provider_hits.store(0, Ordering::SeqCst);
    mocks.other_provider_hits.store(0, Ordering::SeqCst);
    let (status, started) = request(
        &app,
        TOKEN,
        "POST",
        "/api/streams",
        json!({
            "type": "movie",
            "id": "iptv:10:movie:1",
            "metadata_origin": movie_card["metadata_origin"],
            "card": action["card"]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{started}");
    assert_eq!(started["done"], true);
    assert_eq!(started["direct_play"], true);
    let streams = started["streams"].as_array().unwrap();
    assert_eq!(streams.len(), 1);
    let stream_id = streams[0]["id"].as_str().unwrap().to_owned();
    assert_eq!(streams[0]["source"], "iptv:10");
    assert!(!started.to_string().contains("secret-user-10"));
    assert!(!started.to_string().contains("secret-pass-10"));
    assert!(!started.to_string().contains(&mocks.provider_url));
    assert_eq!(mocks.addon_hits.load(Ordering::SeqCst), 0);
    assert_eq!(mocks.provider_hits.load(Ordering::SeqCst), 0);
    assert_eq!(mocks.other_provider_hits.load(Ordering::SeqCst), 0);

    let grant_url = {
        let grants = app.streams.lock().unwrap();
        let entry = grants.get(&stream_id).expect("registered stream grant");
        assert_eq!(entry.provider_id, Some(10));
        assert_eq!(entry.producer, "iptv:10");
        entry.url.clone()
    };
    assert_eq!(
        grant_url,
        format!("{}/movie/secret-user-10/secret-pass-10/4242.mkv", mocks.provider_url)
    );

    let job_id = started["id"].as_str().unwrap();
    let (status, polled) = request(
        &app,
        TOKEN,
        "GET",
        &format!("/api/streams/{job_id}?after=0&wait_ms=100"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{polled}");
    assert_eq!(polled["done"], true);
    assert_eq!(polled["events"].as_array().unwrap().len(), 1);
    assert_eq!(polled["events"][0]["streams"][0]["id"], stream_id);

    let (status, ranked) = request(
        &app,
        TOKEN,
        "POST",
        "/api/profiles/1/source-ranking",
        json!({"ids": [stream_id]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{ranked}");
    assert_eq!(ranked["best_match_id"], stream_id);
}

#[tokio::test]
async fn direct_series_episode_resolution_uses_exact_episode_stream_and_extension_with_zero_addon_fanout() {
    let mocks = spawn_mocks().await;
    let mut app = fixture();
    seed(&mut app, &mocks);
    set_source_selection(&app, "ask").await;

    let (status, detail) = request(
        &app,
        TOKEN,
        "GET",
        "/api/meta/series/iptv:10:series:77",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["item"]["direct_play"], true);
    let episodes = detail["episodes"].as_array().unwrap();
    assert_eq!(episodes.len(), 3);
    assert!(episodes.iter().all(|ep| ep["direct_play"] == true));
    assert_eq!(mocks.addon_hits.load(Ordering::SeqCst), 0);

    let (status, action) = request(
        &app,
        TOKEN,
        "POST",
        "/api/profiles/1/viewing-action",
        json!({"card": detail["item"]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{action}");
    assert_eq!(action["direct_play"], true);
    assert_eq!(action["source_selection"], "best");
    assert_eq!(action["label"], "Play S1 E1");
    assert_eq!(action["card"]["identity"]["id"], "iptv:10:series:77:1:1");
    assert_eq!(action["card"]["direct_play"], true);
    assert!(action["card"]["identity"]["ids"]
        .as_array()
        .unwrap()
        .contains(&json!({"namespace": "xtream_episode", "value": "9001"})));
    assert_eq!(mocks.addon_hits.load(Ordering::SeqCst), 0);

    for (episode_card, expected_suffix) in [
        (&episodes[1], "/series/secret-user-10/secret-pass-10/9002.mp4"),
        (&episodes[2], "/series/secret-user-10/secret-pass-10/9101.ts"),
    ] {
        let (status, started) = request(
            &app,
            TOKEN,
            "POST",
            "/api/streams",
            json!({
                "type": "series",
                "id": episode_card["identity"]["id"],
                "series_id": "iptv:10:series:77",
                "season": episode_card["identity"]["episode"]["season"],
                "episode": episode_card["identity"]["episode"]["episode"],
                "metadata_origin": episode_card["metadata_origin"],
                "card": episode_card
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{started}");
        assert_eq!(started["done"], true);
        assert_eq!(started["direct_play"], true);
        let stream_id = started["streams"][0]["id"].as_str().unwrap();
        let url = app.streams.lock().unwrap().get(stream_id).unwrap().url.clone();
        assert_eq!(url, format!("{}{expected_suffix}", mocks.provider_url));
        assert!(!started.to_string().contains("secret-pass-10"));
    }
    assert_eq!(mocks.addon_hits.load(Ordering::SeqCst), 0);
    assert_eq!(mocks.other_provider_hits.load(Ordering::SeqCst), 0);

    let mut forged = episodes[0].clone();
    forged["identity"]["ids"] = json!([{"namespace": "xtream_episode", "value": "9999"}]);
    let (status, _) = request(
        &app,
        TOKEN,
        "POST",
        "/api/streams",
        json!({
            "type": "series",
            "id": forged["identity"]["id"],
            "series_id": "iptv:10:series:77",
            "season": 1,
            "episode": 1,
            "metadata_origin": forged["metadata_origin"],
            "card": forged
        }),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _) = request(
        &app,
        TOKEN,
        "POST",
        "/api/streams",
        json!({"type": "series", "id": "iptv:10:series:77:9:99", "series_id": "iptv:10:series:77", "season": 9, "episode": 99}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, missing_ep) = request(
        &app,
        TOKEN,
        "POST",
        "/api/streams",
        json!({"type": "series", "id": "iptv:10:series:77"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{missing_ep}");
    assert_eq!(missing_ep["error_code"], "invalid_episode_selection");
}

#[tokio::test]
async fn unmatched_iptv_movie_and_series_persist_progress_continue_watching_and_history() {
    let mocks = spawn_mocks().await;
    let mut app = fixture();
    seed(&mut app, &mocks);
    set_source_selection(&app, "ask").await;

    let (_, movie_detail) = request(&app, TOKEN, "GET", "/api/meta/movie/iptv:10:movie:1", Value::Null).await;
    let movie = movie_detail["item"].clone();
    let (status, saved) = request(
        &app,
        TOKEN,
        "PUT",
        "/api/profiles/1/progress",
        json!({
            "record": {
                "identity": movie["identity"],
                "parent_identity": null,
                "metadata_origin": movie["metadata_origin"],
                "provider_id": movie["provider_id"],
                "title": movie["title"],
                "poster": movie["poster"],
                "landscape": movie["landscape"],
                "presentation": movie,
                "position_millis": 120_000,
                "duration_millis": 3_600_000,
                "updated_at_millis": 1_700_000_000_000u64,
                "completed_at_millis": null
            },
            "ended": false
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");

    let (status, cont) = request(&app, TOKEN, "GET", "/api/profiles/1/continue", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{cont}");
    let entry = cont["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["card"]["identity"]["id"] == "iptv:10:movie:1")
        .expect("movie in continue watching");
    assert_eq!(entry["status"], "Resume");
    assert_eq!(entry["record"]["position_millis"], 120_000);
    assert_eq!(entry["card"]["direct_play"], true);

    let (status, history) = request(&app, TOKEN, "GET", "/api/profiles/1/history", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{history}");
    let hist_entry = history
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["card"]["identity"]["id"] == "iptv:10:movie:1")
        .expect("movie in history");
    assert_eq!(hist_entry["card"]["direct_play"], true);
    assert_eq!(hist_entry["position"], 120.0);

    let (status, resume) = request(&app, TOKEN, "POST", "/api/resume", json!({"card": movie})).await;
    assert_eq!(status, StatusCode::OK, "{resume}");
    assert_eq!(resume["position_seconds"], 120.0);
    assert_eq!(resume["reason"], "found");

    let (status, action) = request(
        &app,
        TOKEN,
        "POST",
        "/api/profiles/1/viewing-action",
        json!({"card": movie}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{action}");
    assert_eq!(action["resume"], true);
    assert_eq!(action["resume_position_millis"], 120_000);
    assert_eq!(action["label"], "Resume at 2:00");
    assert_eq!(action["direct_play"], true);
    assert_eq!(action["source_selection"], "best");

    let (_, series_detail) = request(&app, TOKEN, "GET", "/api/meta/series/iptv:10:series:77", Value::Null).await;
    let series = series_detail["item"].clone();
    let ep1 = series_detail["episodes"][0].clone();
    let (status, saved) = request(
        &app,
        TOKEN,
        "PUT",
        "/api/profiles/1/progress",
        json!({
            "record": {
                "identity": ep1["identity"],
                "parent_identity": ep1["parent_identity"],
                "metadata_origin": ep1["metadata_origin"],
                "provider_id": ep1["provider_id"],
                "title": ep1["title"],
                "poster": ep1["poster"],
                "landscape": ep1["landscape"],
                "presentation": ep1,
                "position_millis": 300_000,
                "duration_millis": 2_700_000,
                "updated_at_millis": 1_700_000_100_000u64,
                "completed_at_millis": null
            },
            "parent_identity": ep1["parent_identity"],
            "ended": false
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");

    let (status, action) = request(
        &app,
        TOKEN,
        "POST",
        "/api/profiles/1/viewing-action",
        json!({"card": series}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{action}");
    assert_eq!(action["card"]["identity"]["id"], "iptv:10:series:77:1:1");
    assert_eq!(action["resume"], true);
    assert_eq!(action["resume_position_millis"], 300_000);
    assert_eq!(action["label"], "Resume at 5:00");
    assert_eq!(action["direct_play"], true);
    assert_eq!(action["source_selection"], "best");

    let (status, _) = request(
        &app,
        TOKEN,
        "PUT",
        "/api/profiles/1/progress",
        json!({
            "record": {
                "identity": ep1["identity"],
                "parent_identity": ep1["parent_identity"],
                "metadata_origin": ep1["metadata_origin"],
                "provider_id": ep1["provider_id"],
                "title": ep1["title"],
                "poster": ep1["poster"],
                "landscape": ep1["landscape"],
                "presentation": ep1,
                "position_millis": 2_700_000,
                "duration_millis": 2_700_000,
                "updated_at_millis": 1_700_000_200_000u64,
                "completed_at_millis": null
            },
            "parent_identity": ep1["parent_identity"],
            "ended": true
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    mocks.addon_hits.store(0, Ordering::SeqCst);
    let (status, next) = request(
        &app,
        TOKEN,
        "POST",
        "/api/profiles/1/continue/next",
        json!({
            "identity": ep1["identity"],
            "parent_identity": ep1["parent_identity"],
            "metadata_origin": ep1["metadata_origin"],
            "card": ep1
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{next}");
    assert_eq!(next["status"], "Next");
    assert_eq!(next["item"]["identity"]["id"], "iptv:10:series:77:1:2");
    assert_eq!(next["item"]["direct_play"], true);
    assert!(next["item"]["identity"]["ids"]
        .as_array()
        .unwrap()
        .contains(&json!({"namespace": "xtream_episode", "value": "9002"})));
    assert_eq!(mocks.addon_hits.load(Ordering::SeqCst), 0);

    let (status, action) = request(
        &app,
        TOKEN,
        "POST",
        "/api/profiles/1/viewing-action",
        json!({"card": series}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{action}");
    assert_eq!(action["card"]["identity"]["id"], "iptv:10:series:77:1:2");
    assert_eq!(action["label"], "Play S1 E2");
    assert_eq!(action["resume"], false);
    assert_eq!(action["direct_play"], true);
    assert_eq!(action["source_selection"], "best");
}

#[tokio::test]
async fn matched_iptv_movie_shares_progress_with_imdb_while_skipping_addon_streams() {
    let mocks = spawn_mocks().await;
    let mut app = fixture();
    seed(&mut app, &mocks);
    set_source_selection(&app, "ask").await;

    let (_, stremio_detail) = request(&app, TOKEN, "GET", "/api/meta/movie/tt0111161", Value::Null).await;
    let stremio_card = stremio_detail["item"].clone();
    assert!(stremio_card.get("direct_play").is_none());

    let (status, _) = request(
        &app,
        TOKEN,
        "PUT",
        "/api/profiles/1/progress",
        json!({
            "record": {
                "identity": stremio_card["identity"],
                "parent_identity": null,
                "metadata_origin": stremio_card["metadata_origin"],
                "provider_id": stremio_card["provider_id"],
                "title": stremio_card["title"],
                "poster": stremio_card["poster"],
                "landscape": stremio_card["landscape"],
                "presentation": stremio_card,
                "position_millis": 480_000,
                "duration_millis": 3_600_000,
                "updated_at_millis": 1_700_000_000_000u64,
                "completed_at_millis": null
            },
            "ended": false
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    mocks.addon_hits.store(0, Ordering::SeqCst);
    let (status, iptv_action) = request(
        &app,
        TOKEN,
        "POST",
        "/api/profiles/1/viewing-action",
        json!({
            "card": {
                "identity": {"kind": "movie", "id": "iptv:10:movie:4", "ids": [{"namespace": "imdb", "value": "tt0111161"}]},
                "provider_id": "iptv:10",
                "metadata_origin": {"provider_id": "iptv", "connection_id": "iptv:10", "incarnation": null},
                "title": "Matched Harbor",
                "badges": []
            }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{iptv_action}");
    assert_eq!(iptv_action["card"]["identity"]["id"], "iptv:10:movie:4");
    assert_eq!(iptv_action["card"]["direct_play"], true);
    assert_eq!(iptv_action["direct_play"], true);
    assert_eq!(iptv_action["source_selection"], "best");
    assert_eq!(iptv_action["resume"], true);
    assert_eq!(iptv_action["resume_position_millis"], 480_000);
    assert_eq!(iptv_action["label"], "Resume at 8:00");
    assert_eq!(mocks.addon_hits.load(Ordering::SeqCst), 0);

    let (status, started) = request(
        &app,
        TOKEN,
        "POST",
        "/api/streams",
        json!({
            "type": "movie",
            "id": "iptv:10:movie:4",
            "metadata_origin": iptv_action["card"]["metadata_origin"],
            "card": iptv_action["card"]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{started}");
    let stream_id = started["streams"][0]["id"].as_str().unwrap();
    assert_eq!(
        app.streams.lock().unwrap().get(stream_id).unwrap().url,
        format!("{}/movie/secret-user-10/secret-pass-10/4245.mp4", mocks.provider_url)
    );
    assert_eq!(mocks.addon_hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn authorization_adult_disabled_kids_and_connection_limit_boundaries_fail_closed() {
    let mocks = spawn_mocks().await;
    let mut app = fixture();
    seed(&mut app, &mocks);

    let (status, _) = request(
        &app,
        TOKEN,
        "POST",
        "/api/streams",
        json!({"type": "movie", "id": "iptv:11:movie:1"}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "cross-account provider must fail closed");

    let (status, _) = request(
        &app,
        TOKEN,
        "POST",
        "/api/streams",
        json!({"type": "movie", "id": "iptv:10:movie:2"}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "adult item must fail closed");

    let (status, _) = request(
        &app,
        TOKEN,
        "POST",
        "/api/streams",
        json!({"type": "movie", "id": "iptv:10:movie:3"}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "adult category item must fail closed");

    let (status, _) = request(
        &app,
        TOKEN,
        "POST",
        "/api/streams",
        json!({"type": "movie", "id": "iptv:10:movie:9999"}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "missing stream must fail closed");

    for bad_body in [
        json!({"type": "movie", "id": "iptv:10:movie:1", "only_addons": true}),
        json!({"type": "movie", "id": "iptv:10:movie:1", "only_provider_id": 12}),
        json!({"type": "movie", "id": "tt0111161", "metadata_origin": {"provider_id": "iptv", "connection_id": "iptv:10", "incarnation": null}}),
    ] {
        let (status, _) = request(&app, TOKEN, "POST", "/api/streams", bad_body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    let (status, started) = request(
        &app,
        TOKEN,
        "POST",
        "/api/streams",
        json!({"type": "movie", "id": "iptv:10:movie:1"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{started}");
    let stream_id = started["streams"][0]["id"].as_str().unwrap().to_owned();
    let permit = app.providers.acquire_playback_for_kind(10, "movie").await.unwrap();
    let (status, playback) = request(
        &app,
        TOKEN,
        "POST",
        "/api/playback",
        json!({
            "request_id": "iptv-direct-limit-1",
            "stream_id": stream_id,
            "client": {
                "platform": "android",
                "can_play_direct": true,
                "max_width": 3840,
                "max_height": 2160,
                "video_codecs": ["h264"],
                "audio_codecs": ["aac"]
            }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{playback}");
    let pid = playback["id"].as_str().unwrap().to_owned();
    let mut final_state = Value::Null;
    for _ in 0..40 {
        let (_, state) = request(&app, TOKEN, "GET", &format!("/api/playback/{pid}"), Value::Null).await;
        if state["status"] != "starting" {
            final_state = state;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    drop(permit);
    assert_eq!(final_state["status"], "failed", "{final_state}");
    assert_eq!(final_state["error_code"], "provider_connection_limit");

    app.db
        .lock()
        .unwrap()
        .execute("UPDATE providers SET enabled=0 WHERE id=10", [])
        .unwrap();
    let (status, _) = request(
        &app,
        TOKEN,
        "POST",
        "/api/streams",
        json!({"type": "movie", "id": "iptv:10:movie:1"}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "disabled provider must fail closed");
    app.db
        .lock()
        .unwrap()
        .execute("UPDATE providers SET enabled=1 WHERE id=10", [])
        .unwrap();

    app.db
        .lock()
        .unwrap()
        .execute("UPDATE providers SET filter_adult=0 WHERE id=10", [])
        .unwrap();
    let (status, adult_allowed) = request(
        &app,
        TOKEN,
        "POST",
        "/api/streams",
        json!({"type": "movie", "id": "iptv:10:movie:2"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "adult item allowed when filter_adult=0: {adult_allowed}");
    app.db
        .lock()
        .unwrap()
        .execute("UPDATE providers SET filter_adult=1, enable_movies=0 WHERE id=10", [])
        .unwrap();
    let (status, _) = request(
        &app,
        TOKEN,
        "POST",
        "/api/streams",
        json!({"type": "movie", "id": "iptv:10:movie:1"}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "movie scope disabled must fail closed");
    app.db
        .lock()
        .unwrap()
        .execute("UPDATE providers SET enable_movies=1 WHERE id=10", [])
        .unwrap();

    let (_, movie_detail) = request(&app, TOKEN, "GET", "/api/meta/movie/iptv:10:movie:1", Value::Null).await;
    let movie = movie_detail["item"].clone();
    let (status, _) = request(
        &app,
        TOKEN,
        "PUT",
        "/api/profiles/1/progress",
        json!({
            "record": {
                "identity": movie["identity"],
                "parent_identity": null,
                "metadata_origin": movie["metadata_origin"],
                "provider_id": movie["provider_id"],
                "title": movie["title"],
                "poster": movie["poster"],
                "landscape": movie["landscape"],
                "presentation": movie,
                "position_millis": 120_000,
                "duration_millis": 3_600_000,
                "updated_at_millis": 1_700_000_000_000u64,
                "completed_at_millis": null
            },
            "ended": false
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    app.db
        .lock()
        .unwrap()
        .execute("INSERT INTO kids_profiles(profile_id,enabled) VALUES(1,1)", [])
        .unwrap();
    let (status, _) = request(
        &app,
        TOKEN,
        "POST",
        "/api/streams",
        json!({"type": "movie", "id": "iptv:10:movie:1"}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "kids profile must fail closed");
    let (status, _) = request(
        &app,
        TOKEN,
        "POST",
        "/api/profiles/1/viewing-action",
        json!({
            "card": {
                "identity": {"kind": "movie", "id": "iptv:10:movie:1", "ids": []},
                "provider_id": "iptv:10",
                "metadata_origin": {"provider_id": "iptv", "connection_id": "iptv:10", "incarnation": null},
                "title": "Hidden Harbor",
                "badges": []
            }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "kids viewing-action must fail closed");
    let (status, cont) = request(&app, TOKEN, "GET", "/api/profiles/1/continue", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{cont}");
    assert!(cont["entries"].as_array().unwrap().is_empty(), "kids continue must hide IPTV items: {cont}");
    let (status, history) = request(&app, TOKEN, "GET", "/api/profiles/1/history", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{history}");
    assert!(history.as_array().unwrap().is_empty(), "kids history must hide IPTV items: {history}");
}

#[tokio::test]
async fn stremio_titles_keep_multi_addon_and_iptv_source_discovery_unchanged() {
    let mocks = spawn_mocks().await;
    let mut app = fixture();
    seed(&mut app, &mocks);
    set_source_selection(&app, "ask").await;

    let (status, action) = request(
        &app,
        TOKEN,
        "POST",
        "/api/profiles/1/viewing-action",
        json!({
            "card": {
                "identity": {"kind": "movie", "id": "tt0111161", "ids": [{"namespace": "imdb", "value": "tt0111161"}]},
                "provider_id": "stremio",
                "title": "Cinemeta Title",
                "badges": []
            }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{action}");
    assert!(action.get("direct_play").is_none());
    assert!(action["card"].get("direct_play").is_none());
    assert_eq!(action["source_selection"], "ask");

    mocks.addon_hits.store(0, Ordering::SeqCst);
    let (status, started) = request(
        &app,
        TOKEN,
        "POST",
        "/api/streams",
        json!({
            "type": "movie",
            "id": "tt0111161",
            "imdb_id": "tt0111161",
            "name": "Matched Harbor",
            "year": 2019
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{started}");
    assert!(started.get("direct_play").is_none());
    let jid = started["id"].as_str().unwrap();
    let mut all_sources = Vec::new();
    let mut after = 0;
    for _ in 0..40 {
        let (_, page) = request(
            &app,
            TOKEN,
            "GET",
            &format!("/api/streams/{jid}?after={after}&wait_ms=250"),
            Value::Null,
        )
        .await;
        let events = page["events"].as_array().unwrap();
        after += events.len();
        for event in events {
            for stream in event["streams"].as_array().into_iter().flatten() {
                all_sources.push(stream["source"].as_str().unwrap_or_default().to_owned());
            }
        }
        if page["done"] == true {
            break;
        }
    }
    assert!(mocks.addon_hits.load(Ordering::SeqCst) >= 1, "Stremio addon must still be queried");
    assert!(all_sources.iter().any(|s| s == "addon:301"), "addon stream missing: {all_sources:?}");
    assert!(all_sources.iter().any(|s| s == "iptv:10"), "auto-matched IPTV stream missing: {all_sources:?}");
}
