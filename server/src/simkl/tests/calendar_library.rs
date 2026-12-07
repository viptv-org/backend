use super::*;
use axum::response::IntoResponse;

const DAY: u64 = 86_400_000;

fn now() -> u64 {
    util::now_millis() as u64
}
fn iso(millis: u64) -> String {
    chrono::DateTime::from_timestamp_millis(millis as i64)
        .unwrap()
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}
fn day(millis: u64) -> String {
    iso(millis)[..10].to_owned()
}

struct Served {
    calls: Arc<AtomicUsize>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}
impl Drop for Served {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

async fn addon(app: &mut App, episodes: Vec<(u32, u32, u64)>) -> Served {
    app.addons.allow_test_loopback = true;
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let routes = Router::new().route(
        "/meta/series/:file",
        get(move |Path(file): Path<String>| {
            let id = file.trim_end_matches(".json").to_owned();
            let missing = id.starts_with("tt9");
            let videos = episodes
                .iter()
                .map(|(season, number, at)| json!({"id":format!("{id}:{season}:{number}"),"title":format!("Chapter {number}"),"season":season,"episode":number,"released":iso(*at)}))
                .collect::<Vec<_>>();
            counted.fetch_add(1, Ordering::SeqCst);
            async move {
                if missing {
                    return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                }
                axum::Json(json!({"meta":{"id":id,"type":"series","name":"Fixture Show","poster":"https://img.invalid/poster.jpg","videos":videos}})).into_response()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = crate::test_support::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    app.db.lock().unwrap().execute("INSERT INTO addons(id,name,manifest_url,manifest,account_id) VALUES(1,'Metadata',?1,?2,1)",params![format!("http://{address}/manifest.json"),json!({"id":"metadata","name":"Metadata","version":"1","resources":["meta"],"types":["series"]}).to_string()]).unwrap();
    crate::test_support::encrypt_fixture_sources(app);
    Served {
        calls,
        tasks: vec![task],
    }
}

fn save_series(app: &App, id: &str) {
    app.db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO favorites(profile_id,type,id,name,poster) VALUES(1,'series',?1,'Fixture Show',NULL)",
            [id],
        )
        .unwrap();
}

async fn calendar(app: &App, query: &str) -> (StatusCode, Value) {
    request(
        app,
        "member-token-1",
        "GET",
        &format!("/api/calendar{query}"),
        json!({}),
    )
    .await
}
async fn navigation(app: &App) -> Vec<String> {
    let (status, body) = request(app, "member-token-1", "GET", "/api/bootstrap", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["navigation"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["id"].as_str().unwrap().to_owned())
        .collect()
}
fn coordinates(page: &Value) -> Vec<(u64, u64)> {
    page["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| (e["season"].as_u64().unwrap(), e["episode"].as_u64().unwrap()))
        .collect()
}

#[tokio::test]
async fn a_library_only_profile_gets_its_series_episodes_without_simkl() {
    let mut app = fixture();
    let t = now();
    let _served = addon(
        &mut app,
        vec![(1, 1, t - 10 * DAY), (1, 2, t - DAY), (1, 3, t + 2 * DAY), (1, 4, t + 20 * DAY)],
    )
    .await;
    assert_eq!(calendar(&app, "").await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(!navigation(&app).await.contains(&"calendar".to_owned()));

    save_series(&app, "tt100");
    assert!(navigation(&app).await.contains(&"calendar".to_owned()));
    let (_, controls) = request(&app, "member-token-1", "GET", "/api/discovery-controls", json!({})).await;
    assert_eq!(controls["calendar"]["availability"], "Available");
    let (status, page) = calendar(&app, "").await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["sources"], json!(["library"]));
    assert_eq!(coordinates(&page), vec![(1, 2), (1, 3)]);
    let entry = &page["entries"][0];
    assert_eq!(entry["source"], "library");
    assert_eq!(entry["card"]["identity"]["id"], "tt100");
    assert_eq!(entry["card"]["title"], "Fixture Show");
    assert_eq!(entry["card"]["poster"], "https://img.invalid/poster.jpg");
    assert_eq!(entry["episode_title"], "Chapter 2");
    assert_eq!(entry["date"], iso(t - DAY));
    assert_eq!(entry["episode_card"]["identity"]["id"], "tt100:1:2");
    assert_eq!(entry["episode_card"]["identity"]["episode"]["season"], 1);
    assert_eq!(entry["episode_card"]["parent_identity"]["id"], "tt100");
    assert!(page.get("refresh_after_millis").is_none());

    let (status, movies) = calendar(&app, "?type=movie").await;
    assert_eq!(status, StatusCode::OK, "{movies}");
    assert!(movies["entries"].as_array().unwrap().is_empty());

    app.db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO kids_profiles(profile_id,enabled,max_age,revision) VALUES(1,1,12,1)",
            [],
        )
        .unwrap();
    assert!(!navigation(&app).await.contains(&"calendar".to_owned()));
    assert_eq!(calendar(&app, "").await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let (_, controls) = request(&app, "member-token-1", "GET", "/api/discovery-controls", json!({})).await;
    assert_eq!(controls["calendar"]["availability"], "Unsupported");
}

#[tokio::test]
async fn a_series_without_metadata_leaves_the_others_and_no_refresh_hint() {
    let mut app = fixture();
    let t = now();
    let _served = addon(&mut app, vec![(1, 1, t)]).await;
    save_series(&app, "tt100");
    save_series(&app, "tt900");
    let (status, page) = calendar(&app, "").await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(coordinates(&page), vec![(1, 1)]);
    assert_eq!(page["entries"][0]["card"]["identity"]["id"], "tt100");
    assert!(page.get("refresh_after_millis").is_none());
}

#[tokio::test]
async fn library_calendar_windows_pages_and_caches_per_profile() {
    let mut app = fixture();
    let t = now();
    let served = addon(
        &mut app,
        vec![(1, 1, t - 10 * DAY), (1, 2, t - DAY), (1, 3, t + 2 * DAY), (1, 4, t + 20 * DAY)],
    )
    .await;
    save_series(&app, "tt100");
    let window = format!("?start={}&end={}", day(t - 10 * DAY), day(t + 20 * DAY));
    let (status, page) = calendar(&app, &window).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(coordinates(&page), vec![(1, 1), (1, 2), (1, 3), (1, 4)]);
    assert_eq!(page["complete"], true);
    let (status, second) = calendar(&app, &format!("{window}&skip=1&limit=1")).await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(coordinates(&second), vec![(1, 2)]);
    assert_eq!(second["next_cursor"], "2");
    assert_eq!(second["complete"], false);
    assert_eq!(second["entries"][0]["id"], page["entries"][1]["id"]);

    let calls = served.calls.load(Ordering::SeqCst);
    assert_eq!(calls, 1);
    app.addons.forget_responses();
    let (_, again) = calendar(&app, &window).await;
    assert_eq!(again, page);
    assert_eq!(served.calls.load(Ordering::SeqCst), calls);

    save_series(&app, "tt200");
    app.addons.forget_responses();
    let ((a, first), (b, other)) = tokio::join!(calendar(&app, &window), calendar(&app, &window));
    assert_eq!((a, b), (StatusCode::OK, StatusCode::OK));
    assert_eq!(first, other);
    assert_eq!(coordinates(&first).len(), 8);
    assert_eq!(served.calls.load(Ordering::SeqCst), calls + 2);
}

#[tokio::test]
async fn a_simkl_profile_merges_library_and_public_entries_once() {
    let t = now();
    let shared = t + DAY;
    let calendar_doc = json!({"calendar":[
        {"simkl_id":20,"date":iso(shared + 3_600_000),"episode":{"season":2,"episode":3,"title":"Public title"}},
        {"simkl_id":30,"date":iso(t + 2 * DAY),"episode":{"season":1,"episode":1,"title":"Other show"}}
    ],"metadata":{
        "20":{"title":"Shared series","ids":{"simkl_id":20,"imdb":"tt1234567"}},
        "30":{"title":"Public only","ids":{"simkl_id":30}}
    }});
    let anime_doc = json!({"calendar":[
        {"simkl_id":40,"date":iso(shared),"episode":{"season":2,"episode":3}}
    ],"metadata":{"40":{"title":"Shared anime","ids":{"simkl_id":40,"imdb":"tt1234567"}}}});
    let router = Router::new()
        .route(
            "/calendar/v2/tv.json",
            get(move || {
                let doc = calendar_doc.clone();
                async move { axum::Json(doc) }
            }),
        )
        .route(
            "/calendar/v2/anime.json",
            get(move || {
                let doc = anime_doc.clone();
                async move { axum::Json(doc) }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = crate::test_support::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut app = fixture();
    app.simkl = Arc::new(Service::fixture(&format!("http://{address}")));
    let mut served = addon(&mut app, vec![(2, 3, shared), (2, 4, t + 3 * DAY)]).await;
    served.tasks.push(task);
    select_simkl(&app).await;

    assert!(navigation(&app).await.contains(&"calendar".to_owned()));
    let (status, public) = calendar(&app, "").await;
    assert_eq!(status, StatusCode::OK, "{public}");
    assert_eq!(public["sources"], json!(["public"]));
    assert_eq!(public["entries"].as_array().unwrap().len(), 2);
    assert!(public["entries"]
        .as_array()
        .unwrap()
        .iter()
        .all(|e| e["source"] == "public" && e.get("episode_card").is_none()));

    save_series(&app, "tt1234567");
    let (status, page) = calendar(&app, "").await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["sources"], json!(["library", "public"]));
    let entries = page["entries"].as_array().unwrap();
    let summary = entries
        .iter()
        .map(|e| {
            (
                e["source"].as_str().unwrap().to_owned(),
                e["card"]["identity"]["id"].as_str().unwrap().to_owned(),
                e["episode"].as_u64().unwrap(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        summary,
        vec![
            ("library".into(), "tt1234567".into(), 3),
            ("public".into(), "simkl:tv:30".into(), 1),
            ("library".into(), "tt1234567".into(), 4),
        ]
    );
    let (status, anime) = calendar(&app, "?type=anime").await;
    assert_eq!(status, StatusCode::OK, "{anime}");
    assert!(anime["entries"].as_array().unwrap().is_empty(), "{anime}");
    assert_eq!(
        entries[1]["id"],
        public["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["card"]["identity"]["id"] == "simkl:tv:30")
            .unwrap()["id"]
    );
}
#[tokio::test]
async fn a_library_only_profile_merges_series_and_anime_in_one_request() {
    let mut app = fixture();
    let t = now();
    let _served = addon(&mut app, vec![(1, 2, t + DAY)]).await;
    save_series(&app, "tt100");
    save_series(&app, "simkl:anime:40");
    let (status, page) = calendar(&app, "?type=all").await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["sources"], json!(["library"]));
    let entries = page["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert!(entries.iter().all(|entry| entry["source"] == "library"));
    assert_eq!(coordinates(&page), vec![(1, 2), (1, 2)]);
    for (kind, query) in [("series", "?type=series"), ("anime", "?type=anime")] {
        let (status, single) = calendar(&app, query).await;
        assert_eq!(status, StatusCode::OK, "{kind}: {single}");
        let single = single["entries"].as_array().unwrap();
        assert_eq!(single.len(), 1, "{kind}: {single:?}");
        let merged = entries
            .iter()
            .find(|entry| entry["card"]["identity"]["id"] == single[0]["card"]["identity"]["id"])
            .unwrap_or_else(|| panic!("{kind} is missing from the merged page"));
        assert_eq!(merged["id"], single[0]["id"], "{kind} keeps its row id");
    }
    let (status, movies) = calendar(&app, "?type=movie").await;
    assert_eq!(status, StatusCode::OK, "{movies}");
    assert!(movies["entries"].as_array().unwrap().is_empty(), "{movies}");
}

#[tokio::test]
async fn a_merged_request_keeps_library_rows_over_public_on_every_type() {
    let t = now();
    let shared = t + DAY;
    let router = Router::new()
        .route(
            "/calendar/v2/tv.json",
            get(move || async move {
                axum::Json(json!({"calendar":[
                    {"simkl_id":20,"date":iso(shared + 3_600_000),"episode":{"season":2,"episode":3,"title":"Public title"}},
                    {"simkl_id":30,"date":iso(t + 2 * DAY),"episode":{"season":1,"episode":1,"title":"Other show"}}
                ],"metadata":{
                    "20":{"title":"Shared series","ids":{"simkl_id":20,"imdb":"tt1234567"}},
                    "30":{"title":"Public only","ids":{"simkl_id":30}}
                }}))
            }),
        )
        .route(
            "/calendar/v2/anime.json",
            get(move || async move {
                axum::Json(json!({"calendar":[
                    {"simkl_id":40,"date":iso(shared),"episode":{"season":2,"episode":3}}
                ],"metadata":{"40":{"title":"Shared anime","ids":{"simkl_id":40,"imdb":"tt1234567"}}}}))
            }),
        )
        .route(
            "/calendar/v2/movie_release.json",
            get(move || async move {
                axum::Json(json!({"calendar":[
                    {"simkl_id":50,"date":iso(t + 2 * DAY)}
                ],"metadata":{"50":{"title":"Movie premiere","ids":{"simkl_id":50,"imdb":"tt9999999"}}}}))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = crate::test_support::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut app = fixture();
    app.simkl = Arc::new(Service::fixture(&format!("http://{address}")));
    let mut served = addon(&mut app, vec![(2, 3, shared), (2, 4, t + 3 * DAY)]).await;
    served.tasks.push(task);
    select_simkl(&app).await;
    save_series(&app, "tt1234567");

    let (status, page) = calendar(&app, "?type=all").await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["sources"], json!(["library", "public"]));
    assert_eq!(page["complete"], true);
    let entries = page["entries"].as_array().unwrap();
    let summary = entries
        .iter()
        .map(|entry| {
            (
                entry["card"]["identity"]["id"].as_str().unwrap(),
                entry["season"].as_u64(),
                entry["episode"].as_u64(),
                entry["source"].as_str().unwrap(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        vec![summary[0].clone(), summary[3].clone()],
        vec![
            ("tt1234567", Some(2), Some(3), "library"),
            ("tt1234567", Some(2), Some(4), "library"),
        ],
        "{page}"
    );
    assert_eq!(summary.len(), 4, "{page}");
    assert!(summary[1..3].contains(&("simkl:tv:30", Some(1), Some(1), "public")), "{page}");
    assert!(summary[1..3].contains(&("simkl:movie:50", None, None, "public")), "{page}");
    assert_eq!(entries[0]["card"]["identity"]["id"], "tt1234567");
    assert_eq!(entries[3]["card"]["identity"]["id"], "tt1234567");
    assert_eq!(entries[0]["date"], iso(shared));
    assert_eq!(entries[3]["date"], iso(t + 3 * DAY));
    assert!(entries[0].get("episode_card").is_some());
    assert!(entries[1].get("episode_card").is_none());

    for query in ["?type=series", "?type=anime", "?type=movie"] {
        let (status, single) = calendar(&app, query).await;
        assert_eq!(status, StatusCode::OK, "{query}: {single}");
        for entry in single["entries"].as_array().unwrap() {
            let merged = entries
                .iter()
                .find(|other| other["id"] == entry["id"])
                .unwrap_or_else(|| panic!("{query}: {entry} is missing from the merged page"));
            assert_eq!(merged["card"], entry["card"], "{query} keeps its row");
        }
    }
}

async fn raw_addon(app: &mut App, episodes: Vec<(u32, u32, String)>) -> Served {
    app.addons.allow_test_loopback = true;
    let routes = Router::new().route(
        "/meta/series/:file",
        get(move |Path(file): Path<String>| {
            let id = file.trim_end_matches(".json").to_owned();
            let videos = episodes
                .iter()
                .map(|(season, number, released)| {
                    json!({"id":format!("{id}:{season}:{number}"),"title":format!("Chapter {number}"),"season":season,"episode":number,"released":released})
                })
                .collect::<Vec<_>>();
            async move {
                axum::Json(json!({"meta":{"id":id,"type":"series","name":"Fixture Show","poster":"https://img.invalid/poster.jpg","videos":videos}})).into_response()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = crate::test_support::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    app.db.lock().unwrap().execute("INSERT INTO addons(id,name,manifest_url,manifest,account_id) VALUES(1,'Metadata',?1,?2,1)",params![format!("http://{address}/manifest.json"),json!({"id":"metadata","name":"Metadata","version":"1","resources":["meta"],"types":["series"]}).to_string()]).unwrap();
    crate::test_support::encrypt_fixture_sources(app);
    Served {
        calls: Arc::new(AtomicUsize::new(0)),
        tasks: vec![task],
    }
}

#[tokio::test]
async fn a_date_only_release_stays_on_its_date_while_a_timed_release_keeps_its_instant() {
    let mut app = fixture();
    let t = now();
    let bare = day(t + DAY);
    let midnight = day(t + 2 * DAY);
    let timed = iso(t + 3 * DAY);
    let _served = raw_addon(
        &mut app,
        vec![
            (1, 1, bare.clone()),
            (1, 2, format!("{midnight}T00:00:00Z")),
            (1, 3, timed.clone()),
        ],
    )
    .await;
    save_series(&app, "tt100");
    let window = format!("?start={}&end={}", day(t - DAY), day(t + 5 * DAY));
    let (status, page) = calendar(&app, &window).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let entries = page["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 3, "{page}");
    // Date-only releases (bare and midnight-UTC) carry the plain date, so no
    // device zone can shift them to the previous day.
    assert_eq!(entries[0]["date"], bare.as_str());
    assert_eq!(entries[1]["date"], midnight.as_str());
    assert_eq!(entries[0]["date"].as_str().unwrap().len(), 10);
    assert_eq!(entries[1]["date"].as_str().unwrap().len(), 10);
    // A timed release stays an instant the client localizes.
    assert_eq!(entries[2]["date"], timed.as_str());
}

fn save_series_card(app: &App, id: &str, category: Option<&str>, genres: &[&str]) {
    let context = json!({
        "identity": {"id": id, "kind": "series", "ids": [], "episode": null, "edition": null},
        "category": category,
        "metadata": {"genres": genres},
        "provider_id": "stremio",
        "title": "Fixture Show",
        "badges": []
    });
    app.db.lock().unwrap().execute(
        "INSERT INTO favorites(profile_id,type,id,name,poster,context) VALUES(1,'series',?1,'Fixture Show',NULL,?2)",
        params![id, context.to_string()],
    ).unwrap();
}

#[tokio::test]
async fn a_library_anime_is_bucketed_as_anime_whatever_its_id_source() {
    let mut app = fixture();
    let t = now();
    let _served = addon(&mut app, vec![(1, 2, t + DAY)]).await;
    save_series_card(&app, "kitsu:40", Some("anime"), &["Animation"]);
    save_series_card(&app, "tmdb:500", Some("series"), &["Animation"]);
    save_series_card(&app, "tmdb:600", Some("series"), &["Anime"]);
    save_series_card(&app, "tt100", Some("series"), &["Drama"]);

    let (status, anime) = calendar(&app, "?type=anime").await;
    assert_eq!(status, StatusCode::OK, "{anime}");
    let mut ids = anime["entries"].as_array().unwrap().iter()
        .map(|entry| entry["card"]["identity"]["id"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    ids.sort();
    assert_eq!(ids, ["kitsu:40", "tmdb:600"], "{anime}");

    let (status, series) = calendar(&app, "?type=series").await;
    assert_eq!(status, StatusCode::OK, "{series}");
    let mut ids = series["entries"].as_array().unwrap().iter()
        .map(|entry| entry["card"]["identity"]["id"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    ids.sort();
    assert_eq!(ids, ["tmdb:500", "tt100"], "{series}");
}

#[tokio::test]
async fn month_and_from_to_query_params_support_full_months_and_validate_windows() {
    let mut app = fixture();
    let _served = raw_addon(
        &mut app,
        vec![
            (1, 1, "2024-01-31T23:00:00Z".into()),
            (1, 2, "2024-02-01T10:00:00Z".into()),
            (1, 3, "2024-02-29T20:00:00Z".into()),
            (1, 4, "2024-03-01T01:00:00Z".into()),
            (1, 5, "2024-03-10T12:00:00Z".into()),
        ],
    )
    .await;
    save_series(&app, "tt100");

    let (status, feb) = calendar(&app, "?month=2024-02").await;
    assert_eq!(status, StatusCode::OK, "{feb}");
    assert_eq!(coordinates(&feb), vec![(1, 2), (1, 3)]);
    let entry = &feb["entries"][0];
    assert_eq!(entry["item_id"], "tt100");
    assert_eq!(entry["media_type"], "series");
    assert_eq!(entry["title"], "Fixture Show");
    assert_eq!(entry["poster"], "https://img.invalid/poster.jpg");
    assert_eq!(entry["video_id"], "tt100:1:2");
    assert_eq!(entry["released"], entry["date"]);
    assert_eq!(entry["released"], "2024-02-01T10:00:00Z");
    assert_eq!(entry["watched"], false);

    let (status, range) = calendar(&app, "?from=2024-02-01&to=2024-03-10").await;
    assert_eq!(status, StatusCode::OK, "{range}");
    assert_eq!(coordinates(&range), vec![(1, 2), (1, 3), (1, 4), (1, 5)]);

    for bad in [
        "?month=2026-13",
        "?month=2026-00",
        "?month=2026-1",
        "?month=2024-02&from=2024-02-01",
        "?start=2024-02-01&from=2024-02-01",
        "?end=2024-02-10&to=2024-02-10",
        "?from=2026-01-01&to=2026-03-01",
    ] {
        let (status, body) = calendar(&app, bad).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {body}");
    }
}

#[tokio::test]
async fn calendar_videos_ids_batches_by_options_limit_and_falls_back_to_meta_videos() {
    let mut app = fixture();
    app.addons.allow_test_loopback = true;
    let batch_requests = Arc::new(Mutex::new(Vec::<String>::new()));
    let meta_requests = Arc::new(Mutex::new(Vec::<String>::new()));

    let cinemeta_batches = batch_requests.clone();
    let cinemeta_metas = meta_requests.clone();
    let cinemeta_routes = Router::new()
        .route(
            "/catalog/series/calendar-videos/:extra",
            get(move |Path(extra): Path<String>| {
                let cinemeta_batches = cinemeta_batches.clone();
                async move {
                    let raw = extra.trim_end_matches(".json").to_owned();
                    cinemeta_batches.lock().unwrap().push(raw.clone());
                    let ids: Vec<&str> = raw
                        .strip_prefix("calendarVideosIds=")
                        .unwrap_or("")
                        .split(',')
                        .filter(|s| !s.is_empty())
                        .collect();
                    let metas: Vec<Value> = ids
                        .into_iter()
                        .map(|id| match id {
                            "tt100" => json!({
                                "id": "tt100",
                                "type": "series",
                                "name": "Alpha Show",
                                "poster": "https://img.invalid/alpha.jpg",
                                "videos": [
                                    {"id": "tt100:1:2", "title": "Alpha Ep 2", "season": 1, "episode": 2, "released": "2026-10-05T18:00:00Z", "thumbnail": "https://img.invalid/alpha-ep2.jpg"}
                                ]
                            }),
                            "tt200" => json!({
                                "id": "tt200",
                                "type": "series",
                                "name": "Beta Show",
                                "poster": "https://img.invalid/beta.jpg",
                                "videos": [
                                    {"id": "tt200:2:1", "name": "Beta Premiere", "season": 2, "episode": 1, "released": "2026-10-12T20:00:00Z"}
                                ]
                            }),
                            _ => Value::Null,
                        })
                        .collect();
                    axum::Json(json!({"metasDetailed": metas}))
                }
            }),
        )
        .route(
            "/meta/series/:file",
            get(move |Path(file): Path<String>| {
                let cinemeta_metas = cinemeta_metas.clone();
                async move {
                    let id = file.trim_end_matches(".json").to_owned();
                    cinemeta_metas.lock().unwrap().push(format!("series/{id}"));
                    axum::Json(json!({
                        "meta": {
                            "id": id,
                            "type": "series",
                            "name": "Gamma Fallback",
                            "poster": "https://img.invalid/gamma.jpg",
                            "videos": [
                                {"id": format!("{id}:1:4"), "title": "Gamma Ep 4", "season": 1, "episode": 4, "released": "2026-10-15T15:00:00Z"}
                            ]
                        }
                    }))
                }
            }),
        );
    let cinemeta_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cinemeta_addr = cinemeta_listener.local_addr().unwrap();
    let cinemeta_task = crate::test_support::spawn(async move {
        axum::serve(cinemeta_listener, cinemeta_routes)
            .await
            .unwrap()
    });

    let anime_metas = meta_requests.clone();
    let anime_routes = Router::new().route(
        "/meta/:kind/:file",
        get(move |Path((kind, file)): Path<(String, String)>| {
            let anime_metas = anime_metas.clone();
            async move {
                let id = file.trim_end_matches(".json").to_owned();
                anime_metas.lock().unwrap().push(format!("{kind}/{id}"));
                let (name, released, ep) = if id == "kitsu:40" {
                    ("Kitsu Library Anime", "2026-10-08T14:00:00Z", 7)
                } else {
                    ("Continue Watching Anime", "2026-10-20T16:00:00Z", 3)
                };
                axum::Json(json!({
                    "meta": {
                        "id": id,
                        "type": kind,
                        "name": name,
                        "poster": "https://img.invalid/anime.jpg",
                        "videos": [
                            {"id": format!("{id}:{ep}"), "title": format!("Anime Ep {ep}"), "season": 1, "episode": ep, "released": released}
                        ]
                    }
                }))
            }
        }),
    );
    let anime_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let anime_addr = anime_listener.local_addr().unwrap();
    let anime_task =
        crate::test_support::spawn(async move { axum::serve(anime_listener, anime_routes).await.unwrap() });
    let _served = Served {
        calls: Arc::new(AtomicUsize::new(0)),
        tasks: vec![cinemeta_task, anime_task],
    };

    {
        let db = app.db.lock().unwrap();
        db.execute(
            "INSERT INTO addons(id,name,manifest_url,manifest,account_id) VALUES(1,'CalendarAddOn',?1,?2,1)",
            params![
                format!("http://{cinemeta_addr}/manifest.json"),
                json!({
                    "id": "calendar-addon",
                    "name": "CalendarAddOn",
                    "version": "1",
                    "resources": ["catalog", "meta"],
                    "types": ["series"],
                    "idPrefixes": ["tt"],
                    "catalogs": [{
                        "id": "calendar-videos",
                        "type": "series",
                        "name": "Calendar videos",
                        "extra": [{"name": "calendarVideosIds", "isRequired": true, "optionsLimit": 2}]
                    }]
                })
                .to_string()
            ],
        )
        .unwrap();
        db.execute(
            "INSERT INTO addons(id,name,manifest_url,manifest,account_id) VALUES(2,'AnimeMeta',?1,?2,1)",
            params![
                format!("http://{anime_addr}/manifest.json"),
                json!({
                    "id": "anime-meta",
                    "name": "AnimeMeta",
                    "version": "1",
                    "resources": ["meta"],
                    "types": ["anime", "anime.series"],
                    "idPrefixes": ["kitsu:"]
                })
                .to_string()
            ],
        )
        .unwrap();
        for (id, added) in [("tt100", 300), ("tt200", 200), ("tt300", 100)] {
            db.execute(
                "INSERT INTO favorites(profile_id,type,id,name,poster,added_at_millis) VALUES(1,'series',?1,?1,NULL,?2)",
                params![id, added],
            )
            .unwrap();
        }
        db.execute(
            "INSERT INTO favorites(profile_id,type,id,name,poster,added_at_millis) VALUES(1,'anime','kitsu:40','Kitsu Library Anime',NULL,50)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO progress(profile_id,id,type,name,poster,position,duration,updated_at,context,title_id) VALUES(1,'kitsu:50:2','anime.series','Continue Watching Anime',NULL,600,1400,1700000000,'{\"series_id\":\"kitsu:50\",\"season\":1,\"episode\":2}','kitsu:50')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO progress(profile_id,id,type,name,poster,position,duration,updated_at,context,title_id) VALUES(1,'tt400:1:1','series','Hidden Show',NULL,600,1400,1700000000,'{\"series_id\":\"tt400\"}','tt400')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO queue_hidden(profile_id,type,title_id) VALUES(1,'series','tt400')",
            [],
        )
        .unwrap();
    }
    crate::test_support::encrypt_fixture_sources(&app);

    let (status, page) = calendar(&app, "?month=2026-10").await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["sources"], json!(["library"]));
    let entries = page["entries"].as_array().unwrap();
    let summary: Vec<(&str, &str, &str, u64, u64)> = entries
        .iter()
        .map(|e| {
            (
                e["item_id"].as_str().unwrap(),
                e["media_type"].as_str().unwrap(),
                e["video_id"].as_str().unwrap(),
                e["season"].as_u64().unwrap(),
                e["episode"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        vec![
            ("tt100", "series", "tt100:1:2", 1, 2),
            ("kitsu:40", "anime", "kitsu:40:7", 1, 7),
            ("tt200", "series", "tt200:2:1", 2, 1),
            ("tt300", "series", "tt300:1:4", 1, 4),
            ("kitsu:50", "anime.series", "kitsu:50:3", 1, 3),
        ],
        "{page}"
    );
    assert_eq!(entries[0]["title"], "Alpha Show");
    assert_eq!(entries[0]["poster"], "https://img.invalid/alpha.jpg");
    assert_eq!(entries[0]["episode_title"], "Alpha Ep 2");
    assert_eq!(entries[0]["released"], "2026-10-05T18:00:00Z");
    assert_eq!(entries[0]["date"], "2026-10-05T18:00:00Z");
    assert_eq!(entries[0]["watched"], false);
    assert_eq!(
        entries[0]["episode_card"]["landscape"],
        "https://img.invalid/alpha-ep2.jpg"
    );

    let batches = batch_requests.lock().unwrap().clone();
    assert_eq!(
        batches,
        vec![
            "calendarVideosIds=tt100,tt200",
            "calendarVideosIds=tt300",
        ],
        "series IDs must be chunked by optionsLimit=2 and exclude non-tt/hidden items"
    );
    let mut metas = meta_requests.lock().unwrap().clone();
    metas.sort();
    assert_eq!(
        metas,
        vec![
            "anime.series/kitsu:50",
            "anime/kitsu:40",
            "series/tt300",
        ],
        "covered calendarVideosIds series must not trigger /meta/ fallback requests"
    );
}

#[tokio::test]
async fn continue_watching_and_flattened_calendar_catalogs_enable_calendar_availability() {
    let mut app = fixture();
    app.addons.allow_test_loopback = true;
    let routes = Router::new().route(
        "/catalog/anime/anime-calendar/:extra",
        get(|| async {
            axum::Json(json!({
                "metas": [{
                    "id": "kitsu:77:4",
                    "series_id": "kitsu:77",
                    "type": "anime",
                    "title": "Episode Four",
                    "season": 1,
                    "episode": 4,
                    "released": "2026-11-11T12:00:00Z"
                }]
            }))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = crate::test_support::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let _served = Served {
        calls: Arc::new(AtomicUsize::new(0)),
        tasks: vec![task],
    };
    app.db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO addons(id,name,manifest_url,manifest,account_id) VALUES(1,'AnimeCal',?1,?2,1)",
            params![
                format!("http://{address}/manifest.json"),
                json!({
                    "id": "anime-cal",
                    "name": "AnimeCal",
                    "version": "1",
                    "resources": ["catalog"],
                    "types": ["anime"],
                    "catalogs": [{
                        "id": "anime-calendar",
                        "type": "anime",
                        "extra": [{"name": "calendarVideosIds", "isRequired": true}]
                    }]
                })
                .to_string()
            ],
        )
        .unwrap();
    crate::test_support::encrypt_fixture_sources(&app);

    assert_eq!(
        calendar(&app, "?month=2026-11").await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert!(!navigation(&app).await.contains(&"calendar".to_owned()));

    app.db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO progress(profile_id,id,type,name,poster,position,duration,updated_at,context,title_id) VALUES(1,'kitsu:77:3','anime','Flat Anime','https://img.invalid/flat.jpg',500,1400,1700000000,'{\"series_id\":\"kitsu:77\",\"season\":1,\"episode\":3}','kitsu:77')",
            [],
        )
        .unwrap();

    assert!(navigation(&app).await.contains(&"calendar".to_owned()));
    let (_, controls) =
        request(&app, "member-token-1", "GET", "/api/discovery-controls", json!({})).await;
    assert_eq!(controls["calendar"]["availability"], "Available");

    let (status, page) = calendar(&app, "?month=2026-11").await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let entries = page["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1, "{page}");
    assert_eq!(entries[0]["item_id"], "kitsu:77");
    assert_eq!(entries[0]["media_type"], "anime");
    assert_eq!(entries[0]["title"], "Flat Anime");
    assert_eq!(entries[0]["poster"], "https://img.invalid/flat.jpg");
    assert_eq!(entries[0]["video_id"], "kitsu:77:4");
    assert_eq!(entries[0]["episode_title"], "Episode Four");
    assert_eq!(entries[0]["released"], "2026-11-11T12:00:00Z");
}

#[tokio::test]
async fn calendar_entries_resolve_watched_status_from_legacy_and_scoped_playback() {
    let mut app = fixture();
    let _served = raw_addon(
        &mut app,
        vec![
            (1, 1, "2026-10-02T12:00:00Z".into()),
            (1, 2, "2026-10-03T12:00:00Z".into()),
            (1, 3, "2026-10-04T12:00:00Z".into()),
            (1, 4, "2026-10-05T12:00:00Z".into()),
        ],
    )
    .await;
    save_series(&app, "tt100");

    {
        let db = app.db.lock().unwrap();
        db.execute(
            "INSERT INTO progress(profile_id,id,type,name,poster,position,duration,updated_at,context,title_id) VALUES(1,'tt100:1:1','series','Fixture Show',NULL,1400,1430,1700000100,'{\"series_id\":\"tt100\",\"season\":1,\"episode\":1}','tt100')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO progress(profile_id,id,type,name,poster,position,duration,updated_at,context,title_id) VALUES(1,'tt100:1:3','series','Fixture Show',NULL,500,1430,1700000200,'{\"series_id\":\"tt100\",\"season\":1,\"episode\":3}','tt100')",
            [],
        )
        .unwrap();
    }

    let (status, detail) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/meta/series/tt100?provider_id=stremio&addon_id=1",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    let ep2 = detail["episodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["identity"]["episode"]["episode"] == 2)
        .unwrap()
        .clone();
    let record = json!({
        "identity": ep2["identity"],
        "metadata_origin": ep2["metadata_origin"],
        "parent_identity": ep2["parent_identity"],
        "provider_id": ep2["provider_id"],
        "title": ep2["title"],
        "poster": null,
        "landscape": null,
        "position_millis": 100_000,
        "duration_millis": 100_000,
        "updated_at_millis": 0,
        "presentation": ep2
    });
    let (status, body) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/progress",
        json!({"record": record, "parent_identity": ep2["parent_identity"], "ended": true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, page) = calendar(&app, "?month=2026-10").await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let watched_flags: Vec<(u64, bool)> = page["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| (e["episode"].as_u64().unwrap(), e["watched"].as_bool().unwrap()))
        .collect();
    assert_eq!(
        watched_flags,
        vec![(1, true), (2, true), (3, false), (4, false)],
        "{page}"
    );

    app.db
        .lock()
        .unwrap()
        .execute(
            "UPDATE progress SET position=300, updated_at=1700000900 WHERE profile_id=1 AND id='tt100:1:1'",
            [],
        )
        .unwrap();
    let (status, after_resume) = calendar(&app, "?month=2026-10").await;
    assert_eq!(status, StatusCode::OK, "{after_resume}");
    let ep1 = after_resume["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["episode"] == 1)
        .unwrap();
    assert_eq!(ep1["watched"], false, "resuming episode 1 must clear watched");
}
