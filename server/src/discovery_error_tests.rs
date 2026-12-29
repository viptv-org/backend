use crate::{auth_integration_tests::fixture, test_support::request, *};

#[tokio::test]
async fn plaintext_sources_fail_closed_without_blocking_indexes_or_encrypted_siblings() {
    let app = fixture();
    {
        let db = app.db.lock().unwrap();
        db.execute_batch("INSERT INTO providers(id,name,url,username,password) VALUES(2,'Healthy','https://fixture.invalid','user','password'); INSERT INTO provider_ownership VALUES(2,1);
            INSERT INTO addons(id,name,manifest_url,manifest,account_id) VALUES(2,'Healthy','https://fixture.invalid/manifest.json','{\"name\":\"Healthy\",\"resources\":[],\"catalogs\":[{\"id\":\"top\",\"type\":\"movie\"}]}',1);").unwrap();
    }
    crate::test_support::encrypt_fixture_sources(&app);
    {
        let db = app.db.lock().unwrap();
        db.execute_batch("INSERT INTO providers(id,name,url,username,password) VALUES(1,'Legacy','https://fixture.invalid/private-token','private-user','private-password'); INSERT INTO provider_ownership VALUES(1,1);
            INSERT INTO provider_live(id,provider_id,stream_id,name) VALUES('iptv:1:7',1,'7','Legacy raw channel');
            INSERT INTO provider_live(id,provider_id,stream_id,name) VALUES('iptv:2:7',2,'7','Healthy raw channel');
            INSERT INTO addons(id,name,manifest_url,manifest,account_id) VALUES(1,'Legacy','https://fixture.invalid/private-addon/manifest.json','{\"resources\":[\"stream\"],\"types\":[\"movie\"]}',1);").unwrap();
    }
    let code = "source_credentials_migration_required";
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "POST",
            "/api/iptv/live/iptv:2:7/source",
            Value::Null
        )
        .await
        .0,
        StatusCode::OK
    );
    let addons = app.addons.clone().for_account(1);
    let (healthy, errors) = addons.entries_with_errors().unwrap();
    assert_eq!(healthy.len(), 1);
    assert_eq!(healthy[0].0, 2);
    assert_eq!(errors, vec![(1, code.to_owned())]);
    assert_eq!(addons.catalogs().unwrap()[0]["addon_id"], 2);
    let (status, metadata) =
        request(&app, "member-token-1", "GET", "/api/addons", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(metadata["items"][0]["configuration_error_code"], code);
    assert!(!metadata.to_string().contains("private-addon"));
    let (status, error) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/iptv/live/iptv:1:7/source",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(error["error_code"], code);
    assert!(!error.to_string().contains("private-token"));
    let (status, index) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/iptv/live/channels?catalog_id=1",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{index}");
    assert_eq!(index["items"][0]["id"], "iptv:1:7");
    assert_eq!(
        request(&app, "member-token-1", "GET", "/api/profiles", Value::Null)
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "GET",
            "/api/profiles/1/continue",
            Value::Null
        )
        .await
        .0,
        StatusCode::OK
    );
    let events = discover(
        &app,
        json!({"type":"movie","id":"tt1234567","only_addons":true}),
    )
    .await;
    assert_eq!(events["events"][0]["error_code"], code);
    assert_eq!(events["done"], true);
    assert!(!events.to_string().contains("private-addon"));
    let db = app.db.lock().unwrap();
    assert_eq!(
        db.query_row(
            "SELECT credentials_version FROM providers WHERE id=1",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    assert_eq!(
        db.query_row("SELECT manifest_url FROM addons WHERE id=1", [], |r| r
            .get::<_, String>(
            0
        ))
        .unwrap(),
        "https://fixture.invalid/private-addon/manifest.json"
    );
}
use axum::{response::IntoResponse, routing::get, Router};
use std::sync::atomic::{AtomicUsize, Ordering};

#[tokio::test]
async fn torrent_source_fingerprints_match_private_payload_and_stay_stable_on_rediscovery() {
    let mut app = fixture();
    app.addons.allow_test_loopback = true;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let task = crate::test_support::spawn(async move {
        axum::serve(listener, Router::new().route("/stream/movie/:id", get(|| async {
            axum::Json(json!({"streams":[
                {"infoHash":"A".repeat(40),"fileIdx":2,"name":"Fixture","title":"Same label"},
                {"infoHash":"b".repeat(40),"fileIdx":2,"name":"Fixture","title":"Same label"},
                {"url":format!("magnet:?xt=urn:btih:{}", "a".repeat(40)),"fileIdx":2,"name":"Fixture","title":"Same label"}
            ]}))
        }))).await.unwrap();
    });
    app.db.lock().unwrap().execute("INSERT INTO addons(id,name,manifest_url,manifest,account_id) VALUES(1,'Fixture',?1,?2,1)",params![format!("{endpoint}/manifest.json"),json!({"id":"fixture","name":"Fixture","resources":["stream"],"types":["movie"]}).to_string()]).unwrap();
    crate::test_support::encrypt_fixture_sources(&app);
    let first = discover(
        &app,
        json!({"type":"movie","id":"fixture","only_addons":true}),
    )
    .await;
    let second = discover(
        &app,
        json!({"type":"movie","id":"fixture","only_addons":true}),
    )
    .await;
    let first_rows = first["events"][0]["streams"].as_array().unwrap();
    let second_rows = second["events"][0]["streams"].as_array().unwrap();
    assert_eq!(first_rows.len(), 3);
    assert_ne!(
        first_rows[0]["source_fingerprint"],
        first_rows[1]["source_fingerprint"]
    );
    assert_eq!(
        first_rows[0]["source_fingerprint"],
        first_rows[2]["source_fingerprint"]
    );
    for (first, second) in first_rows.iter().zip(second_rows) {
        assert_eq!(first["source_fingerprint"], second["source_fingerprint"]);
        assert_ne!(first["id"], second["id"]);
    }
    for private in [
        "A".repeat(40),
        "a".repeat(40),
        "b".repeat(40),
        "magnet:".into(),
    ] {
        assert!(!first.to_string().contains(&private));
        assert!(!second.to_string().contains(&private));
    }
    task.abort();
}

#[tokio::test]
async fn addon_torrent_discovery_retains_an_opaque_source_and_requires_native_negotiation_on_android() {
    let mut app = fixture();
    app.addons.allow_test_loopback = true;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let hash = "1".repeat(40);
    let reflected = hash.clone();
    let task = crate::test_support::spawn(async move {
        axum::serve(listener, Router::new().route("/stream/movie/:id", get(move || {
            let hash = reflected.clone();
            async move { axum::Json(json!({"streams":[{"infoHash":hash,"fileIdx":2,"name":"Fixture","title":hash}]})) }
        }))).await.unwrap();
    });
    app.db.lock().unwrap().execute("INSERT INTO addons(id,name,manifest_url,manifest,account_id) VALUES(1,'Fixture',?1,?2,1)",params![format!("{endpoint}/manifest.json"),json!({"id":"fixture","name":"Fixture","resources":["stream"],"types":["movie"]}).to_string()]).unwrap();
    crate::test_support::encrypt_fixture_sources(&app);
    let events = discover(
        &app,
        json!({"type":"movie","id":"fixture","only_addons":true}),
    )
    .await;
    let rows = events["events"][0]["streams"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    let id = rows[0]["id"].as_str().unwrap();
    assert!(
        !events.to_string().contains(&hash),
        "private torrent identity must stay off discovery wire"
    );
    assert!(rows[0].get("url").is_none());
    assert!(rows[0].get("infoHash").is_none());
    let (status, refused) = request(&app,"member-token-1","POST","/api/playback",json!({"request_id":"torrent-fixture","stream_id":id,"client":{"platform":"android","can_play_direct":true,"max_width":1920,"max_height":1080,"video_codecs":["h264"],"audio_codecs":["aac"]}})).await;
    assert_eq!(status, StatusCode::NOT_ACCEPTABLE);
    assert_eq!(refused["error_code"], "source_format_unsupported");
    task.abort();
}

#[tokio::test]
async fn mixed_addon_torrent_sources_validate_private_input_without_losing_http_siblings() {
    let mut app = fixture();
    app.addons.allow_test_loopback = true;
    let hash = "aB".repeat(20);
    let source_url = "https://fixture.invalid/private-source.torrent?credential=fixture-private";
    let raw = json!([
        {"url":"https://fixture.invalid/movie.mp4","name":"HTTP"},
        {"infoHash":hash,"fileIdx":2,"name":"Hash","sources":[format!("dht:{hash}"),"tracker:udp://tracker.fixture.invalid:80","tracker:wss://tracker.fixture.invalid"]},
        {"url":format!("magnet:?xt=urn:btih:{hash}"),"name":"Magnet","description":hash,"behaviorHints":{"filename":format!("{hash}.mkv"),"bingeGroup":hash}},
        {"url":source_url,"name":"Metainfo","fileIdx":0,"title":source_url,"behaviorHints":{"proxyHeaders":{"request":{"Authorization":"Bearer fixture-private"}}}},
        {"url":"https://fixture.invalid/movie.RAR?key=fixture-private","name":"Archive"},
        {"infoHash":"bad","name":"Bad hash"},
        {"infoHash":hash,"url":"https://fixture.invalid/movie.mp4","name":"Ambiguous"},
        {"infoHash":hash,"fileIdx":65536,"name":"Bad index"},
        {"url":"https://fixture.invalid/movie.mp4","fileIdx":0,"name":"HTTP index"},
        {"infoHash":hash,"sources":["peer:127.0.0.1:1"],"name":"Peer"},
        {"infoHash":hash,"sources":["tracker:https://user:secret@fixture.invalid/"],"name":"Tracker credentials"},
        {"url":format!("magnet:?xt=urn:btih:{hash}&x.pe=127.0.0.1:1"),"name":"Magnet peer"},
        {"url":"https://fixture.invalid/movie.mp4","rarUrls":[],"name":"Archive array"}
    ]);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let task = crate::test_support::spawn(async move {
        axum::serve(
            listener,
            Router::new().route(
                "/stream/movie/:id",
                get(move || {
                    let raw = raw.clone();
                    async move { axum::Json(json!({"streams":raw})) }
                }),
            ),
        )
        .await
        .unwrap();
    });
    app.db.lock().unwrap().execute("INSERT INTO addons(id,name,manifest_url,manifest,account_id) VALUES(1,'Fixture',?1,?2,1)",params![format!("{endpoint}/manifest.json"),json!({"id":"fixture","name":"Fixture","resources":["stream"],"types":["movie"]}).to_string()]).unwrap();
    crate::test_support::encrypt_fixture_sources(&app);
    let result = discover(
        &app,
        json!({"type":"movie","id":"fixture","only_addons":true}),
    )
    .await;
    let rows = result["events"][0]["streams"].as_array().unwrap();
    assert_eq!(rows.len(), 5);
    assert_eq!(
        result["events"][0]["error_code"],
        "source_format_unsupported"
    );
    for value in [&hash, source_url, "fixture-private", "magnet:", "127.0.0.1"] {
        assert!(
            !result.to_string().contains(value),
            "private source context must stay off discovery wire"
        );
    }
    let (status, cross_account) = request(&app,"member-token-2","POST","/api/playback",json!({"request_id":"private-torrent","stream_id":rows[1]["id"],"client":{"platform":"android","can_play_direct":true,"max_width":1920,"max_height":1080,"video_codecs":["h264"],"audio_codecs":["aac"]}})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(cross_account.get("delivery").is_none());
    let (_, ordinary) = request(&app,"member-token-1","POST","/api/playback",json!({"request_id":"ordinary-http","stream_id":rows[0]["id"],"client":{"platform":"android","can_play_direct":true,"max_width":1920,"max_height":1080,"video_codecs":["h264"],"audio_codecs":["aac"]}})).await;
    let playback_id = ordinary["id"].as_str().unwrap();
    let ready = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let (_, state) = request(
                &app,
                "member-token-1",
                "GET",
                &format!("/api/playback/{playback_id}"),
                Value::Null,
            )
            .await;
            if state["status"] != "starting" {
                break state;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(ready["delivery"]["kind"], "direct");
    task.abort();
}

#[tokio::test]
async fn unsupported_required_header_events_are_safe_and_keep_healthy_siblings() {
    let app = fixture();
    app.db.lock().unwrap().execute("INSERT INTO addons(id,name,manifest_url,manifest,account_id) VALUES(7,'Fixture','https://addon.fixture.invalid/manifest.json','{}',1)",[]).unwrap();
    crate::test_support::encrypt_fixture_sources(&app);
    let mut owned = app.clone().with_lease(ResourceLease {
        policy_revision: 0,
        principal: auth::Principal::Account {
            account_id: 1,
            role: "owner".into(),
            profile_id: Some(1),
            session_id: Some("s1".into()),
        },
        session_id: Some("s1".into()),
    });
    owned.providers = owned.providers.for_account(1);
    let job = Job {metadata_proof:None,
        source_slots:std::sync::atomic::AtomicUsize::new(0),
        cancelled: std::sync::atomic::AtomicBool::new(false),
        configuration_revision: None,
            media_id: None,
        exact_vod: None,
        kind: "movie".into(),
        created: Instant::now(),
        state: Mutex::new(JobState {
            events: vec![],
            pending: 1,
        }),
        notify: Notify::new(),
    };
    emit(
        &owned,
        &job,
        "addon:7",
        Ok(vec![
            json!({"url":"https://fixture.invalid/private-input","name":"private-credential","behaviorHints":{"proxyHeaders":{"request":{"X-Unsupported-Credential":"private-credential"}}}}),
            json!({"url":"https://fixture.invalid/healthy","name":"Healthy"}),
        ]),
    );
    let state = job.state.lock().unwrap();
    assert_eq!(state.pending, 0);
    assert_eq!(state.events[0]["error_code"], "source_headers_unsupported");
    assert_eq!(
        state.events[0]["error"],
        account_api::description("source_headers_unsupported")
    );
    assert_eq!(state.events[0]["streams"].as_array().unwrap().len(), 1);
    assert_eq!(state.events[0]["streams"][0]["name"], "Healthy");
    assert!(!state.events[0].to_string().contains("private-credential"));
    assert!(!state.events[0].to_string().contains("private-input"));
}

struct Upstream {
    url: String,
    mode: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Upstream {
    fn drop(&mut self) {
        self.task.abort();
    }
}
async fn upstream() -> Upstream {
    let mode = Arc::new(AtomicUsize::new(0));
    let iptv = mode.clone();
    let addon = mode.clone();
    fn failure(mode: usize) -> Response {
        match mode {
            0 => (
                StatusCode::UNAUTHORIZED,
                "upstream private-password private-token",
            )
                .into_response(),
            1 => (
                StatusCode::TOO_MANY_REQUESTS,
                "upstream private-password private-token",
            )
                .into_response(),
            2 => (
                StatusCode::SERVICE_UNAVAILABLE,
                "upstream private-password private-token",
            )
                .into_response(),
            3 => (
                StatusCode::OK,
                "invalid JSON private-password private-token",
            )
                .into_response(),
            _ => axum::Json(json!({"diagnostic":"private-password private-token"})).into_response(),
        }
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = crate::test_support::spawn(async move {
        axum::serve(listener,Router::new()
            .route("/player_api.php",get(move |Query(q):Query<HashMap<String,String>>| {let mode=iptv.load(Ordering::Relaxed);async move {
                if q["username"]=="good" {return axum::Json(json!({"episodes":{"1":[{"id":2,"season":1,"episode_num":2,"container_extension":"mp4"}]}})).into_response();}
                failure(mode)
            }}))
            .route("/private-token/stream/series/:id",get(move || {let mode=addon.load(Ordering::Relaxed);async move {failure(mode)}}))
        ).await.unwrap();
    });
    Upstream { url, mode, task }
}
async fn discover(app: &App, value: Value) -> Value {
    let (status, started) = request(app, "member-token-1", "POST", "/api/streams", value).await;
    assert_eq!(status, StatusCode::OK, "{started}");
    let path = format!("/api/streams/{}", started["id"].as_str().unwrap());
    tokio::time::timeout(Duration::from_secs(30), async {
        let mut after = 0;
        loop {
            let (status, result) = request(
                app,
                "member-token-1",
                "GET",
                &format!("{path}?after={after}&wait_ms=10000"),
                Value::Null,
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{result}");
            after += result["events"].as_array().map_or(0, Vec::len);
            if result["done"] == true {
                break;
            }
        }
    })
    .await
    .unwrap();
    let (status, result) = request(app, "member-token-1", "GET", &path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    result
}
fn no_diagnostics(value: &Value, base: &str) {
    let body = value.to_string();
    assert!(
        !body.contains("private-password")
            && !body.contains("private-token")
            && !body.contains("upstream private")
            && !body.contains(base),
        "{body}"
    );
}

#[tokio::test]
async fn iptv_discovery_and_guide_explain_failures_without_losing_healthy_sources() {
    let mut app = fixture();
    app.providers.allow_test_loopback = true;
    let upstream = upstream().await;
    {
        let db = app.db.lock().unwrap();
        for (id, user) in [(1, "bad"), (2, "good")] {
            db.execute("INSERT INTO providers(id,name,url,username,password) VALUES(?1,'Fixture provider',?2,?3,'private-password')",params![id,upstream.url,user]).unwrap();
            db.execute("INSERT INTO provider_ownership VALUES(?1,1)", [id])
                .unwrap();
            db.execute("INSERT INTO provider_vod(id,provider_id,stream_id,kind,name,normalized,year,imdb_id,extension) VALUES(?1,?2,'1','series','Show','show',2020,'tt1234567','mp4')",params![format!("iptv:{id}:series:1"),id]).unwrap();
            db.execute("INSERT INTO provider_live(id,provider_id,stream_id,name) VALUES(?1,?2,'1','Channel')",params![format!("iptv:{id}:1"),id]).unwrap();
        }
    }
    crate::test_support::encrypt_fixture_sources(&app);
    for (mode, code, http_status) in [
        (
            0,
            "provider_credentials_rejected",
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (1, "provider_rate_limited", StatusCode::TOO_MANY_REQUESTS),
        (2, "provider_unavailable", StatusCode::BAD_GATEWAY),
        (3, "provider_protocol_invalid", StatusCode::BAD_GATEWAY),
        (4, "provider_protocol_invalid", StatusCode::BAD_GATEWAY),
    ] {
        upstream.mode.store(mode, Ordering::Relaxed);
        let result=discover(&app,json!({"type":"series","id":"tt1234567:1:2","name":"Show","year":2020,"imdb_id":"tt1234567","tmdb_id":"123"})).await;
        let events = result["events"].as_array().unwrap();
        let error = events.iter().find(|e| e["source"] == "iptv:1").unwrap();
        assert_eq!(error["error_code"], code, "{result}");
        assert_eq!(error["error"], account_api::description(code));
        assert_ne!(error["error"], error["error_code"]);
        assert!(events
            .iter()
            .any(|e| e["source"] == "iptv:2" && e["streams"].as_array().unwrap().len() == 1));
        no_diagnostics(&result, &upstream.url);
        let (status, guide) = request(
            &app,
            "member-token-1",
            "GET",
            "/api/iptv/guide/iptv:1:1",
            Value::Null,
        )
        .await;
        assert_eq!(status, http_status, "{guide}");
        assert_eq!(guide["error_code"], code);
        no_diagnostics(&guide, &upstream.url);
    }
}

#[tokio::test]
async fn movie_iptv_vod_sources_are_discovered_by_id_and_scoped() {
    let app = fixture();
    {
        let db = app.db.lock().unwrap();
        db.execute("INSERT INTO providers(id,name,url,username,password) VALUES(1,'First','https://fixture.invalid/player_api.php','user','private-password')", []).unwrap();
        db.execute("INSERT INTO providers(id,name,url,username,password) VALUES(2,'Other account','https://fixture.invalid/player_api.php','user','private-password')", []).unwrap();
        db.execute("INSERT INTO providers(id,name,url,username,password,enable_movies) VALUES(3,'Movies off','https://fixture.invalid/player_api.php','user','private-password',0)", []).unwrap();
        db.execute("INSERT INTO provider_ownership VALUES(1,1)", [])
            .unwrap();
        db.execute("INSERT INTO provider_ownership VALUES(2,2)", [])
            .unwrap();
        db.execute("INSERT INTO provider_ownership VALUES(3,1)", [])
            .unwrap();
        db.execute("INSERT INTO provider_vod(id,provider_id,stream_id,kind,name,normalized,year,imdb_id,extension) VALUES('iptv:1:movie:10',1,'10','movie','Inception','inception',2010,'tt1375666','mp4')", []).unwrap();
        db.execute("INSERT INTO provider_vod(id,provider_id,stream_id,kind,name,normalized,year,extension) VALUES('iptv:1:movie:11',1,'11','movie','Other Movie','other movie',2010,'mp4')", []).unwrap();
        db.execute("INSERT INTO provider_vod(id,provider_id,stream_id,kind,name,normalized,year,imdb_id,extension) VALUES('iptv:2:movie:12',2,'12','movie','Inception','inception',2010,'tt1375666','mp4')", []).unwrap();
        db.execute("INSERT INTO provider_vod(id,provider_id,stream_id,kind,name,normalized,year,imdb_id,extension) VALUES('iptv:3:movie:13',3,'13','movie','Inception','inception',2010,'tt1375666','mp4')", []).unwrap();
        db.execute("INSERT INTO provider_vod(id,provider_id,stream_id,kind,name,normalized,year,extension) VALUES('iptv:1:movie:14',1,'14','movie','Verne film','verne film',1999,'mp4')", []).unwrap();
        db.execute("INSERT INTO provider_matches(vod_id,metadata_id,kind) VALUES('iptv:1:movie:14','tt1375666','movie')", []).unwrap();
    }
    crate::test_support::encrypt_fixture_sources(&app);
    let result = discover(
        &app,
        json!({"type":"movie","id":"tt1375666","imdb_id":"tt1375666"}),
    )
    .await;
    let events = result["events"].as_array().unwrap();
    let names = events
        .iter()
        .filter(|e| e["source"] == "iptv:1")
        .flat_map(|e| e["streams"].as_array().into_iter().flatten())
        .map(|s| s["name"].as_str().unwrap_or_default())
        .collect::<Vec<_>>();
    assert!(names.iter().any(|n| n.contains("Inception")), "{result}");
    assert!(names.iter().any(|n| n.contains("Verne film")), "{result}");
    assert!(
        !result.to_string().contains("iptv:2:movie:12")
            && !result.to_string().contains("iptv:3:movie:13")
            && !result.to_string().contains("Other Movie"),
        "{result}"
    );
}

#[tokio::test]
async fn addon_errors_and_invalid_success_bodies_are_not_silent_empty_results() {
    let mut app = fixture();
    app.addons.allow_test_loopback = true;
    let upstream = upstream().await;
    app.db.lock().unwrap().execute("INSERT INTO addons(id,name,manifest_url,manifest,account_id) VALUES(1,'Fixture addon',?1,?2,1)",params![format!("{}/private-token/manifest.json",upstream.url),json!({"id":"fixture","name":"Fixture addon","version":"1.0.0","resources":["stream"],"types":["series"],"catalogs":[]}).to_string()]).unwrap();
    crate::test_support::encrypt_fixture_sources(&app);
    for (mode, code) in [
        (0, "addon_access_denied"),
        (1, "addon_rate_limited"),
        (2, "addon_unavailable"),
        (3, "addon_protocol_invalid"),
        (4, "addon_protocol_invalid"),
    ] {
        upstream.mode.store(mode, Ordering::Relaxed);
        let result = discover(
            &app,
            json!({"type":"series","id":format!("tt1234567:1:{}",mode+1),"only_addons":true}),
        )
        .await;
        let event = &result["events"][0];
        assert_eq!(event["error_code"], code, "{result}");
        assert_eq!(event["error"], account_api::description(code));
        no_diagnostics(&result, &upstream.url);
    }
}

#[tokio::test]
async fn discovery_rejections_are_structured_and_do_not_echo_request_details() {
    use axum::{
        body::{to_bytes, Body},
        http::Request,
    };
    use tower::ServiceExt;
    let app = fixture();
    for body in [
        Value::Null,
        json!({"type":"series","id":"private-token","only_provider_id":"private-password"}),
    ] {
        let (status, error) =
            request(&app, "member-token-1", "POST", "/api/streams", body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(error["error_code"], "invalid_discovery_request");
        no_diagnostics(&error, "fixture.invalid");
    }
    let response = router(app.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/streams")
                .header("authorization", "Bearer member-token-1")
                .header("content-type", "application/json")
                .body(Body::from("{private-password"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let value: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(value["error_code"], "invalid_discovery_request");
    no_diagnostics(&value, "fixture.invalid");
    for query in ["after=-1", "after=abc", "unknown=value"] {
        let (status, error) = request(
            &app,
            "member-token-1",
            "GET",
            &format!("/api/streams/missing?{query}"),
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(error["error_code"], "invalid_discovery_cursor");
    }
    let (status, error) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/streams/missing",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(error["error_code"], "discovery_not_found");
}

async fn set_addon_enabled(app: &crate::App, id: i64, enabled: bool) {
    let (status, _) = request(
        app,
        "member-token-1",
        "PATCH",
        &format!("/api/addons/{id}"),
        json!({ "enabled": enabled }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn encrypted_addon_disable_blocks_late_and_cached_source_publication() {
    use base64::Engine;
    let mut app = fixture();
    let vault=Arc::new(secret_store::Vault::from_json(&json!({"active":"fixture","keys":{"fixture":base64::engine::general_purpose::STANDARD.encode([7u8;32])}}).to_string()).unwrap());
    app.secret_vault = Some(vault.clone());
    app.addons.vault = Some(vault);
    app.addons.allow_test_loopback = true;
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let entering = entered.clone();
    let releasing = release.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/private-token/manifest.json",
        listener.local_addr().unwrap()
    );
    let server = crate::test_support::spawn(async move {
        axum::serve(listener,Router::new().route("/private-token/manifest.json",get(||async {axum::Json(json!({"id":"fixture","name":"Fixture","resources":["stream"],"types":["movie"]}))}))
            .route("/private-token/stream/movie/:id",get(move || {let entered=entering.clone();let release=releasing.clone();async move {entered.notify_one();release.notified().await;axum::Json(json!({"streams":[{"url":"http://media.invalid/private-stream-token.mp4","name":"Fixture source"}]}))}}))).await.unwrap();
    });
    let (_, installed) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/addons",
        json!({"manifest_url":url}),
    )
    .await;
    let addon = installed["id"].as_i64().unwrap();
    let (_, started) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/streams",
        json!({"type":"movie","id":"tt1234567","only_addons":true}),
    )
    .await;
    let path = format!("/api/streams/{}", started["id"].as_str().unwrap());
    tokio::time::timeout(Duration::from_secs(3), entered.notified())
        .await
        .unwrap();
    set_addon_enabled(&app, addon, false).await;
    release.notify_one();
    async fn poll(app: &App, path: &str) -> Value {
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let (_, value) = request(app, "member-token-1", "GET", path, Value::Null).await;
                if value["done"] == true {
                    break value;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap()
    }
    let late = poll(&app, &path).await;
    assert_eq!(late["events"][0]["error_code"], "source_not_found");
    assert!(app.streams.lock().unwrap().is_empty());
    set_addon_enabled(&app, addon, true).await;
    release.notify_one();
    let (_, started) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/streams",
        json!({"type":"movie","id":"tt1234567","only_addons":true}),
    )
    .await;
    let path = format!("/api/streams/{}", started["id"].as_str().unwrap());
    let before = poll(&app, &path).await;
    assert_eq!(before["events"][0]["streams"].as_array().unwrap().len(), 1);
    set_addon_enabled(&app, addon, false).await;
    let after = poll(&app, &path).await;
    assert_eq!(before["events"][0]["seq"], after["events"][0]["seq"]);
    assert_eq!(after["events"][0]["error_code"], "source_not_found");
    assert!(after["events"][0]["streams"].as_array().unwrap().is_empty());
    server.abort();
}

#[tokio::test]
async fn discovery_poll_logs_per_producer_outcomes_without_urls_or_secrets() {
    use axum::{
        body::{to_bytes, Body},
        http::Request,
        response::IntoResponse,
    };
    use tower::ServiceExt;
    use tracing::instrument::WithSubscriber;
    let mut app = fixture();
    app.addons.allow_test_loopback = true;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let task = crate::test_support::spawn(async move {
        axum::serve(
            listener,
            Router::new()
                .route(
                    "/ok/stream/movie/:id",
                    get(|| async {
                        axum::Json(json!({"streams":[{"url":"https://media.invalid/ok.mp4","name":"OK"}]}))
                    }),
                )
                .route(
                    "/empty/stream/movie/:id",
                    get(|| async { axum::Json(json!({"streams":[]})) }),
                )
                .route(
                    "/bad/stream/movie/:id",
                    get(|| async {
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "https://addon.invalid/private-token?api_key=secret-query",
                        )
                            .into_response()
                    }),
                ),
        )
        .await
        .unwrap();
    });
    {
        let db = app.db.lock().unwrap();
        for (id, path) in [(1, "ok"), (2, "empty"), (3, "bad")] {
            db.execute(
                "INSERT INTO addons(id,name,manifest_url,manifest,account_id) VALUES(?1,?2,?3,?4,1)",
                params![
                    id,
                    format!("Addon {id}"),
                    format!("{endpoint}/{path}/manifest.json"),
                    json!({"id":format!("fixture-{id}"),"name":format!("Addon {id}"),"resources":["stream"],"types":["movie"]}).to_string()
                ],
            )
            .unwrap();
        }
    }
    crate::test_support::encrypt_fixture_sources(&app);
    let (status, started) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/streams",
        json!({"type":"movie","id":"tt1234567","only_addons":true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{started}");
    let path = format!("/api/streams/{}", started["id"].as_str().unwrap());
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let (_, poll) = request(&app, "member-token-1", "GET", &path, Value::Null).await;
            if poll["done"] == true {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let (subscriber, captured) = crate::test_support::capture_logs(tracing::Level::INFO);
    let response = router(app.clone())
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(&path)
                .header("authorization", "Bearer member-token-1")
                .body(Body::empty())
                .unwrap(),
        )
        .with_subscriber(subscriber)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let _ = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let logs = captured.text();
    let line = logs
        .lines()
        .find(|line| line.contains("source_discovery") && line.contains("API request completed"))
        .expect(&logs);
    for fact in [
        "producer_outcomes=",
        "addon:1=ok(1)",
        "addon:2=empty(0)",
        "addon:3=error(0)",
        "producers_ok=1",
        "producers_empty=1",
        "producers_timeout=0",
        "producers_error=1",
        "producer_streams=1",
    ] {
        assert!(line.contains(fact), "missing {fact} in {line}");
    }
    for secret in [
        "http",
        "://",
        "127.0.0.1",
        "addon.invalid",
        "private-token",
        "api_key",
        "secret-query",
        "media.invalid",
    ] {
        assert!(!logs.contains(secret), "log leaked {secret}: {logs}");
    }
    task.abort();
}
