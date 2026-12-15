use crate::{auth_integration_tests::fixture, test_support::request, *};
use axum::{body::Body, http::Request};
use tower::ServiceExt;

const TOKEN: &str = "member-token-1";

fn seed(app: &App) {
    let db = app.db.lock().unwrap();
    db.execute_batch(
        "INSERT INTO providers(id,name,url,username,password,enabled,enable_live,enable_movies,enable_series,filter_adult)
            VALUES(10,'Harbor TV','http://127.0.0.1:9','fixture-user','fixture-password',1,0,1,1,1);
        INSERT INTO provider_ownership VALUES(10,1);
        INSERT INTO providers(id,name,url,username,password,enabled,enable_live,enable_movies,enable_series)
            VALUES(11,'Foreign TV','http://127.0.0.1:9','fixture-user','fixture-password',1,0,1,1);
        INSERT INTO provider_ownership VALUES(11,2);
        INSERT INTO provider_vod_categories_v2(provider_id,kind,id,name,is_adult,ordinal) VALUES
            (10,'movie','drama','Drama',0,0),(10,'movie','comedy','Comedy',0,1),(10,'movie','xxx','Late night',1,2),
            (10,'series','regional','Regional',0,0);
        INSERT INTO provider_vod(id,provider_id,stream_id,kind,name,normalized,year,extension,poster,category_id,is_adult,details) VALUES
            ('iptv:10:movie:1',10,'1','movie','Hidden Harbor','hidden harbor',2019,'mkv','https://img.example/harbor.jpg','drama',0,'{\"plot\":\"A quiet port.\",\"genre\":\"Drama, Mystery\",\"rating\":7.5}'),
            ('iptv:10:movie:2',10,'2','movie','Hidden Desire','hidden desire',2020,'mkv',NULL,'drama',1,'{}'),
            ('iptv:10:movie:3',10,'3','movie','Hidden Night','hidden night',2021,'mkv',NULL,'xxx',0,'{}'),
            ('iptv:10:series:77',10,'77','series','Hidden Valley','hidden valley',2018,'',NULL,'regional',0,'{}'),
            ('iptv:11:movie:1',11,'1','movie','Hidden Foreign','hidden foreign',2019,'mkv',NULL,NULL,0,'{}');",
    )
    .unwrap();
}

fn rows(value: &Value) -> Vec<&Value> {
    value["rows"].as_array().unwrap().iter().collect()
}

