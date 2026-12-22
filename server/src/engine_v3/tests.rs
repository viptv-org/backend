use crate::{auth_integration_tests::fixture, test_support::request, *};

#[test]
fn an_imdb_episode_lookup_names_its_parent_title() {
    assert_eq!(
        super::catalog::episode_parent("tt13293588:3:4"),
        Some("tt13293588")
    );
    assert_eq!(super::catalog::episode_parent("tt13293588"), None);
    for id in [
        "kitsu:123:4",
        "simkl:anime:40:2",
        "tt13293588:3",
        "tt13293588:3:4:5",
        "ttabc:3:4",
        "tt:3:4",
    ] {
        assert_eq!(super::catalog::episode_parent(id), None, "{id}");
    }
}

#[test]
fn remote_projection_preserves_episode_identity_and_keeps_progress_in_library() {
    let value = json!({"id":"tt123:2:4","type":"series","name":"Episode","season":2,"episode":4,"position":30,"duration":60});
    let provider = super::projection::card(&value, "addon:1").unwrap();
    let episode = provider.identity.episode.unwrap();
    assert_eq!(episode.season, Some(2));
    assert_eq!(episode.episode, 4);
    assert_eq!(provider.progress, None);
    assert_eq!(
        super::projection::card(&value, "library").unwrap().progress,
        Some(0.5)
    );
    let oversized = json!({"id":"x".repeat(513),"type":"movie","name":"Invalid"});
    assert!(super::projection::card(&oversized, "addon:1").is_none());
}

#[tokio::test]
async fn detail_rejects_a_provider_response_for_a_different_title() {
    let mock = axum::Router::new().route(
        "/meta/movie/tt123.json",
        axum::routing::get(|| async {
            axum::Json(json!({"meta":{"id":"tt999","type":"movie","name":"Wrong title"}}))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = crate::test_support::spawn(async move { axum::serve(listener, mock).await.unwrap() });
    let mut app = fixture();
    app.addons.allow_test_loopback = true;
    let manifest =
        json!({"id":"test","name":"Test","version":"1","resources":["meta"],"types":["movie"]});
    app.db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO addons(name,manifest_url,manifest,account_id) VALUES('Test',?1,?2,1)",
            params![
                format!("http://{address}/manifest.json"),
                manifest.to_string()
            ],
        )
        .unwrap();
    crate::test_support::encrypt_fixture_sources(&app);
    let (status, body) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/meta/movie/tt123",
        json!({}),
    )
    .await;
    server.abort();
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert!(!body.to_string().contains("Wrong title"));
}

#[tokio::test]
async fn bootstrap_has_prepared_home_without_per_card_requests() {
    let app = fixture();
    let (identity_status, identity) =
        request(&app, "member-token-1", "GET", "/api/auth/me", json!({})).await;
    assert_eq!(identity_status, StatusCode::OK, "identity: {identity}");
    let (status, body) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/bootstrap",
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["contract_version"], 3);
    assert_eq!(body["home"]["scope"]["profile_id"], "1");
    assert_eq!(body["home"]["rows"][0]["id"], "continue");
    assert!(body["identity"]["profiles"].is_array());
}

