use crate::{auth_integration_tests::fixture, test_support::request, *};
use std::sync::atomic::{AtomicUsize, Ordering};
fn uri(values: Value, extras: Option<Value>, genre: Option<&str>, addon: i64, catalog: &str, skip: usize) -> String {
    let mut pairs=url::form_urlencoded::Serializer::new(String::new());
    pairs.append_pair("type","movie").append_pair("addon_id",&addon.to_string()).append_pair("catalog",catalog).append_pair("skip",&skip.to_string()).append_pair("values",&values.to_string());
    if let Some(extras)=extras {pairs.append_pair("extras",&extras.to_string());}
    if let Some(genre)=genre {pairs.append_pair("genre",genre);}
    format!("/api/discover?{}",pairs.finish())
}
#[tokio::test]
async fn discovery_multi_choices_preserve_controls_owner_and_validate_before_provider_io() {
    let reads=Arc::new(AtomicUsize::new(0));
    let seen=Arc::new(Mutex::new(Vec::new()));
    let (count,paths)=(reads.clone(),seen.clone());
    let mock=Router::new().fallback(move |method:axum::http::Method,url:axum::http::Uri| {
        let (count,paths)=(count.clone(),paths.clone());
        async move {
            if !crate::test_support::is_port_probe(&method,url.path()) {count.fetch_add(1,Ordering::SeqCst);paths.lock().unwrap().push(url.path().to_owned());}
            axum::Json(json!({"metas":[{"id":"tt1234567","type":"movie","name":"Film"}]}))
        }
    });
    let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address=listener.local_addr().unwrap();
    let server=crate::test_support::spawn(async move {axum::serve(listener,mock).await.unwrap()});
    crate::test_support::send_port_probe(address).await;
    let mut app=fixture();app.addons.allow_test_loopback=true;
    let manifest=json!({"id":"fixture","name":"Friendly provider","resources":["catalog","meta"],"types":["movie"],"catalogs":[{"id":"top","name":"Popular","type":"movie","extra":[{"name":"genre","isRequired":true,"optionsLimit":2,"options":["A&B","C,D","Comedy"]},{"name":"sort","isRequired":true,"options":["rating","year"]},{"name":"skip"}]}]});
    {
        let db=app.db.lock().unwrap();
        for (id,account) in [(1,1),(2,2)] {
            db.execute("INSERT INTO addons(id,name,manifest_url,manifest,account_id) VALUES(?1,'Friendly provider',?2,?3,?4)",params![id,format!("http://{address}/manifest.json"),manifest.to_string(),account]).unwrap();
        }
    }
    crate::test_support::encrypt_fixture_sources(&app);
    let(status,body)=request(&app,"member-token-1","PUT","/api/profiles/1/integrations",json!({"revision":0,"browsing_plugin":"stremio","assignments":[{"connection_id":"addon:1","enabled":["Metadata","Discovery"]}]})).await;
    assert_eq!(status,StatusCode::OK,"{body}");
    let(status,controls)=request(&app,"member-token-1","GET","/api/discovery-controls?type=movie",Value::Null).await;
    assert_eq!(status,StatusCode::OK,"{controls}");
    let catalog=&controls["catalogs"][0];
    assert_eq!(catalog["connection_name"],"Friendly provider");
    assert_eq!(catalog["controls"][0]["kind"],"MultiChoice");
    assert_eq!(catalog["controls"][0]["required"],true);
    assert_eq!(catalog["controls"][0]["maximum_selections"],2);
    assert_eq!(catalog["controls"][1]["required"],true);
    assert_eq!(reads.load(Ordering::SeqCst),0);
    let values=json!([{"id":"genre","values":["A&B","C,D"]}]);
    let sort=Some(json!({"sort":"year"}));
    let(status,page)=request(&app,"member-token-1","GET",&uri(values.clone(),sort.clone(),None,1,"top",24),Value::Null).await;
    assert_eq!(status,StatusCode::OK,"{page}");assert_eq!(page["next_cursor"],"25");
    assert_eq!(page["cards"][0]["metadata_origin"]["connection_id"],"addon:1");
    assert_eq!(reads.load(Ordering::SeqCst),1);
    assert!(seen.lock().unwrap()[0].contains("skip=24&genre=A%26B&genre=C%2CD&sort=year"));
    let(status,page)=request(&app,"member-token-1","GET",&uri(values.clone(),sort.clone(),None,1,"top",25),Value::Null).await;
    assert_eq!(status,StatusCode::OK,"{page}");assert_eq!(page["next_cursor"],"26");
    assert_eq!(reads.load(Ordering::SeqCst),2);
    let mut variants=Vec::new();
    variants.push(uri(values.clone(),sort.clone(),Some("Comedy"),1,"top",0));
    variants.push(uri(values.clone(),sort.clone(),None,2,"top",0));
    variants.push(uri(values.clone(),sort.clone(),None,1,"foreign",0));
    variants.push(uri(values.clone(),None,None,1,"top",0));
    for values in [json!([]),json!([{"id":"genre","values":["A&B","C,D","Comedy"]}]),json!([{"id":"genre","values":["A&B","A&B"]}]),json!([{"id":"genre","values":["A&B"]},{"id":"genre","values":["C,D"]}]),json!([{"id":"foreign","values":["x"]}])] {
        variants.push(uri(values,sort.clone(),None,1,"top",0));
    }
    for uri in variants {let(status,_)=request(&app,"member-token-1","GET",&uri,Value::Null).await;assert_eq!(status,StatusCode::BAD_REQUEST,"{uri}");}
    assert_eq!(reads.load(Ordering::SeqCst),2,"invalid queries must never fetch");
    let(status,_)=request(&app,"member-token-1","GET",&uri(json!([]),sort,Some("Comedy"),1,"top",0),Value::Null).await;
    assert_eq!(status,StatusCode::OK);assert_eq!(reads.load(Ordering::SeqCst),3,"old scalar request remains one fetch");
    server.abort();
}
#[tokio::test]
async fn simkl_never_silently_ignores_array_filters_or_malformed_values() {
    let app=fixture();
    for values in ["{}","[{}]","[{\"id\":\"genre\",\"values\":[\"drama\"]}]"] {
        let query=url::form_urlencoded::Serializer::new(String::new()).append_pair("type","movie").append_pair("values",values).finish();
        let(status,_)=request(&app,"member-token-1","GET",&format!("/api/discover?{query}"),Value::Null).await;
        assert_eq!(status,StatusCode::BAD_REQUEST);
    }
}
#[tokio::test]
async fn discovery_catalogs_carry_the_home_row_title_computed_over_every_type() {
    let mut app=fixture();app.addons.allow_test_loopback=true;
    let manifest=json!({"id":"fixture","name":"Friendly provider","resources":["catalog","meta"],"types":["movie","series"],"catalogs":[{"id":"top","name":"Popular","type":"movie"},{"id":"odd","name":"Popular","type":"Movies"},{"id":"shows","name":"Popular","type":"series"},{"id":"new","name":"New Releases","type":"movie"}]});
    {
        let db=app.db.lock().unwrap();
        db.execute("INSERT INTO addons(id,name,manifest_url,manifest,account_id) VALUES(1,'Friendly provider','http://127.0.0.1:1/manifest.json',?1,1)",params![manifest.to_string()]).unwrap();
    }
    crate::test_support::encrypt_fixture_sources(&app);
    let(status,body)=request(&app,"member-token-1","PUT","/api/profiles/1/integrations",json!({"revision":0,"browsing_plugin":"stremio","assignments":[{"connection_id":"addon:1","enabled":["Metadata","Discovery"]}]})).await;
    assert_eq!(status,StatusCode::OK,"{body}");
    let(status,controls)=request(&app,"member-token-1","GET","/api/discovery-controls?type=movie",Value::Null).await;
    assert_eq!(status,StatusCode::OK,"{controls}");
    let catalogs=controls["catalogs"].as_array().unwrap();
    assert_eq!(catalogs.len(),2);
    assert_eq!(catalogs[0]["name"],"Popular");
    assert_eq!(catalogs[0]["title"],"Popular Movies · Friendly provider");
    assert_eq!(catalogs[1]["title"],"New Releases Movies");
    let(status,controls)=request(&app,"member-token-1","GET","/api/discovery-controls?type=series",Value::Null).await;
    assert_eq!(status,StatusCode::OK,"{controls}");
    assert_eq!(controls["catalogs"][0]["title"],"Popular Series");
}

