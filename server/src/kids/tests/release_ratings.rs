use super::*;

pub(super) const SEASON: &str = "kitsu:11";
pub(super) const SHOW: &str = "tt0409591";
pub(super) const OTHER: &str = "tt9999999";
pub(super) const FILM: &str = "film:7";
pub(super) const ANIME_FILM: &str = "kitsu:12";
pub(super) const FILM_IMDB: &str = "tt0371746";
pub(super) const FILM_ELSEWHERE: &str = "movie:9";
pub(super) const OTHER_FILM: &str = "movie:8";
pub(super) const SHOW_ELSEWHERE: &str = "serie:5";

pub(super) type Named = Arc<std::sync::Mutex<Option<&'static str>>>;

pub(super) struct HeldFilm {
    pub(super) holding: std::sync::atomic::AtomicBool,
    pub(super) asked: tokio::sync::Notify,
    pub(super) answers: tokio::sync::Semaphore,
}

pub(super) async fn stack() -> (App, tokio::task::JoinHandle<()>) {
    named_stack(Named::default()).await
}

pub(super) async fn named_stack(named: Named) -> (App, tokio::task::JoinHandle<()>) {
    serve(crate::auth_integration_tests::fixture(), named, Vec::new(), None).await
}

pub(super) async fn two_catalogs(named: Named) -> (App, tokio::task::JoinHandle<()>) {
    let elsewhere = json!({"id":"elsewhere","name":"Elsewhere","resources":["meta","catalog","stream"],"types":["series","movie"],"idPrefixes":["tt","movie","serie"],
        "catalogs":[{"id":"series","type":"series","extra":[{"name":"search"}]},{"id":"movies","type":"movie","extra":[{"name":"search"}]}]});
    serve(crate::auth_integration_tests::fixture(), named, vec![(17, elsewhere)], None).await
}

pub(super) async fn stack_holding_the_film(held: Arc<HeldFilm>) -> (App, tokio::task::JoinHandle<()>) {
    serve(crate::auth_integration_tests::fixture(), Named::default(), Vec::new(), Some(held)).await
}

pub(super) async fn stack_with_a_session_cache(dir: &std::path::Path) -> (App, tokio::task::JoinHandle<()>) {
    let db = Connection::open(dir.join("viptv.sqlite")).unwrap();
    let a = crate::auth_integration_tests::seeded(App::new(db, reqwest::Client::new()).unwrap());
    assert!(a.read_pool.is_pooled());
    serve(a, Named::default(), Vec::new(), None).await
}