#[tokio::test]
async fn search_returns_separate_iptv_movie_and_series_rows_without_adult_titles() {
    let app = fixture();
    seed(&app);
    let (status, body) = request(&app, TOKEN, "GET", "/api/search?query=hidden", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let all = rows(&body);
    let movies = all.iter().find(|row| row["id"] == "iptv:10:movie").expect("movies row");
    let series = all.iter().find(|row| row["id"] == "iptv:10:series").expect("series row");
    assert_eq!(movies["title"], "Harbor TV Movies");
    assert_eq!(series["title"], "Harbor TV Series");
    assert_eq!(movies["provider_id"], "iptv");
    let titles = movies["cards"].as_array().unwrap().iter().map(|card| card["title"].as_str().unwrap()).collect::<Vec<_>>();
    assert_eq!(titles, vec!["Hidden Harbor"], "adult titles and adult categories stay hidden");
    let card = &movies["cards"][0];
    assert_eq!(card["identity"]["id"], "iptv:10:movie:1");
    assert_eq!(card["provider_id"], "iptv:10");
    assert_eq!(card["metadata_origin"], json!({"provider_id":"iptv","connection_id":"iptv:10","incarnation":null}));
    assert_eq!(card["description"], "A quiet port.");
    assert_eq!(series["cards"][0]["identity"]["id"], "iptv:10:series:77");
    assert!(all.iter().all(|row| !row["id"].as_str().unwrap().starts_with("iptv:11")), "another account's provider never appears");
}

#[tokio::test]
async fn adult_titles_appear_when_the_provider_does_not_filter_them() {
    let app = fixture();
    seed(&app);
    app.db.lock().unwrap().execute("UPDATE providers SET filter_adult=0 WHERE id=10", []).unwrap();
    let (_, body) = request(&app, TOKEN, "GET", "/api/search?query=hidden", Value::Null).await;
    let movies = rows(&body).into_iter().find(|row| row["id"] == "iptv:10:movie").unwrap();
    assert_eq!(movies["cards"].as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn search_stream_plans_iptv_rows() {
    let app = fixture();
    seed(&app);
    let response = crate::router(app.clone())
        .oneshot(
            Request::builder()
                .uri("/api/search/stream?query=valley")
                .header("authorization", format!("Bearer {TOKEN}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
    let text = String::from_utf8(body.to_vec()).unwrap();
    assert!(text.contains("\"id\":\"iptv:10:series\""), "{text}");
    assert!(text.contains("Hidden Valley"), "{text}");
}

#[tokio::test]
async fn discovery_lists_iptv_catalogs_with_categories_and_pages() {
    let app = fixture();
    seed(&app);
    app.db
        .lock()
        .unwrap()
        .execute_batch(
            "WITH RECURSIVE n(i) AS (VALUES(100) UNION ALL SELECT i+1 FROM n WHERE i<159)
            INSERT INTO provider_vod(id,provider_id,stream_id,kind,name,normalized,extension,category_id)
            SELECT 'iptv:10:movie:'||i,10,CAST(i AS TEXT),'movie','Title '||i,'title '||i,'mp4',CASE WHEN i<110 THEN 'comedy' ELSE 'drama' END FROM n;",
        )
        .unwrap();
    let (status, controls) = request(&app, TOKEN, "GET", "/api/discovery-controls?type=movie", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{controls}");
    let catalog = controls["catalogs"].as_array().unwrap().iter().find(|catalog| catalog["id"] == "iptv:10:movie").expect("iptv catalog");
    assert_eq!(catalog["connection_id"], "iptv:10");
    assert_eq!(catalog["title"], "Harbor TV Movies");
    let choices = catalog["controls"][0]["choices"].as_array().unwrap().iter().map(|choice| choice["value"].as_str().unwrap()).collect::<Vec<_>>();
    assert_eq!(choices, vec!["drama", "comedy"], "adult categories are not offered");
    assert!(controls["media_types"].as_array().unwrap().contains(&json!("series")));

    let (status, first) = request(&app, TOKEN, "GET", "/api/discover?type=movie&catalog=iptv:10:movie", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["cards"].as_array().unwrap().len(), engine_v3::iptv_catalog::PAGE_SIZE);
    assert_eq!(first["next_cursor"], "48");
    let (_, second) = request(&app, TOKEN, "GET", "/api/discover?type=movie&catalog=iptv:10:movie&skip=48", Value::Null).await;
    assert_eq!(second["cards"].as_array().unwrap().len(), 61 - 48);
    assert_eq!(second["next_cursor"], Value::Null);
    assert_eq!(second["complete"], true);
    let seen = first["cards"].as_array().unwrap().iter().chain(second["cards"].as_array().unwrap()).map(|card| card["identity"]["id"].as_str().unwrap().to_owned()).collect::<HashSet<_>>();
    assert_eq!(seen.len(), 61, "pages neither repeat nor skip titles");
    assert!(!seen.contains("iptv:10:movie:2") && !seen.contains("iptv:10:movie:3"));

    let (_, comedy) = request(&app, TOKEN, "GET", "/api/discover?type=movie&catalog=iptv:10:movie&genre=comedy", Value::Null).await;
    assert_eq!(comedy["cards"].as_array().unwrap().len(), 10);
    let values: String = url::form_urlencoded::byte_serialize(br#"[{"id":"genre","values":["comedy"]}]"#).collect();
    let (_, selected) = request(&app, TOKEN, "GET", &format!("/api/discover?type=movie&catalog=iptv:10:movie&values={values}"), Value::Null).await;
    assert_eq!(selected["cards"], comedy["cards"]);

    let (status, _) = request(&app, TOKEN, "GET", "/api/discover?type=movie&catalog=iptv:11:movie", Value::Null).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn unmatched_series_details_come_from_the_provider() {
    let app = fixture();
    seed(&app);
    let info = json!({
        "info": {"name":"Hidden Valley","plot":"Two towns, one river.","genre":"Drama","cover":"https://img.example/valley.jpg","backdrop_path":["https://img.example/valley-wide.jpg"]},
        "episodes": {
            "1": [
                {"id":"9001","episode_num":1,"title":"Arrival","season":1,"container_extension":"mkv","info":{"plot":"They arrive.","movie_image":"https://img.example/e1.jpg","releasedate":"2018-02-01","duration_secs":2700}},
                {"id":"9002","episode_num":2,"title":"Flood","season":1,"container_extension":"mkv","info":{}}
            ],
            "2": [{"id":"9101","episode_num":1,"title":"Return","season":2,"container_extension":"mkv","info":{}}]
        }
    });
    app.db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO provider_cache VALUES(10,'get_series_info:77',?1,?2)",
            params![util::now() + 600, info.to_string()],
        )
        .unwrap();
    crate::test_support::encrypt_fixture_sources(&app);
    let (status, detail) = request(&app, TOKEN, "GET", "/api/meta/series/iptv:10:series:77", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["item"]["title"], "Hidden Valley");
    assert_eq!(detail["item"]["description"], "Two towns, one river.");
    assert_eq!(detail["item"]["landscape"], "https://img.example/valley-wide.jpg");
    assert_eq!(detail["item"]["metadata_origin"]["connection_id"], "iptv:10");
    let episodes = detail["episodes"].as_array().unwrap();
    assert_eq!(episodes.len(), 3);
    assert_eq!(episodes[0]["title"], "Arrival");
    assert_eq!(episodes[0]["description"], "They arrive.");
    assert_eq!(episodes[0]["identity"]["episode"]["season"], 1);
    assert_eq!(episodes[0]["identity"]["episode"]["episode"], 1);
    assert!(episodes[0]["identity"]["ids"].as_array().unwrap().contains(&json!({"namespace":"xtream_episode","value":"9001"})));
    assert_eq!(episodes[2]["identity"]["episode"]["season"], 2);
    assert_eq!(detail["seasons"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn unmatched_movie_without_provider_info_is_still_a_sparse_page() {
    let app = fixture();
    seed(&app);
    let (status, detail) = request(&app, TOKEN, "GET", "/api/meta/movie/iptv:10:movie:1", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["item"]["title"], "Hidden Harbor");
    assert_eq!(detail["item"]["poster"], "https://img.example/harbor.jpg");
    assert_eq!(detail["item"]["description"], "A quiet port.");
    assert_eq!(detail["episodes"], json!([]));
}

#[tokio::test]
async fn adult_and_foreign_details_are_refused() {
    let app = fixture();
    seed(&app);
    let (status, _) = request(&app, TOKEN, "GET", "/api/meta/movie/iptv:10:movie:2", Value::Null).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = request(&app, TOKEN, "GET", "/api/meta/movie/iptv:11:movie:1", Value::Null).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn kids_profiles_never_see_iptv_catalogs() {
    let app = fixture();
    seed(&app);
    app.db.lock().unwrap().execute("INSERT INTO kids_profiles(profile_id,enabled) VALUES(1,1)", []).unwrap();
    let (_, body) = request(&app, TOKEN, "GET", "/api/search?query=hidden", Value::Null).await;
    assert!(body["rows"].as_array().into_iter().flatten().all(|row| row["provider_id"] != "iptv"), "{body}");
    let (status, _) = request(&app, TOKEN, "GET", "/api/meta/movie/iptv:10:movie:1", Value::Null).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = request(&app, TOKEN, "GET", "/api/discover?type=movie&catalog=iptv:10:movie", Value::Null).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn matched_titles_are_enriched_from_the_metadata_addon_and_stay_iptv_owned() {
    let routes = Router::new().route(
        "/addon/manifest.json",
        get(|| async {
            axum::Json(json!({"id":"fixture.meta","name":"Meta","version":"1.0.0","resources":["meta"],"types":["movie","series"],"idPrefixes":["tt"],"catalogs":[]}))
        }),
    )
    .route(
        "/addon/meta/:kind/:id",
        get(|Path((kind, id)): Path<(String, String)>| async move {
            let id = id.trim_end_matches(".json").to_owned();
            axum::Json(json!({"meta":{"id":id,"type":kind,"name":"Harbor Lights","description":"Enriched overview.","background":"https://img.example/enriched-wide.jpg","poster":"https://img.example/enriched.jpg","genres":["Thriller"]}}))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = crate::test_support::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let mut app = fixture();
    app.addons.allow_test_loopback = true;
    seed(&app);
    {
        let db = app.db.lock().unwrap();
        db.execute(
            "INSERT INTO addons(id,name,manifest_url,manifest,account_id,enabled) VALUES(301,'Meta',?1,?2,1,1)",
            params![
                format!("http://{address}/addon/manifest.json"),
                json!({"id":"fixture.meta","name":"Meta","version":"1.0.0","resources":["meta"],"types":["movie","series"],"idPrefixes":["tt"],"catalogs":[]}).to_string()
            ],
        )
        .unwrap();
        db.execute("UPDATE provider_vod SET imdb_id='tt0111161', details='{}' WHERE id='iptv:10:movie:1'", []).unwrap();
    }
    crate::test_support::encrypt_fixture_sources(&app);
    let (status, detail) = request(&app, TOKEN, "GET", "/api/meta/movie/iptv:10:movie:1", Value::Null).await;
    task.abort();
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["item"]["identity"]["id"], "iptv:10:movie:1");
    assert_eq!(detail["item"]["title"], "Hidden Harbor");
    assert_eq!(detail["item"]["poster"], "https://img.example/harbor.jpg", "provider art wins");
    assert_eq!(detail["item"]["description"], "Enriched overview.");
    assert_eq!(detail["item"]["landscape"], "https://img.example/enriched-wide.jpg");
    assert_eq!(detail["item"]["metadata_origin"]["provider_id"], "iptv");
    assert!(detail["item"]["identity"]["ids"].as_array().unwrap().contains(&json!({"namespace":"imdb","value":"tt0111161"})));
}

#[test]
fn list_details_keep_xtream_list_metadata() {
    let details = engine_v3::iptv_catalog::list_details(&json!({
        "plot":"Plot","genre":"Drama","cast":"A, B","director":"D","rating":"8.1",
        "backdrop_path":["https://img.example/b.jpg"],"episode_run_time":"45","added":"1700000000"
    }));
    assert_eq!(details, json!({"plot":"Plot","genre":"Drama","cast":"A, B","director":"D","rating":8.1,"backdrop":"https://img.example/b.jpg","runtime":45,"added":"1700000000"}));
}

fn stored(revision: i64, assignments: Value) -> String {
    json!({
        "scope":{"connection_id":"server","account_id":"1","profile_id":"1","revision":revision},
        "mode":"Server","name":"Profile","avatar_id":null,"browsing_plugin":"stremio",
        "assignments":assignments
    })
    .to_string()
}

fn stored_assignments(app: &App) -> (i64, Value) {
    let (revision, value): (i64, String) = app
        .db
        .lock()
        .unwrap()
        .query_row("SELECT revision,value FROM engine_profile_configuration WHERE profile_id=1", [], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap();
    (revision, serde_json::from_str::<Value>(&value).unwrap()["assignments"].clone())
}

#[tokio::test]
async fn existing_profiles_gain_catalog_capabilities_once() {
    let app = fixture();
    seed(&app);
    {
        let db = app.db.lock().unwrap();
        db.execute_batch(
            "INSERT INTO providers(id,name,url,username,password,enabled,enable_live,enable_movies,enable_series)
                VALUES(12,'Live only','http://127.0.0.1:9','u','p',1,1,0,0);
            INSERT INTO provider_ownership VALUES(12,1);",
        )
        .unwrap();
        db.execute(
            "INSERT INTO engine_profile_configuration VALUES(1,1,4,?1)",
            [stored(4, json!([
                {"connection_id":"iptv:10","enabled":["LiveTv","Sources"]},
                {"connection_id":"iptv:12","enabled":["LiveTv","Sources"]}
            ]))],
        )
        .unwrap();
        db.execute("DELETE FROM schema_migrations WHERE version=5", []).unwrap();
        engine_v3::iptv_catalog::migrate_catalog_capabilities(&db).unwrap();
    }
    let (revision, assignments) = stored_assignments(&app);
    assert_eq!(revision, 5);
    assert_eq!(assignments[0]["enabled"], json!(["LiveTv", "Sources", "Search", "Discovery"]));
    assert_eq!(assignments[1]["enabled"], json!(["LiveTv", "Sources"]), "providers without movies or series gain nothing");

    {
        let db = app.db.lock().unwrap();
        db.execute(
            "UPDATE engine_profile_configuration SET revision=6,value=?1 WHERE profile_id=1",
            [stored(6, json!([
                {"connection_id":"iptv:10","enabled":["LiveTv","Sources"]},
                {"connection_id":"iptv:12","enabled":["LiveTv","Sources"]}
            ]))],
        )
        .unwrap();
        engine_v3::iptv_catalog::migrate_catalog_capabilities(&db).unwrap();
    }
    let (revision, assignments) = stored_assignments(&app);
    assert_eq!(revision, 6, "the recorded migration never runs again");
    assert_eq!(assignments[0]["enabled"], json!(["LiveTv", "Sources"]), "capabilities a user removed stay removed");
}