#[tokio::test]
async fn dynamic_addon_catalog_types_expose_anime_and_custom_types_without_search_control() {
    use axum::routing::get;
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let paths = seen.clone();
    let mock = Router::new()
        .route("/", axum::routing::any(|| async { "ok" }))
        .route(
            "/catalog/anime/aiometadata.anime.trending.json",
            get({
                let paths = paths.clone();
                move || {
                    let paths = paths.clone();
                    async move {
                        paths
                            .lock()
                            .unwrap()
                            .push("/catalog/anime/aiometadata.anime.trending.json".into());
                        axum::Json(json!({
                            "metas": [
                                {"id": "mal:52991", "type": "anime", "name": "Frieren"}
                            ]
                        }))
                    }
                }
            }),
        )
        .route(
            "/catalog/anime/aiometadata.anime.trending/:extras",
            get({
                let paths = paths.clone();
                move |axum::extract::Path(extras): axum::extract::Path<String>| {
                    let paths = paths.clone();
                    async move {
                        paths.lock().unwrap().push(format!(
                            "/catalog/anime/aiometadata.anime.trending/{extras}"
                        ));
                        axum::Json(json!({
                            "metas": [
                                {"id": "mal:52991", "type": "anime", "name": "Frieren"}
                            ]
                        }))
                    }
                }
            }),
        )
        .route(
            "/catalog/movie/aiometadata.movie.popular/:extras",
            get(|| async { axum::Json(json!({"metas": []})) }),
        )
        .route(
            "/catalog/documentary/aiometadata.docs.json",
            get({
                let paths = paths.clone();
                move || {
                    let paths = paths.clone();
                    async move {
                        paths
                            .lock()
                            .unwrap()
                            .push("/catalog/documentary/aiometadata.docs.json".into());
                        axum::Json(json!({
                            "metas": [
                                {"id": "tt9990001", "type": "movie", "name": "Planet Doc"}
                            ]
                        }))
                    }
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = crate::test_support::spawn(async move { axum::serve(listener, mock).await.unwrap() });
    crate::test_support::send_port_probe(address).await;

    let mut app = fixture();
    app.addons.allow_test_loopback = true;
    let manifest = json!({
        "id": "aiometadata.fixture",
        "name": "AIOMetadata",
        "resources": ["catalog", "meta"],
        "types": ["movie", "series", "anime", "documentary"],
        "catalogs": [
            {"id": "aiometadata.movie.popular", "name": "Popular Movies", "type": "movie", "extra": [{"name": "search"}, {"name": "genre", "options": ["Action"]}]},
            {"id": "aiometadata.anime.trending", "name": "Trending Anime", "type": "anime", "extra": [{"name": "search"}, {"name": "genre", "options": ["Fantasy", "Drama"]}, {"name": "skip"}]},
            {"id": "aiometadata.docs", "name": "Featured", "type": "documentary"}
        ]
    });
    {
        let db = app.db.lock().unwrap();
        db.execute(
            "INSERT INTO addons(id,name,manifest_url,manifest,account_id) VALUES(1,'AIOMetadata',?1,?2,1)",
            params![format!("http://{address}/manifest.json"), manifest.to_string()],
        )
        .unwrap();
    }
    crate::test_support::encrypt_fixture_sources(&app);
    let (status, body) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/integrations",
        json!({
            "revision": 0,
            "browsing_plugin": "stremio",
            "assignments": [
                {"connection_id": "addon:1", "enabled": ["Metadata", "Discovery", "Search"]}
            ]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, controls) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/discovery-controls?type=anime",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{controls}");
    assert_eq!(controls["media_types"], json!(["movie", "anime", "documentary"]));
    assert_eq!(controls["filters"]["availability"], "Available");
    assert_eq!(controls["search"]["availability"], "Available");

    let top_controls = controls["controls"].as_array().unwrap();
    assert!(
        top_controls.iter().all(|c| c["id"] != "search"),
        "Discover controls must not emit a search control: {controls}"
    );
    let type_control = top_controls
        .iter()
        .find(|c| c["id"] == "type")
        .expect("type control present");
    assert_eq!(
        type_control["choices"],
        json!([
            {"value": "movie", "label": "Movies"},
            {"value": "anime", "label": "Anime"},
            {"value": "documentary", "label": "Documentary"}
        ])
    );

    let catalogs = controls["catalogs"].as_array().unwrap();
    assert_eq!(catalogs.len(), 1, "{controls}");
    assert_eq!(catalogs[0]["id"], "aiometadata.anime.trending");
    assert_eq!(catalogs[0]["type"], "anime");
    assert_eq!(catalogs[0]["addon_id"], 1);
    assert!(
        catalogs[0]["controls"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["id"] != "search"),
        "Catalog controls must keep search separate from Discover facets: {controls}"
    );
    assert!(
        catalogs[0]["controls"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == "genre"),
        "Non-search catalog facets remain present: {controls}"
    );

    let (status, page) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/discover?type=anime&addon_id=1&catalog=aiometadata.anime.trending",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["cards"][0]["identity"]["id"], "mal:52991");
    assert_eq!(page["cards"][0]["identity"]["kind"], "anime");
    assert_eq!(page["cards"][0]["title"], "Frieren");
    assert_eq!(page["cards"][0]["view"]["metadata_parts"][0], "Anime");

    let (status, doc_controls) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/discovery-controls?type=documentary",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{doc_controls}");
    assert_eq!(doc_controls["catalogs"][0]["id"], "aiometadata.docs");
    assert_eq!(doc_controls["catalogs"][0]["type"], "documentary");

    let (status, doc_page) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/discover?type=documentary",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{doc_page}");
    assert_eq!(doc_page["cards"][0]["title"], "Planet Doc");

    let (status, search_page) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/search?query=Frieren",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{search_page}");
    let anime_row = search_page["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "addon:1:anime:aiometadata.anime.trending")
        .unwrap_or_else(|| panic!("anime search row missing: {search_page}"));
    assert_eq!(anime_row["state"], "Ready");
    assert_eq!(anime_row["cards"][0]["title"], "Frieren");

    let (status, all_search) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/discover?type=all&search=Frieren",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{all_search}");
    assert!(
        all_search["cards"]
            .as_array()
            .unwrap()
            .iter()
            .any(|card| card["identity"]["id"] == "mal:52991" && card["identity"]["kind"] == "anime"),
        "all-types discover search must include dynamic addon types: {all_search}"
    );

    let (status, bad) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/discovery-controls?type=bad/type",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");

    server.abort();
}