async fn serve(mut a: App, named: Named, more: Vec<(i64, Value)>, held: Option<Arc<HeldFilm>>) -> (App, tokio::task::JoinHandle<()>) {
    let meta = get(move |AxumPath((_, _, id)): AxumPath<(String, String, String)>| {
        let imdb = *named.lock().unwrap();
        let held = held.clone().filter(|held| held.holding.load(Ordering::SeqCst) && id.trim_end_matches(".json") == FILM);
        async move {
        if let Some(held) = held {
            held.asked.notify_one();
            drop(held.answers.acquire().await.unwrap());
        }
        Json(match id.trim_end_matches(".json") {
            SEASON => json!({"meta":{"id":SEASON,"type":"series","name":"Season","kitsu_id":"11","imdb_id":imdb,"certification":"PG",
                "videos":[{"id":"kitsu:11:1","season":1,"episode":1},{"id":"kitsu:11:2","season":1,"episode":2}]}}),
            film @ (FILM | ANIME_FILM) => json!({"meta":{"id":film,"type":"movie","name":"Film","imdb_id":imdb,"certification":"PG"}}),
            FILM_IMDB => json!({"meta":{"id":FILM_IMDB,"type":"movie","name":"Film","certification":"PG"}}),
            FILM_ELSEWHERE => json!({"meta":{"id":FILM_ELSEWHERE,"type":"movie","name":"Film","imdb_id":FILM_IMDB,"certification":"PG"}}),
            OTHER_FILM => json!({"meta":{"id":OTHER_FILM,"type":"movie","name":"Other film","imdb_id":OTHER,"certification":"PG"}}),
            SHOW_ELSEWHERE => json!({"meta":{"id":SHOW_ELSEWHERE,"type":"series","name":"Show","imdb_id":SHOW,"certification":"R",
                "videos":[{"id":"serie:5:1:1","season":1,"episode":1}]}}),
            SHOW => json!({"meta":{"id":SHOW,"type":"series","name":"Show","tvdb_id":"78857","certification":"R",
                "videos":[{"id":"tt0409591:1:1","season":1,"episode":1},{"id":"tt0409591:1:2","season":1,"episode":2},{"id":"tt0409591:2:1","season":2,"episode":1}]}}),
            _ => json!({}),
        }) }
    });
    let metas = get(|AxumPath(path): AxumPath<Vec<(String, String)>>| async move {
        Json(match (path[0].1.as_str(), path[1].1.as_str()) {
            ("17", "movie") => json!({"metas":[{"id":FILM_IMDB,"type":"movie","name":"Film"},{"id":FILM_ELSEWHERE,"type":"movie","name":"Film"},{"id":OTHER_FILM,"type":"movie","name":"Other film"}]}),
            ("17", _) => json!({"metas":[{"id":SHOW_ELSEWHERE,"type":"series","name":"Show"}]}),
            (_, "movie") => json!({"metas":[{"id":FILM,"type":"movie","name":"Film"}]}),
            _ => json!({"metas":[{"id":SEASON,"type":"series","name":"Season"}]}),
        })
    });
    let routes = Router::new()
        .route("/a/:addon/meta/:kind/:id", meta)
        .route("/a/:addon/catalog/:kind/:catalog", metas.clone())
        .route("/a/:addon/catalog/:kind/:catalog/:extra", metas)
        .route(
            "/a/:addon/stream/:kind/:id",
            get(|| async { Json(json!({"streams":[{"url":"http://fixture.invalid/season.mp4","name":"Fixture"}]})) }),
        )
        .route(
            "/redirect",
            get(|| async { crate::simkl::redirect::fixture::answer("anime/401/show") }),
        )
        .route(
            "/anime/:id",
            get(|| async {
                Json(json!({"title":"Season","type":"anime","ids":{"simkl":401,"kitsu":"11","imdb":SHOW,"tvdb":"78857"}}))
            }),
        )
        .route(
            "/anime/episodes/:id",
            get(|| async {
                Json(json!([
                    {"type":"episode","episode":1,"aired":true,"tvdb":{"season":1,"episode":1},"ids":{"simkl_id":4101}},
                    {"type":"episode","episode":2,"aired":true,"tvdb":{"season":1,"episode":2},"ids":{"simkl_id":4102}}
                ]))
            }),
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
    a.addons.allow_test_loopback = true;
    a.simkl = Arc::new(crate::simkl::Service::fixture(&format!("http://{address}")));
    for (id, manifest) in [
        (
            4i64,
            json!({"id":"shows","name":"Shows","resources":["meta"],"types":["series"],"idPrefixes":["tt"]}),
        ),
        (
            16i64,
            json!({"id":"seasons","name":"Seasons","resources":["meta","catalog","stream"],"types":["series","movie"],"idPrefixes":["kitsu","film"],"catalogs":[{"id":"seasons","type":"series","extra":[{"name":"search"}]},{"id":"films","type":"movie","extra":[{"name":"search"}]}]}),
        ),
    ]
    .into_iter()
    .chain(more)
    {
        a.db.lock()
            .unwrap()
            .execute(
                "INSERT INTO addons(id,name,manifest_url,manifest,account_id)VALUES(?1,?2,?3,?4,1)",
                params![
                    id,
                    manifest["name"].as_str(),
                    format!("http://{address}/a/{id}/manifest.json"),
                    manifest.to_string()
                ],
            )
            .unwrap();
    }
    crate::test_support::encrypt_fixture_sources(&a);
    (a, task)
}

pub(super) async fn second_kids(a: &App) -> String {
    let (status, child) = request(
        a,
        "member-token-1",
        "POST",
        "/api/profiles",
        json!({"name":"Sibling"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{child}");
    let id = child["id"].as_str().unwrap().to_owned();
    policy(a, &id, json!({"enabled":true,"max_age":12})).await;
    id
}

pub(super) async fn approve(a: &App, profile: &str, card: &Value) {
    let (status, body) = request(
        a,
        "member-token-1",
        "POST",
        &format!("/api/profiles/{profile}/approvals"),
        json!({"type":card["identity"]["kind"],"id":card["identity"]["id"],"approved":true,"metadata_origin":card["metadata_origin"],"card":card}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "approve for {profile}: {body}");
}

pub(super) async fn forget(a: &App, card: &Value) {
    let (kind, id) = (card["identity"]["kind"].as_str().unwrap(), card["identity"]["id"].as_str().unwrap());
    a.addons.clone().for_account(1).forget_meta(kind, id).await.unwrap();
}

pub(super) async fn approve_named(a: &App, named: &Named, imdb: Option<&'static str>, profile: &str, card: &Value) {
    *named.lock().unwrap() = imdb;
    forget(a, card).await;
    approve(a, profile, card).await;
}

async fn remove(a: &App, profile: &str, card: &Value) -> StatusCode {
    request(
        a,
        "member-token-1",
        "POST",
        &format!("/api/profiles/{profile}/approvals"),
        json!({"type":"series","id":SEASON,"approved":false,"metadata_origin":card["metadata_origin"],"card":card}),
    )
    .await
    .0
}

async fn approved_ids(a: &App, profile: &str) -> Vec<Option<String>> {
    let (status, body) = request(
        a,
        "member-token-1",
        "GET",
        &format!("/api/profiles/{profile}/approvals"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "approvals of {profile}: {body}");
    let mut ids: Vec<Option<String>> = body["items"].as_array().unwrap().iter().map(|item| imdb_of(&item["card"])).collect();
    ids.sort();
    ids
}

fn imdb_of(card: &Value) -> Option<String> {
    card["identity"]["ids"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|id| id["namespace"] == "imdb")
        .map(|id| id["value"].as_str().unwrap().to_owned())
}

pub(super) async fn open(a: &App, card: &Value) -> Value {
    let (status, body) = detail(a, card["identity"]["kind"].as_str().unwrap(), card).await;
    assert_eq!(status, StatusCode::OK, "details: {body}");
    body
}

pub(super) async fn listed(a: &App, profile: &str) -> bool {
    switch(a, profile).await;
    let listed = catalog_ids(a, "series").await == vec![SEASON];
    unlock(a).await;
    assert_eq!(leave(a, None).await.0, StatusCode::OK);
    listed
}

pub(super) fn revision_of(a: &App, profile: &str) -> i64 {
    a.db.lock()
        .unwrap()
        .query_row(
            "SELECT revision FROM kids_profiles WHERE profile_id=?1",
            [profile],
            |r| r.get(0),
        )
        .unwrap()
}

#[tokio::test]
async fn a_season_its_show_rates_higher_is_hidden_once_whichever_document_is_read_last() {
    let (a, task) = stack().await;
    let card = card_of(&catalog(&a, "series").await, SEASON);
    let child = create_kids(&a, json!({})).await;
    let sibling = second_kids(&a).await;
    let start = revision_of(&a, &child);
    let mut history = Vec::new();
    for _ in 0..2 {
        approve(&a, &sibling, &card).await;
        history.push((listed(&a, &child).await, revision_of(&a, &child) - start));
        open(&a, &card).await;
        history.push((listed(&a, &child).await, revision_of(&a, &child) - start));
    }
    let stored: Vec<(String, i64)> = a
        .db
        .lock()
        .unwrap()
        .prepare("SELECT json_extract(policy_key,'$[2]'),age FROM kids_origin_media WHERE lookup_id=?1 ORDER BY age")
        .unwrap()
        .query_map([SEASON], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        stored,
        vec![(SEASON.to_owned(), 10), (SHOW.to_owned(), 17)],
        "the approval stores the season's own rating, Details the show's"
    );
    assert_eq!(
        history,
        vec![(true, 0), (false, 1), (false, 1), (false, 1)],
        "listed for the other kids profile, and how far its policy revision moved"
    );
    task.abort();
}

#[tokio::test]
async fn an_approved_season_stays_open_to_its_kids_profile_after_the_show_is_read() {
    let (a, task) = stack().await;
    let card = card_of(&catalog(&a, "series").await, SEASON);
    create_kids(&a, json!({})).await;
    let approved = second_kids(&a).await;
    let mut history = Vec::new();
    for _ in 0..2 {
        approve(&a, &approved, &card).await;
        history.push(listed(&a, &approved).await);
        open(&a, &card).await;
        history.push(listed(&a, &approved).await);
        assert_eq!(
            catalog_ids(&a, "series").await,
            vec![SEASON],
            "a profile without limits keeps the title"
        );
    }
    assert_eq!(history, vec![true; 4], "listed after each approval and each Details read");
    switch(&a, &approved).await;
    let own = card_of(&catalog(&a, "series").await, SEASON);
    let shown = open(&a, &own).await;
    assert_eq!(shown["episodes"].as_array().unwrap().len(), 3, "{shown}");
    task.abort();
}

#[tokio::test]
async fn removing_an_approval_through_any_version_of_the_season_takes_it_back() {
    let shown = Some(SHOW);
    let mut results = Vec::new();
    let mut expected = Vec::new();
    for approvals in [vec![None], vec![shown], vec![None, shown]] {
        for through_show in [true, false] {
            let case = format!("approved as {approvals:?}, removed with the show's card: {through_show}");
            let named = Named::default();
            let (a, task) = named_stack(named.clone()).await;
            let card = card_of(&catalog(&a, "series").await, SEASON);
            assert_eq!(imdb_of(&card), None, "the catalogue doesn't name the show");
            create_kids(&a, json!({})).await;
            let child = second_kids(&a).await;
            for imdb in &approvals {
                approve_named(&a, &named, *imdb, &child, &card).await;
            }
            let detail = open(&a, &card).await["item"].clone();
            assert_eq!(imdb_of(&detail).as_deref(), Some(SHOW), "Details names the show");
            assert_eq!(approved_ids(&a, &child).await.len(), approvals.len(), "{case}");
            assert!(listed(&a, &child).await, "{case}");
            let status = remove(&a, &child, if through_show { &detail } else { &card }).await;
            let left = approved_ids(&a, &child).await.len();
            results.push((case.clone(), status.as_u16(), left, listed(&a, &child).await));
            expected.push((case, 200, 0, false));
            task.abort();
        }
    }
    assert_eq!(results, expected, "status, approvals left, still listed");
}

#[tokio::test]
async fn removing_an_approval_keeps_the_one_of_another_title_under_the_same_id() {
    let named = Named::default();
    let (a, task) = named_stack(named.clone()).await;
    let card = card_of(&catalog(&a, "series").await, SEASON);
    create_kids(&a, json!({})).await;
    let child = second_kids(&a).await;
    approve_named(&a, &named, Some(OTHER), &child, &card).await;
    approve_named(&a, &named, Some(SHOW), &child, &card).await;
    let detail = open(&a, &card).await["item"].clone();
    assert_eq!(remove(&a, &child, &detail).await, StatusCode::OK);
    assert_eq!(approved_ids(&a, &child).await, vec![Some(OTHER.to_owned())]);
    assert!(!listed(&a, &child).await, "the other title's approval doesn't show this one");
    task.abort();
}