#[tokio::test]
async fn home_add_on_rows_say_their_type_and_name_the_add_on_only_on_a_clash() {
    let mut app = fixture();
    app.addons.allow_test_loopback = true;
    let cinemeta = json!({"id":"cinemeta","name":"Cinemeta","resources":["catalog"],"types":["movie","series"],
        "catalogs":[{"id":"top","name":"Popular","type":"movie"},{"id":"top","name":"Popular","type":"series"}]});
    let other = json!({"id":"other","name":"Torrentio","resources":["catalog"],"types":["movie"],
        "catalogs":[{"id":"popular","name":"Popular","type":"movie"},{"id":"new","name":"New Movies","type":"movie"}]});
    {
        let db = app.db.lock().unwrap();
        for (id, manifest) in [(1, &cinemeta), (2, &other)] {
            db.execute("INSERT INTO addons(id,name,manifest_url,manifest,account_id) VALUES(?1,?2,?3,?4,1)",
                params![id, manifest["name"].as_str().unwrap(), format!("http://127.0.0.1:9/{id}/manifest.json"), manifest.to_string()]).unwrap();
        }
    }
    crate::test_support::encrypt_fixture_sources(&app);
    let (status, body) = request(&app, "member-token-1", "PUT", "/api/profiles/1/integrations",
        json!({"revision":0,"browsing_plugin":"stremio","assignments":[
            {"connection_id":"addon:1","enabled":["Discovery"]},
            {"connection_id":"addon:2","enabled":["Discovery"]}]})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, home) = request(&app, "member-token-1", "GET", "/api/profiles/1/home", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{home}");
    let titles = home["rows"].as_array().unwrap().iter()
        .map(|row| (row["id"].as_str().unwrap().to_owned(), row["title"].as_str().unwrap().to_owned()))
        .collect::<Vec<_>>();
    let expected = [
        ("continue", "Continue Watching"),
        ("favorites", "My List"),
        ("addon:1:movie:top", "Popular Movies · Cinemeta"),
        ("addon:1:series:top", "Popular Series"),
        ("addon:2:movie:popular", "Popular Movies · Torrentio"),
        ("addon:2:movie:new", "New Movies"),
    ].map(|(id, title)| (id.to_owned(), title.to_owned()));
    assert_eq!(titles, expected);
}

#[tokio::test]
async fn home_catalog_rows_carry_the_selector_their_catalog_requires() {
    use axum::routing::get;
    let mock = axum::Router::new()
        .route("/catalog/movie/top.json", get(|| async {
            axum::Json(json!({"metas":[{"id":"tt1","type":"movie","name":"Popular one"}]}))
        }))
        .route("/catalog/movie/year/:extras", get(
            |axum::extract::Path(extras): axum::extract::Path<String>| async move {
                if extras.trim_end_matches(".json") != "genre=2020" {
                    return Err(StatusCode::BAD_REQUEST);
                }
                Ok(axum::Json(json!({"metas":[{"id":"tt2","type":"movie","name":"New one"}]})))
            },
        ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = crate::test_support::spawn(async move { axum::serve(listener, mock).await.unwrap() });
    let mut app = fixture();
    app.addons.allow_test_loopback = true;
    let cinemeta = json!({"id":"cinemeta","name":"Cinemeta","version":"1","resources":["catalog"],"types":["movie","series"],
        "catalogs":[
            {"id":"top","name":"Popular","type":"movie"},
            {"id":"year","name":"New","type":"movie","extra":[{"name":"genre","isRequired":true,"options":["2020","2019"]}]},
            {"id":"last-videos","name":"Last videos","type":"series","extra":[{"name":"lastVideosIds","isRequired":true,"options":[]}]},
            {"id":"calendar-videos","name":"Calendar videos","type":"series","extra":[{"name":"calendarVideosIds","isRequired":true,"optionsLimit":0}]}
        ]});
    app.db.lock().unwrap().execute(
        "INSERT INTO addons(id,name,manifest_url,manifest,account_id) VALUES(1,'Cinemeta',?1,?2,1)",
        params![format!("http://{address}/manifest.json"), cinemeta.to_string()],
    ).unwrap();
    crate::test_support::encrypt_fixture_sources(&app);
    let (status, saved) = request(&app, "member-token-1", "PUT", "/api/profiles/1/integrations",
        json!({"revision":0,"browsing_plugin":"stremio","assignments":[
            {"connection_id":"addon:1","enabled":["Discovery"]}]})).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let (status, home) = request(&app, "member-token-1", "GET", "/api/profiles/1/home", Value::Null).await;
    server.abort();
    assert_eq!(status, StatusCode::OK, "{home}");
    let rows = home["rows"].as_array().unwrap();
    let ids = rows.iter().map(|row| row["id"].as_str().unwrap()).collect::<Vec<_>>();
    assert_eq!(ids, ["continue", "favorites", "addon:1:movie:top", "addon:1:movie:year"], "{home}");
    assert!(rows.iter().all(|row| row["state"] != "Failed"), "a row that can never load must not exist: {home}");
    let year = &rows[3];
    assert_eq!(year["state"], "Ready", "{home}");
    assert_eq!(year["cards"][0]["title"], "New one", "{home}");
    let selection = year["browse"]["query"].as_array().unwrap().iter()
        .find(|value| value["id"] == "genre")
        .expect("the row's browse action carries the selector its catalog requires");
    assert_eq!(selection["values"], json!(["2020"]));
}

#[tokio::test]
async fn home_rejects_cross_profile_access() {
    let app = fixture();
    let (status, _) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/profiles/2/home",
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn bootstrap_returns_without_waiting_for_a_slow_metadata_upstream() {
    use axum::routing::get;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = Arc::new(AtomicUsize::new(0));
    let answered = Arc::new(AtomicUsize::new(0));
    let upstream = Arc::new(tokio::sync::Semaphore::new(0));
    let counted = calls.clone();
    let responded = answered.clone();
    let held = upstream.clone();
    let mock = axum::Router::new()
        .route(
            "/1/catalog/movie/top.json",
            get(|| async {
                axum::Json(json!({"metas":[{"id":"tt1","type":"movie","name":"Popular one","background":"https://images.example/tt1.png"}]}))
            }),
        )
        .route(
            "/1/meta/movie/tt1.json",
            get(move || {
                let calls = counted.clone();
                let answered = responded.clone();
                let held = held.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    let _ = held.acquire().await;
                    answered.fetch_add(1, Ordering::SeqCst);
                    axum::Json(json!({"meta":{"id":"tt1","type":"movie","name":"Popular one"}}))
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = crate::test_support::spawn(async move { axum::serve(listener, mock).await.unwrap() });
    let mut app = fixture();
    app.addons.allow_test_loopback = true;
    app.home_enrichment_deadline = Duration::from_secs(600);
    app.addons.page_deadline = Duration::from_secs(600);
    {
        let db = app.db.lock().unwrap();
        let manifest = json!({"id":"cinemeta","name":"Cinemeta","version":"1","resources":["catalog","meta"],"types":["movie"],"catalogs":[{"id":"top","name":"Popular","type":"movie"}]});
        db.execute(
            "INSERT INTO addons(id,name,manifest_url,manifest,account_id) VALUES(1,'Cinemeta',?1,?2,1)",
            params![format!("http://{address}/1/manifest.json"), manifest.to_string()],
        )
        .unwrap();
    }
    crate::test_support::encrypt_fixture_sources(&app);
    let (status, saved) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/integrations",
        json!({"revision":0,"browsing_plugin":"stremio","assignments":[
            {"connection_id":"addon:1","enabled":["Discovery","Metadata"]}
        ]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let mut body = Value::Null;
    for _ in 0..3 {
        let (status, response) =
            request(&app, "member-token-1", "GET", "/api/bootstrap", json!({})).await;
        assert_eq!(status, StatusCode::OK, "{response}");
        assert_eq!(
            answered.load(Ordering::SeqCst),
            0,
            "bootstrap waited for a metadata upstream that has not answered"
        );
        crate::test_support::eventually("the background enrichment holds the only metadata fetch", async || {
            (app.addons.fetches_in_flight() == 1).then_some(())
        })
        .await;
        body = response;
    }
    let row = body["home"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "addon:1:movie:top")
        .expect("the catalog row is present");
    assert_eq!(row["cards"][0]["title"], "Popular one", "{row}");
    assert_eq!(
        app.home_enrichment.lock().unwrap().len(),
        1,
        "exactly one background enrichment is in flight across three bootstraps"
    );
    upstream.close();
    crate::test_support::eventually("the in-flight guard is released once the background enrichment ends", async || {
        app.home_enrichment.lock().unwrap().is_empty().then_some(())
    })
    .await;
    let fetched = calls.load(Ordering::SeqCst);
    assert!(
        (1..=2).contains(&fetched),
        "at most the cancelled inline fetch plus one background fetch reach the upstream, got {fetched}"
    );
    let (status, response) = request(&app, "member-token-1", "GET", "/api/bootstrap", json!({})).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        fetched,
        "the background enrichment cached the metadata for the next bootstrap"
    );
    assert!(app.home_enrichment.lock().unwrap().is_empty());
    server.abort();
}

#[tokio::test]
async fn profile_configuration_is_scoped_and_rejects_stale_updates() {
    let app = fixture();
    let (status, first) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/profiles/1/integrations",
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let update = json!({"revision":0,"browsing_plugin":"stremio","assignments":[]});
    let (status, saved) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/integrations",
        update.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["configuration"]["scope"]["revision"], 1);
    let (status, _) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/integrations",
        update,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = request(
        &app,
        "member-token-2",
        "GET",
        "/api/profiles/1/integrations",
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn paired_device_can_change_selected_profile_integrations_but_not_restricted_or_other_profiles(
) {
    let app = fixture();
    app.db
        .lock()
        .unwrap()
        .execute("UPDATE auth_sessions SET kind='device' WHERE id='s1'", [])
        .unwrap();
    let update = json!({"revision":0,"browsing_plugin":"stremio","assignments":[]});
    let (status, body) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/integrations",
        update.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["configuration"]["scope"]["revision"], 1);
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "PUT",
            "/api/profiles/2/integrations",
            update.clone()
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    app.db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO kids_profiles(profile_id,enabled,max_age,revision) VALUES(1,1,12,1)",
            [],
        )
        .unwrap();
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "PUT",
            "/api/profiles/1/integrations",
            json!({"revision":1,"browsing_plugin":"stremio","assignments":[]})
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn bootstrap_advertises_m3u_only_with_live_runtime_and_credential_vault() {
    use base64::Engine;
    for vault_available in [false, true] {
        let mut app = fixture();
        app.secret_vault = if vault_available {
            Some(std::sync::Arc::new(crate::secret_store::Vault::from_json(
            &json!({"active":"test","keys":{"test":base64::engine::general_purpose::STANDARD.encode([7u8;32])}}).to_string()).unwrap()))
        } else {
            None
        };
        let (status, body) = request(
            &app,
            "member-token-1",
            "GET",
            "/api/bootstrap",
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let descriptor = body["integrations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == "m3u");
        assert_eq!(
            descriptor.is_some(),
            vault_available && cfg!(feature = "live-runtime")
        );
        if let Some(descriptor) = descriptor {
            assert_eq!(descriptor["capabilities"], json!(["LiveTv", "Sources"]));
            assert!(descriptor["locations"]
                .as_array()
                .unwrap()
                .contains(&json!("Server")));
            assert!(!descriptor["capabilities"]
                .as_array()
                .unwrap()
                .contains(&json!("Metadata")));
        }
    }
}

#[tokio::test]
async fn delayed_metadata_is_cached_under_its_original_addon_revision() {
    let app = fixture();
    let lease = ResourceLease {
        policy_revision: 0,
        principal: auth::Principal::Account {
            account_id: 1,
            profile_id: Some(1),
            role: "owner".into(),
            session_id: Some("s1".into()),
        },
        session_id: Some("s1".into()),
    };
    let app = app.with_lease(lease.clone());
    let original_revision = app.addons.revision().unwrap();
    let card = super::projection::card(
        &json!({"id":"opaque","type":"movie","name":"Fixture"}),
        "stremio",
    )
    .unwrap();
    let mut delayed = card.clone();
    delayed.logo = Some("https://images.example/stale.png".into());
    app.db.lock().unwrap().execute("INSERT INTO addon_config_revisions(account_id,revision) VALUES(1,?1) ON CONFLICT(account_id) DO UPDATE SET revision=excluded.revision",["1".repeat(32)]).unwrap();
    super::source_integrations::cache_card_at(&app, &lease, 0, &original_revision, delayed);
    let mut cards = vec![card];
    super::source_integrations::merge_cached(&app, &lease, 0, &mut cards);
    assert!(cards[0].logo.is_none());
    let mut current = cards[0].clone();
    current.logo = Some("https://images.example/fresh.png".into());
    super::source_integrations::cache_card_at(
        &app,
        &lease,
        0,
        &app.addons.revision().unwrap(),
        current,
    );
    super::source_integrations::merge_cached(&app, &lease, 0, &mut cards);
    assert_eq!(
        cards[0].logo.as_deref(),
        Some("https://images.example/fresh.png")
    );
}

#[tokio::test]
async fn legacy_simkl_browsing_plugin_is_stored_as_stremio() {
    let app = fixture();
    let (status, saved) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/integrations",
        json!({"revision": 0, "browsing_plugin": "simkl", "assignments": []}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["configuration"]["browsing_plugin"], "stremio");
    let (status, integrations) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/profiles/1/integrations",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{integrations}");
    assert_eq!(integrations["configuration"]["browsing_plugin"], "stremio");
}

#[tokio::test]
async fn stremio_detail_prefers_simkl_imdb_recommendations() {
    use axum::routing::get;
    let addon = axum::Router::new()
        .route(
            "/meta/movie/tt123.json",
            get(|| async {
                axum::Json(json!({"meta":{
                    "id":"tt123","type":"movie","name":"Fixture Movie",
                    "genres":["Action"]
                }}))
            }),
        )
        .route(
            "/catalog/movie/top/:extras",
            get(|| async { axum::Json(json!({"metas":[{"id":"tt999","type":"movie","name":"Genre fallback"}]})) }),
        );
    let simkl = axum::Router::new()
        .route(
            "/redirect",
            get(|axum::extract::Query(query): axum::extract::Query<HashMap<String, String>>| async move {
                use axum::response::IntoResponse;
                let _ = query;
                (
                    StatusCode::MOVED_PERMANENTLY,
                    [(axum::http::header::LOCATION, "https://simkl.com/movies/42/fixture-movie")],
                )
                    .into_response()
            }),
        )
        .route(
            "/movies/42",
            get(|| async {
                axum::Json(json!({"title":"Fixture Movie","ids":{"simkl":42,"imdb":"tt123"},
                    "users_recommendations":[{"title":"Recommended","type":"movie","ids":{"simkl":7,"imdb":"tt7654321"}}]}))
            }),
        );
    let addon_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addon_address = addon_listener.local_addr().unwrap();
    let addon_task = crate::test_support::spawn(async move { axum::serve(addon_listener, addon).await.unwrap() });
    let simkl_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let simkl_address = simkl_listener.local_addr().unwrap();
    let simkl_task = crate::test_support::spawn(async move { axum::serve(simkl_listener, simkl).await.unwrap() });
    let mut app = fixture();
    app.addons.allow_test_loopback = true;
    app.simkl = Arc::new(crate::simkl::Service::fixture_public(&format!("http://{simkl_address}")));
    let manifest = json!({"id":"cinemeta","name":"Cinemeta","version":"1","resources":["catalog","meta"],"types":["movie"],
        "catalogs":[{"id":"top","name":"Top","type":"movie","extra":[{"name":"genre","options":["Action"]}]}]});
    app.db.lock().unwrap().execute(
        "INSERT INTO addons(id,name,manifest_url,manifest,account_id) VALUES(1,'Cinemeta',?1,?2,1)",
        params![format!("http://{addon_address}/manifest.json"), manifest.to_string()],
    ).unwrap();
    crate::test_support::encrypt_fixture_sources(&app);
    let (status, detail) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/meta/movie/tt123",
        Value::Null,
    )
    .await;
    addon_task.abort();
    simkl_task.abort();
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["recommendations"][0]["identity"]["id"], "tt7654321", "{detail}");
    assert!(!detail["recommendations"].as_array().unwrap().iter().any(|card| card["identity"]["id"] == "tt999"), "{detail}");
}

#[tokio::test]
async fn stremio_detail_falls_back_to_genre_catalog_without_simkl_recommendations() {
    use axum::routing::get;
    let addon = axum::Router::new()
        .route(
            "/meta/movie/tt123.json",
            get(|| async {
                axum::Json(json!({"meta":{
                    "id":"tt123","type":"movie","name":"Fixture Movie",
                    "genres":["Action"]
                }}))
            }),
        )
        .route(
            "/catalog/movie/top/:extras",
            get(|axum::extract::Path(extras): axum::extract::Path<String>| async move {
                if !extras.contains("genre=Action") {
                    return Err(StatusCode::BAD_REQUEST);
                }
                Ok(axum::Json(json!({"metas":[{"id":"tt999","type":"movie","name":"Genre fallback"}]})))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = crate::test_support::spawn(async move { axum::serve(listener, addon).await.unwrap() });
    let mut app = fixture();
    app.addons.allow_test_loopback = true;
    app.simkl = Arc::new(crate::simkl::Service::unconfigured());
    let manifest = json!({"id":"cinemeta","name":"Cinemeta","version":"1","resources":["catalog","meta"],"types":["movie"],
        "catalogs":[{"id":"top","name":"Top","type":"movie","extra":[{"name":"genre","options":["Action"]}]}]});
    app.db.lock().unwrap().execute(
        "INSERT INTO addons(id,name,manifest_url,manifest,account_id) VALUES(1,'Cinemeta',?1,?2,1)",
        params![format!("http://{address}/manifest.json"), manifest.to_string()],
    ).unwrap();
    crate::test_support::encrypt_fixture_sources(&app);
    let (status, detail) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/meta/movie/tt123",
        Value::Null,
    )
    .await;
    task.abort();
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["recommendations"][0]["identity"]["id"], "tt999", "{detail}");
}