#[tokio::test]
async fn anime_only_addon_defaults_discovery_controls_without_hardcoding_movie_or_series() {
    let mut app = fixture();
    app.addons.allow_test_loopback = true;
    let manifest = json!({
        "id": "anime.only",
        "name": "Anime Addon",
        "resources": ["catalog"],
        "types": ["anime"],
        "catalogs": [
            {"id": "seasonal", "name": "Seasonal", "type": "anime"}
        ]
    });
    {
        let db = app.db.lock().unwrap();
        db.execute(
            "INSERT INTO addons(id,name,manifest_url,manifest,account_id) VALUES(1,'Anime Addon','http://127.0.0.1:1/manifest.json',?1,1)",
            params![manifest.to_string()],
        )
        .unwrap();
    }
    crate::test_support::encrypt_fixture_sources(&app);
    let (status, body) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/integrations",
        json!({
            "revision": 0,
            "browsing_plugin": "stremio",
            "assignments": [
                {"connection_id": "addon:1", "enabled": ["Discovery"]}
            ]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, controls) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/discovery-controls",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{controls}");
    assert_eq!(controls["media_types"], json!(["anime"]));
    assert_eq!(controls["catalogs"].as_array().unwrap().len(), 1);
    assert_eq!(controls["catalogs"][0]["id"], "seasonal");
    assert_eq!(controls["catalogs"][0]["type"], "anime");

    let (status, movie_probe) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/discovery-controls?type=movie",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{movie_probe}");
    assert_eq!(movie_probe["media_types"], json!(["anime"]));
    assert_eq!(movie_probe["catalogs"], json!([]));
}

