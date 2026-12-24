use super::*;

const SEASON: &str = "kitsu:11";
const SHOW: &str = "tt0409591";

async fn stack() -> (App, tokio::task::JoinHandle<()>) {
    let meta = get(|AxumPath((_, _, id)): AxumPath<(String, String, String)>| async move {
        Json(match id.trim_end_matches(".json") {
            SEASON => json!({"meta":{"id":SEASON,"type":"series","name":"Season","kitsu_id":"11","certification":"PG",
                "videos":[{"id":"kitsu:11:1","season":1,"episode":1},{"id":"kitsu:11:2","season":1,"episode":2}]}}),
            SHOW => json!({"meta":{"id":SHOW,"type":"series","name":"Show","tvdb_id":"78857","certification":"R",
                "videos":[{"id":"tt0409591:1:1","season":1,"episode":1},{"id":"tt0409591:1:2","season":1,"episode":2},{"id":"tt0409591:2:1","season":2,"episode":1}]}}),
            _ => json!({}),
        })
    });
    let routes = Router::new()
        .route("/a/:addon/meta/:kind/:id", meta)
        .route(
            "/a/:addon/catalog/:kind/:catalog",
            get(|| async { Json(json!({"metas":[{"id":SEASON,"type":"series","name":"Season"}]})) }),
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
    let mut a = crate::auth_integration_tests::fixture();
    a.addons.allow_test_loopback = true;
    a.simkl = Arc::new(crate::simkl::Service::fixture(&format!("http://{address}")));
    for (id, manifest) in [
        (
            4i64,
            json!({"id":"shows","name":"Shows","resources":["meta"],"types":["series"],"idPrefixes":["tt"]}),
        ),
        (
            16i64,
            json!({"id":"seasons","name":"Seasons","resources":["meta","catalog"],"types":["series"],"idPrefixes":["kitsu"],"catalogs":[{"id":"seasons","type":"series"}]}),
        ),
    ] {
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

async fn second_kids(a: &App) -> String {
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

async fn approve(a: &App, profile: &str, card: &Value) {
    let (status, body) = request(
        a,
        "member-token-1",
        "POST",
        &format!("/api/profiles/{profile}/approvals"),
        json!({"type":"series","id":SEASON,"approved":true,"metadata_origin":card["metadata_origin"],"card":card}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "approve for {profile}: {body}");
}

async fn open(a: &App, card: &Value) -> Value {
    let (status, body) = detail(a, "series", card).await;
    assert_eq!(status, StatusCode::OK, "details: {body}");
    body
}

async fn listed(a: &App, profile: &str) -> bool {
    switch(a, profile).await;
    let listed = catalog_ids(a, "series").await == vec![SEASON];
    unlock(a).await;
    assert_eq!(leave(a, None).await.0, StatusCode::OK);
    listed
}

fn revision_of(a: &App, profile: &str) -> i64 {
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
