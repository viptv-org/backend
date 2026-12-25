use super::release_ratings::{approve, forget, named_stack, open, second_kids, Named, SEASON};
use super::*;

async fn save(a: &App, profile: &str, card: &Value) -> (StatusCode, Value) {
    request(
        a,
        "member-token-1",
        "PUT",
        &format!("/api/profiles/{profile}/library"),
        json!({"card":card}),
    )
    .await
}

async fn library_ids(a: &App, profile: &str) -> Vec<String> {
    let (status, page) = request(
        a,
        "member-token-1",
        "GET",
        &format!("/api/profiles/{profile}/library"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    page["cards"]
        .as_array()
        .or_else(|| page["entries"].as_array())
        .unwrap()
        .iter()
        .map(|card| card["identity"]["id"].as_str().unwrap_or("").to_owned())
        .collect()
}

#[tokio::test]
async fn an_allowed_saved_season_stays_in_the_library_when_its_other_version_is_read() {
    let (a, task) = named_stack(Named::default()).await;
    let season = card_of(&catalog(&a, "series").await, SEASON);
    open(&a, &season).await;
    let child = create_kids(&a, json!({"max_age":17})).await;
    let sibling = second_kids(&a).await;
    switch(&a, &child).await;
    let (status, saved) = save(&a, &child, &season).await;
    assert_eq!(status, StatusCode::OK, "save the season: {saved}");
    let before = library_ids(&a, &child).await;
    assert!(before.contains(&SEASON.to_owned()), "the allowed season is in the library: {before:?}");
    unlock(&a).await;
    assert_eq!(leave(&a, None).await.0, StatusCode::OK);
    approve(&a, &sibling, &season).await;
    switch(&a, &child).await;
    let after = library_ids(&a, &child).await;
    assert!(after.contains(&SEASON.to_owned()), "reading the season's other version keeps it: {after:?}");
    unlock(&a).await;
    assert_eq!(leave(&a, None).await.0, StatusCode::OK);
    policy(&a, &child, json!({"enabled":true,"max_age":12})).await;
    switch(&a, &child).await;
    let limited = library_ids(&a, &child).await;
    assert!(!limited.contains(&SEASON.to_owned()), "a title above the limit stays hidden: {limited:?}");
    task.abort();
}


const FILM: &str = "film:7";
const SERIES: &str = "show:1";
const FIRST: &str = "tt1111111";
const SECOND: &str = "tt2222222";

type Imdb = Arc<std::sync::Mutex<Option<&'static str>>>;

async fn identity_stack(imdb: Imdb) -> (App, tokio::task::JoinHandle<()>) {
    let mut a = crate::auth_integration_tests::fixture();
    a.addons.allow_test_loopback = true;
    let meta = get(move |AxumPath((_, kind, id)): AxumPath<(String, String, String)>| {
        let imdb = *imdb.lock().unwrap();
        async move {
            let id = id.trim_end_matches(".json").to_owned();
            let meta = match (kind.as_str(), id.as_str()) {
                ("movie", FILM) => json!({"id":FILM,"type":"movie","name":"Film","imdb_id":imdb,"certification":"PG"}),
                ("series", SERIES) => json!({"id":SERIES,"type":"series","name":"Show","imdb_id":imdb,"certification":"PG",
                    "videos":[{"id":"show:1:1","season":1,"episode":1,"title":"One"}]}),
                _ => return Json(json!({})),
            };
            Json(json!({"meta":meta}))
        }
    });
    let metas = get(
        |AxumPath((_, kind, _)): AxumPath<(String, String, String)>| async move {
            let metas = match kind.as_str() {
                "movie" => vec![json!({"id":FILM,"type":"movie","name":"Film"})],
                _ => vec![json!({"id":SERIES,"type":"series","name":"Show"})],
            };
            Json(json!({"metas":metas}))
        },
    );
    let routes = Router::new()
        .route("/a/:addon/meta/:kind/:id", meta)
        .route("/a/:addon/catalog/:kind/:catalog", metas.clone())
        .route("/a/:addon/catalog/:kind/:catalog/:extra", metas)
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
    let manifest = json!({"id":"identity","name":"Identity","resources":["meta","catalog"],"types":["movie","series"],"idPrefixes":["film","show"],"catalogs":[{"id":"films","type":"movie"},{"id":"shows","type":"series"}]});
    a.db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO addons(id,name,manifest_url,manifest,account_id)VALUES(20,'Identity',?1,?2,1)",
            params![format!("http://{address}/a/20/manifest.json"), manifest.to_string()],
        )
        .unwrap();
    crate::test_support::encrypt_fixture_sources(&a);
    (a, task)
}

async fn discover_kind(a: &App, kind: &str) -> Vec<Value> {
    let (status, page) = request(
        a,
        "member-token-1",
        "GET",
        &format!("/api/discover?type={kind}&addon_id=20"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    page["cards"].as_array().cloned().unwrap_or_default()
}

async fn open_card(a: &App, kind: &str, card: &Value) -> Value {
    let (status, body) = detail(a, kind, card).await;
    assert_eq!(status, StatusCode::OK, "details: {body}");
    body
}

#[tokio::test]
async fn a_saved_movie_whose_metadata_identity_changed_stays_hidden_in_the_library() {
    let imdb: Imdb = Arc::new(std::sync::Mutex::new(Some(FIRST)));
    let (a, task) = identity_stack(imdb.clone()).await;
    let film = card_of(&discover_kind(&a, "movie").await, FILM);
    let stale = open_card(&a, "movie", &film).await["item"].clone();
    let child = create_kids(&a, json!({"max_age":12})).await;
    switch(&a, &child).await;
    let (status, saved) = save(&a, &child, &film).await;
    assert_eq!(status, StatusCode::OK, "save the film: {saved}");
    assert!(library_ids(&a, &child).await.contains(&FILM.to_owned()), "the film is in the library");
    unlock(&a).await;
    assert_eq!(leave(&a, None).await.0, StatusCode::OK);
    *imdb.lock().unwrap() = Some(SECOND);
    forget(&a, &film).await;
    let (status, body) = detail(&a, "movie", &stale).await;
    assert_eq!(status, StatusCode::CONFLICT, "the stale read: {body}");
    switch(&a, &child).await;
    let after = library_ids(&a, &child).await;
    assert!(!after.contains(&FILM.to_owned()), "the changed identity stays hidden: {after:?}");
    task.abort();
}

#[tokio::test]
async fn an_episode_under_a_series_whose_metadata_identity_changed_stays_hidden_in_the_library() {
    let imdb: Imdb = Arc::new(std::sync::Mutex::new(Some(FIRST)));
    let (a, task) = identity_stack(imdb.clone()).await;
    let series = card_of(&discover_kind(&a, "series").await, SERIES);
    let opened = open_card(&a, "series", &series).await;
    let stale = opened["item"].clone();
    let episode = opened["episodes"][0].clone();
    let child = create_kids(&a, json!({"max_age":12})).await;
    switch(&a, &child).await;
    let (status, saved) = save(&a, &child, &episode).await;
    assert_eq!(status, StatusCode::OK, "save the episode: {saved}");
    let before = library_ids(&a, &child).await;
    assert!(!before.is_empty(), "the episode is in the library: {before:?}");
    unlock(&a).await;
    assert_eq!(leave(&a, None).await.0, StatusCode::OK);
    *imdb.lock().unwrap() = Some(SECOND);
    forget(&a, &series).await;
    let (status, body) = detail(&a, "series", &stale).await;
    assert_eq!(status, StatusCode::CONFLICT, "the stale read: {body}");
    switch(&a, &child).await;
    let after = library_ids(&a, &child).await;
    assert!(after.is_empty(), "the episode under the changed series stays hidden: {after:?}");
    task.abort();
}

#[tokio::test]
async fn a_retired_version_that_stops_matching_the_addon_stays_hidden_in_the_library() {
    let imdb: Imdb = Arc::new(std::sync::Mutex::new(Some(FIRST)));
    let (a, task) = identity_stack(imdb.clone()).await;
    let film = card_of(&discover_kind(&a, "movie").await, FILM);
    let stale = open_card(&a, "movie", &film).await["item"].clone();
    let child = create_kids(&a, json!({"max_age":12})).await;
    switch(&a, &child).await;
    let (status, saved) = save(&a, &child, &film).await;
    assert_eq!(status, StatusCode::OK, "save the film: {saved}");
    assert!(library_ids(&a, &child).await.contains(&FILM.to_owned()), "the film is in the library");
    unlock(&a).await;
    assert_eq!(leave(&a, None).await.0, StatusCode::OK);
    *imdb.lock().unwrap() = None;
    forget(&a, &film).await;
    open_card(&a, "movie", &film).await;
    let (status, body) = detail(&a, "movie", &stale).await;
    assert_eq!(status, StatusCode::CONFLICT, "the stale read: {body}");
    switch(&a, &child).await;
    let after = library_ids(&a, &child).await;
    assert!(!after.contains(&FILM.to_owned()), "the retired mismatching version stays hidden: {after:?}");
    task.abort();
}