#[tokio::test]
async fn discovery_controls_filter_non_browsable_catalogs_while_search_keeps_search_only_catalogs() {
    use axum::routing::get;
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let paths = seen.clone();
    let mock = Router::new()
        .route("/", axum::routing::any(|| async { "ok" }))
        .route(
            "/catalog/movie/search.movie/:extras",
            get({
                let paths = paths.clone();
                move |axum::extract::Path(extras): axum::extract::Path<String>| {
                    let paths = paths.clone();
                    async move {
                        paths
                            .lock()
                            .unwrap()
                            .push(format!("/catalog/movie/search.movie/{extras}"));
                        axum::Json(json!({
                            "metas": [
                                {"id": "tt0133093", "type": "movie", "name": "Frieren: The Movie"}
                            ]
                        }))
                    }
                }
            }),
        )
        .route(
            "/catalog/anime.series/search.anime_series/:extras",
            get({
                let paths = paths.clone();
                move |axum::extract::Path(extras): axum::extract::Path<String>| {
                    let paths = paths.clone();
                    async move {
                        paths
                            .lock()
                            .unwrap()
                            .push(format!("/catalog/anime.series/search.anime_series/{extras}"));
                        axum::Json(json!({
                            "metas": [
                                {"id": "mal:52991", "type": "anime", "name": "Frieren"}
                            ]
                        }))
                    }
                }
            }),
        )
        .fallback(get(|| async { axum::Json(json!({"metas": []})) }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = crate::test_support::spawn(async move { axum::serve(listener, mock).await.unwrap() });
    crate::test_support::send_port_probe(address).await;

    let mut app = fixture();
    app.addons.allow_test_loopback = true;
    let manifest = json!({
        "id": "aiometadata.full",
        "name": "AIOMetadata",
        "resources": ["catalog", "meta"],
        "types": ["movie", "series", "anime", "anime.series", "anime.movie", "collection"],
        "catalogs": [
            {"id": "tmdb.top", "name": "Popular Movies", "type": "movie", "extra": [{"name": "genre", "options": ["Action", "Drama"]}, {"name": "skip"}]},
            {"id": "tmdb.trending", "name": "Trending Series", "type": "series", "extra": [{"name": "skip"}]},
            {"id": "mal.airing", "name": "Airing", "type": "anime", "extra": [{"name": "skip"}]},
            {"id": "mal.genres", "name": "Anime by Genre", "type": "anime", "extra": [{"name": "genre", "isRequired": true, "options": ["Action", "Fantasy"]}, {"name": "skip"}]},
            {"id": "mal.season", "name": "Seasonal Anime", "type": "anime", "extra": [{"name": "genre", "isRequired": true, "default": "Spring 2026"}, {"name": "skip"}]},
            {"id": "search.movie", "name": "Movie Search", "type": "movie", "extra": [{"name": "search", "isRequired": true}]},
            {"id": "search.series", "name": "Series Search", "type": "series", "extra": [{"name": "search", "isRequired": true}]},
            {"id": "search.anime_series", "name": "Anime Series Search", "type": "anime.series", "extra": [{"name": "search", "isRequired": true}]},
            {"id": "search.anime_movie", "name": "Anime Movie Search", "type": "anime.movie", "extra": [{"name": "search", "isRequired": true}]},
            {"id": "search.tvdb.collections.search", "name": "Collections Search", "type": "collection", "extra": [{"name": "search", "isRequired": true}]},
            {"id": "calendar-videos", "name": "Calendar", "type": "series", "extra": [{"name": "calendarVideosIds", "isRequired": true}]},
            {"id": "aiom.similar", "name": "Similar Movies", "type": "movie", "extra": [{"name": "similar", "isRequired": true}]},
            {"id": "aiom.similar.series", "name": "Similar Series", "type": "series", "extra": [{"name": "similar", "isRequired": true}]},
            {"id": "aiom.zero_limit", "name": "Zero Limit", "type": "movie", "extra": [{"name": "genre", "isRequired": true, "options": ["Action"], "optionsLimit": 0}]},
            {"id": "aiom.search_with_options", "name": "Search With Options", "type": "movie", "extra": [{"name": "search", "isRequired": true, "options": ["Action"]}]}
        ]
    });
    {
        let db = app.db.lock().unwrap();
        db.execute(
            "INSERT INTO addons(id,name,manifest_url,manifest,account_id) VALUES(1,'AIOMetadata',?1,?2,1)",
            params![format!("http://{address}/manifest.json"), manifest.to_string()],
        )
        .unwrap();
    }
    crate::test_support::encrypt_fixture_sources(&app);
    let (status, body) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/integrations",
        json!({
            "revision": 0,
            "browsing_plugin": "stremio",
            "assignments": [
                {"connection_id": "addon:1", "enabled": ["Metadata", "Discovery", "Search"]}
            ]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, controls) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/discovery-controls",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{controls}");
    assert_eq!(controls["media_types"], json!(["movie", "series", "anime"]));

    let (status, anime_controls) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/discovery-controls?type=anime",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{anime_controls}");
    let anime_ids = anime_controls["catalogs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["id"].as_str())
        .collect::<Vec<_>>();
    assert_eq!(anime_ids, vec!["mal.airing", "mal.genres", "mal.season"]);

    let (status, movie_controls) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/discovery-controls?type=movie",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{movie_controls}");
    let movie_ids = movie_controls["catalogs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["id"].as_str())
        .collect::<Vec<_>>();
    assert_eq!(movie_ids, vec!["tmdb.top"]);

    let (status, series_controls) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/discovery-controls?type=series",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{series_controls}");
    let series_ids = series_controls["catalogs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["id"].as_str())
        .collect::<Vec<_>>();
    assert_eq!(series_ids, vec!["tmdb.trending"]);

    let (status, search_page) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/search?query=Frieren",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{search_page}");
    let rows = search_page["rows"].as_array().unwrap();
    let movie_row = rows
        .iter()
        .find(|row| row["id"] == "addon:1:movie:search.movie")
        .unwrap_or_else(|| panic!("movie search-only row missing: {search_page}"));
    assert_eq!(movie_row["state"], "Ready");
    assert_eq!(movie_row["cards"][0]["title"], "Frieren: The Movie");

    let anime_series_row = rows
        .iter()
        .find(|row| row["id"] == "addon:1:anime.series:search.anime_series")
        .unwrap_or_else(|| panic!("anime.series search-only row missing: {search_page}"));
    assert_eq!(anime_series_row["state"], "Ready");
    assert_eq!(anime_series_row["cards"][0]["title"], "Frieren");

    let recorded = seen.lock().unwrap().clone();
    assert!(
        recorded
            .iter()
            .any(|p| p.starts_with("/catalog/movie/search.movie/")),
        "expected movie search-only catalog request, saw {recorded:?}"
    );
    assert!(
        recorded
            .iter()
            .any(|p| p.starts_with("/catalog/anime.series/search.anime_series/")),
        "expected anime.series search-only catalog request, saw {recorded:?}"
    );

    server.abort();
}
