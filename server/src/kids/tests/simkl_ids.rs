use super::blocked_versions::{blocks, enter, find_source, play, set_block};
use super::release_ratings::{approve, forget, open, revision_of, Named, FILM_IMDB, SHOW};
use super::*;

const FILM: &str = "simkl:movie:42";
const SERIES: &str = "simkl:tv:43";
const OTHER_FILM: &str = "simkl:movie:44";
const OTHER_IMDB: &str = "tt0000044";
const LISTS_SIMKL_IDS: i64 = 6;
const PLAIN_SERIES: &str = "simkl:45";
const PLAIN_FILM: &str = "simkl:46";
const UNRATED_FILM: &str = "simkl:movie:47";
const EVERYWHERE: [&str; 6] = ["saved", "library", "membership", "home", "opened", "played"];

struct Document {
    imdb: Named,
    certification: Named,
    address: std::net::SocketAddr,
}

async fn stack() -> (App, Document, tokio::task::JoinHandle<()>) {
    stack_on(crate::auth_integration_tests::fixture()).await
}

async fn stack_on(mut a: App) -> (App, Document, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let document = Document { imdb: Named::default(), certification: Named::default(), address };
    *document.imdb.lock().unwrap() = Some(FILM_IMDB);
    let (imdb, certification) = (document.imdb.clone(), document.certification.clone());
    let meta = get(move |AxumPath((addon, _, id)): AxumPath<(String, String, String)>| {
        let own = addon == LISTS_SIMKL_IDS.to_string();
        let rating = if own { "R" } else { "PG" };
        let (imdb, certification) = (*imdb.lock().unwrap(), certification.lock().unwrap().unwrap_or("PG"));
        async move {
            Json(match id.trim_end_matches(".json") {
                FILM => json!({"meta":{"id":FILM,"type":"movie","name":"Film","imdb_id":imdb,"certification":rating}}),
                UNRATED_FILM => json!({"meta":{"id":UNRATED_FILM,"type":"movie","name":"Unrated film","certification":own.then_some("G")}}),
                FILM_IMDB => json!({"meta":{"id":FILM_IMDB,"type":"movie","name":"Film","certification":certification}}),
                other @ (OTHER_FILM | OTHER_IMDB) => json!({"meta":{"id":other,"type":"movie","name":"Other film","imdb_id":OTHER_IMDB,"certification":"PG"}}),
                SERIES => json!({"meta":{"id":SERIES,"type":"series","name":"Show","imdb_id":SHOW,"certification":rating,
                    "videos":[{"id":"simkl:tv:43:1:1","season":1,"episode":1}]}}),
                PLAIN_FILM => json!({"meta":{"id":PLAIN_FILM,"type":"movie","name":"Plain film"}}),
                PLAIN_SERIES => json!({"meta":{"id":PLAIN_SERIES,"type":"series","name":"Plain show",
                    "videos":[{"id":"simkl:45:1","season":1,"episode":1}]}}),
                SHOW => json!({"meta":{"id":SHOW,"type":"series","name":"Show","certification":"PG",
                    "videos":[{"id":"tt0409591:1:1","season":1,"episode":1}]}}),
                _ => json!({}),
            })
        }
    });
    let metas = get(|AxumPath(path): AxumPath<Vec<(String, String)>>| async move {
        let (kind, ids) = match (path[0].1 == LISTS_SIMKL_IDS.to_string(), path[1].1 == "movie") {
            (true, true) => ("movie", vec![(FILM, "R"), (UNRATED_FILM, "G"), (PLAIN_FILM, "PG")]),
            (true, false) => ("series", vec![(SERIES, "R"), (PLAIN_SERIES, "PG")]),
            (false, true) => ("movie", vec![(FILM_IMDB, "PG"), (OTHER_IMDB, "PG")]),
            (false, false) => ("series", vec![(SHOW, "PG")]),
        };
        let metas: Vec<Value> =
            ids.into_iter().map(|(id, rating)| json!({"id":id,"type":kind,"name":"Listed","certification":rating})).collect();
        Json(json!({"metas":metas}))
    });
    let routes = Router::new()
        .route("/a/:addon/meta/:kind/:id", meta)
        .route("/a/:addon/catalog/:kind/:catalog", metas.clone())
        .route("/a/:addon/catalog/:kind/:catalog/:extra", metas)
        .route(
            "/a/:addon/stream/:kind/:id",
            get(|| async { Json(json!({"streams":[{"url":"http://fixture.invalid/film.mp4","name":"Fixture"}]})) }),
        )
        .fallback(|method: axum::http::Method, uri: axum::http::Uri| async move {
            if crate::test_support::is_port_probe(&method, uri.path()) {
                StatusCode::OK
            } else {
                StatusCode::NOT_FOUND
            }
        });
    let task = crate::test_support::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    a.addons.allow_test_loopback = true;
    a.simkl = Arc::new(crate::simkl::Service::fixture(&format!("http://{address}")));
    let manifest = json!({"id":"lists","name":"Lists","resources":["meta","catalog","stream"],"types":["series","movie"],"idPrefixes":["tt","simkl"],
        "catalogs":[{"id":"series","type":"series","extra":[{"name":"search"}]},{"id":"movies","type":"movie","extra":[{"name":"search"}]}]});
    a.db.lock()
        .unwrap()
        .execute(
            "INSERT INTO addons(id,name,manifest_url,manifest,account_id)VALUES(4,'Lists',?1,?2,1)",
            params![format!("http://{address}/a/4/manifest.json"), manifest.to_string()],
        )
        .unwrap();
    crate::test_support::encrypt_fixture_sources(&a);
    (a, document, task)
}

struct Title {
    kind: &'static str,
    simkl: &'static str,
    imdb: &'static str,
}

const TITLES: [Title; 2] = [
    Title { kind: "movie", simkl: FILM, imdb: FILM_IMDB },
    Title { kind: "series", simkl: SERIES, imdb: SHOW },
];

fn by_simkl(kind: &str, id: &str) -> Value {
    json!({"identity":{"id":id,"kind":kind,"ids":[]},"provider_id":"simkl","title":"Listed","badges":[],"metadata_origin":{"provider_id":"simkl"}})
}

async fn cards(a: &App) -> Vec<Value> {
    let mut cards = vec![by_simkl("movie", FILM), by_simkl("movie", OTHER_FILM), by_simkl("series", SERIES)];
    for (kind, ids) in [("movie", vec![FILM_IMDB, OTHER_IMDB]), ("series", vec![SHOW])] {
        let listed = catalog(a, kind).await;
        cards.extend(ids.into_iter().map(|id| card_of(&listed, id)));
    }
    cards
}

fn id_of(card: &Value) -> &str {
    card["identity"]["id"].as_str().unwrap()
}

async fn save(a: &App, profile: &str, card: &Value) {
    let mut card = card.clone();
    card.as_object_mut().unwrap().remove("metadata_origin");
    card["provider_id"] = json!("library");
    let path = format!("/api/profiles/{profile}/library");
    let (status, body) = request(a, "member-token-1", "PUT", &path, json!({"card":card})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

async fn played(a: &App, card: &Value) -> bool {
    let mut id = id_of(card).to_owned();
    let mut wanted = card.clone();
    if card["identity"]["kind"] == "series" {
        let (status, body) = detail(a, "series", card).await;
        if status != StatusCode::OK {
            return false;
        }
        wanted = body["episodes"][0].clone();
        id = id_of(&wanted).to_owned();
    }
    let source = json!({"type":card["identity"]["kind"],"id":id,"metadata_origin":wanted["metadata_origin"],"card":wanted,"only_addons":true});
    match find_source(a, source).await {
        Ok(source) => play(a, &source).await == StatusCode::ACCEPTED,
        Err(_) => false,
    }
}

async fn served(a: &App, profile: &str, cards: &[Value]) -> Vec<(String, Vec<&'static str>)> {
    let mut pages = Vec::new();
    for (place, path) in [
        ("saved", format!("/api/profiles/{profile}/favorites/page")),
        ("library", format!("/api/v4/profiles/{profile}/library")),
        ("membership", format!("/api/profiles/{profile}/library/membership")),
        ("home", format!("/api/v4/profiles/{profile}/home/rows")),
    ] {
        let (status, page) = request(a, "member-token-1", "GET", &path, Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{path}: {page}");
        pages.push((place, page.to_string()));
    }
    let mut served = Vec::new();
    for card in cards {
        let id = id_of(card);
        let mut places: Vec<_> =
            pages.iter().filter(|(_, page)| page.contains(&format!("\"{id}\""))).map(|(place, _)| *place).collect();
        if detail(a, card["identity"]["kind"].as_str().unwrap(), card).await.0 == StatusCode::OK {
            places.push("opened");
        }
        if played(a, card).await {
            places.push("played");
        }
        served.push((id.to_owned(), places));
    }
    served
}

fn shown(cards: &[Value], hidden: &[&str]) -> Vec<(String, Vec<&'static str>)> {
    cards
        .iter()
        .map(|card| {
            let id = id_of(card);
            (id.to_owned(), if hidden.contains(&id) { Vec::new() } else { EVERYWHERE.to_vec() })
        })
        .collect()
}

async fn child_with_a_library(a: &App, cards: &[Value]) -> String {
    for card in cards {
        open(a, card).await;
        save(a, "1", card).await;
    }
    let child = create_kids(a, json!({})).await;
    enter(a, &child).await;
    for card in cards {
        save(a, &child, card).await;
    }
    child
}

#[tokio::test]
async fn a_title_blocked_under_one_of_its_ids_is_hidden_under_both_until_either_is_unblocked() {
    let (a, _, task) = stack().await;
    let cards = cards(&a).await;
    let child = child_with_a_library(&a, &cards).await;
    assert_eq!(served(&a, &child, &cards).await, shown(&cards, &[]), "nothing blocked");
    let mut results = Vec::new();
    let mut expected = Vec::new();
    for title in TITLES {
        for blocked in [title.imdb, title.simkl] {
            for unblocked in [title.imdb, title.simkl] {
                let case = format!("blocked as {blocked}, unblocked as {unblocked}");
                let answered = set_block(&a, &child, (title.kind, blocked, true)).await;
                let during = served(&a, &child, &cards).await;
                let lifted = set_block(&a, &child, (title.kind, unblocked, false)).await;
                results.push((case.clone(), answered, during, lifted, blocks(&a, &child).await, served(&a, &child, &cards).await));
                expected.push((case, true, shown(&cards, &[title.imdb, title.simkl]), false, Vec::new(), shown(&cards, &[])));
                for id in [title.imdb, title.simkl] {
                    set_block(&a, &child, (title.kind, id, false)).await;
                }
            }
        }
    }
    assert_eq!(results, expected, "blocked in the reply, where each title is served, blocked after unblocking, blocks left, served then");
    set_block(&a, &child, ("movie", FILM_IMDB, true)).await;
    assert_eq!(leave(&a, None).await.0, StatusCode::OK);
    assert_eq!(served(&a, "1", &cards).await, shown(&cards, &[]), "a profile without limits");
    task.abort();
}

#[tokio::test]
async fn an_approval_covers_the_simkl_id_of_the_title_until_it_is_removed() {
    let (a, document, task) = stack().await;
    let cards = cards(&a).await;
    let child = child_with_a_library(&a, &cards).await;
    policy(&a, &child, json!({"enabled":true,"max_age":6})).await;
    let films = [cards[0].clone(), card_of(&cards, FILM_IMDB)];
    let mut history = Vec::new();
    for step in ["not approved", "approved", "removed", "approved again", "rated for adults"] {
        unlock(&a).await;
        match step {
            "approved" | "approved again" => approve(&a, &child, &films[1]).await,
            "removed" => {
                let film = &films[1];
                let removal = json!({"type":"movie","id":FILM_IMDB,"approved":false,"metadata_origin":film["metadata_origin"],"card":film});
                let path = format!("/api/profiles/{child}/approvals");
                assert_eq!(request(&a, "member-token-1", "POST", &path, removal).await.0, StatusCode::OK);
            }
            "rated for adults" => {
                *document.certification.lock().unwrap() = Some("NC-17");
                assert_eq!(leave(&a, None).await.0, StatusCode::OK);
                forget(&a, &films[1]).await;
                open(&a, &films[1]).await;
                enter(&a, &child).await;
            }
            _ => {}
        }
        let mut opened = Vec::new();
        for film in &films {
            opened.push(detail(&a, "movie", film).await.0.as_u16());
        }
        opened.push(detail(&a, "movie", &cards[1]).await.0.as_u16());
        history.push((step, opened));
    }
    assert_eq!(
        history,
        [
            ("not approved", vec![403, 403, 403]),
            ("approved", vec![200, 200, 403]),
            ("removed", vec![403, 403, 403]),
            ("approved again", vec![200, 200, 403]),
            ("rated for adults", vec![403, 403, 403]),
        ],
        "Details by the Simkl id, by the IMDb id, and of another film"
    );
    task.abort();
}

#[tokio::test]
async fn titles_approved_under_their_simkl_ids_stay_approved() {
    let (a, _, task) = stack().await;
    let cards = cards(&a).await;
    let child = child_with_a_library(&a, &cards).await;
    policy(&a, &child, json!({"enabled":true,"max_age":6})).await;
    unlock(&a).await;
    let ids: Vec<_> = cards.iter().map(id_of).collect();
    assert_eq!(served(&a, &child, &cards).await, shown(&cards, &ids), "nothing approved");
    for card in cards.iter().filter(|card| [FILM, SERIES].contains(&id_of(card))) {
        approve(&a, &child, card).await;
    }
    let hidden: Vec<_> = ids.into_iter().filter(|id| ![FILM, SERIES].contains(id)).collect();
    assert_eq!(served(&a, &child, &cards).await, shown(&cards, &hidden));
    task.abort();
}

#[tokio::test]
async fn a_simkl_title_named_while_it_is_blocked_is_hidden_and_stays_hidden() {
    let (a, document, task) = stack().await;
    let film = by_simkl("movie", FILM);
    *document.imdb.lock().unwrap() = None;
    open(&a, &film).await;
    save(&a, "1", &film).await;
    let child = create_kids(&a, json!({})).await;
    enter(&a, &child).await;
    save(&a, &child, &film).await;
    set_block(&a, &child, ("movie", FILM_IMDB, true)).await;
    let start = revision_of(&a, &child);
    let mut history = Vec::new();
    for imdb in [None, Some(FILM_IMDB), Some(FILM_IMDB), None] {
        *document.imdb.lock().unwrap() = imdb;
        assert_eq!(leave(&a, None).await.0, StatusCode::OK);
        forget(&a, &film).await;
        open(&a, &film).await;
        enter(&a, &child).await;
        let served = served(&a, &child, std::slice::from_ref(&film)).await;
        history.push((imdb, served[0].1.len(), revision_of(&a, &child) - start));
    }
    assert_eq!(
        history,
        [(None, EVERYWHERE.len(), 0), (Some(FILM_IMDB), 0, 1), (Some(FILM_IMDB), 0, 1), (None, 0, 1)],
        "the document's IMDb id, places that serve the film, how far the policy revision moved"
    );
    task.abort();
}

#[tokio::test]
async fn documents_stored_by_an_earlier_version_are_covered_after_an_update() {
    let (a, _, task) = stack().await;
    let cards = cards(&a).await;
    let child = child_with_a_library(&a, &cards).await;
    {
        let db = a.db.lock().unwrap();
        db.execute_batch("DROP INDEX kids_origin_title;ALTER TABLE kids_origin_media DROP COLUMN title_key;").unwrap();
        for _ in 0..2 {
            crate::kids::scoped::init(&db).unwrap();
        }
    }
    assert_eq!(served(&a, &child, &cards).await, shown(&cards, &[]), "nothing blocked");
    for title in TITLES {
        set_block(&a, &child, (title.kind, title.imdb, true)).await;
    }
    assert_eq!(served(&a, &child, &cards).await, shown(&cards, &[FILM, FILM_IMDB, SERIES, SHOW]));
    task.abort();
}

async fn listed_under_simkl_ids(a: &App, kind: &str) -> Vec<Value> {
    let path = format!("/api/discover?type={kind}&catalog={kind}&addon_id={LISTS_SIMKL_IDS}");
    let (status, page) = request(a, "member-token-1", "GET", &path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    page["cards"].as_array().unwrap().clone()
}

async fn answers(a: &App, profile: &str, card: &Value) -> Vec<(&'static str, StatusCode, Option<String>)> {
    let refusal = |body: &Value| body["error"].as_str().map(str::to_owned);
    let kind = card["identity"]["kind"].as_str().unwrap();
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query.append_pair("metadata_origin", &card["metadata_origin"].to_string());
    query.append_pair("card", &card.to_string());
    let path = format!("/api/v4/profiles/{profile}/detail/{kind}/{}?{}", id_of(card), query.finish());
    let (page, details) = request(a, "member-token-1", "GET", &path, Value::Null).await;
    let (opened, document) = detail(a, kind, card).await;
    let wanted = document["episodes"].as_array().and_then(|episodes| episodes.first()).unwrap_or(card);
    let source = json!({"type":kind,"id":wanted["identity"]["id"],"metadata_origin":wanted["metadata_origin"],"card":wanted,"only_addons":true});
    let played = match find_source(a, source).await {
        Ok(source) => play(a, &source).await,
        Err(status) => status,
    };
    let path = format!("/api/profiles/{profile}/library");
    let (saved, library) = request(a, "member-token-1", "PUT", &path, json!({"card":card})).await;
    vec![
        ("details", page, refusal(&details)),
        ("opened", opened, refusal(&document)),
        ("played", played, None),
        ("saved", saved, refusal(&library)),
    ]
}

fn lists_simkl_ids(a: &App, document: &Document) {
    let manifest = json!({"id":"simkl-ids","name":"Simkl ids","resources":["meta","catalog","stream"],"types":["series","movie"],"idPrefixes":["simkl"],
        "catalogs":[{"id":"series","type":"series"},{"id":"movie","type":"movie"}]});
    a.db.lock()
        .unwrap()
        .execute(
            "INSERT INTO addons(id,name,manifest_url,manifest,account_id)VALUES(?1,'Simkl ids',?2,?3,1)",
            params![LISTS_SIMKL_IDS, format!("http://{}/a/{LISTS_SIMKL_IDS}/manifest.json", document.address), manifest.to_string()],
        )
        .unwrap();
    crate::test_support::encrypt_fixture_sources(a);
}

#[tokio::test]
async fn a_title_an_addon_lists_under_a_simkl_id_is_answered_by_the_limits_of_the_profile_that_asks() {
    let refused = Some("This title is unavailable in this kids profile".to_owned());
    let for_kids = vec![
        ("details", StatusCode::FORBIDDEN, refused.clone()),
        ("opened", StatusCode::FORBIDDEN, refused.clone()),
        ("played", StatusCode::FORBIDDEN, None),
        ("saved", StatusCode::FORBIDDEN, refused),
    ];
    let without_limits = vec![
        ("details", StatusCode::OK, None),
        ("opened", StatusCode::OK, None),
        ("played", StatusCode::ACCEPTED, None),
        ("saved", StatusCode::OK, None),
    ];
    for keeps_answers in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let db = if keeps_answers { Connection::open(dir.path().join("viptv.sqlite")) } else { Connection::open_in_memory() };
        let app = crate::auth_integration_tests::seeded(crate::test_support::app_with_db(db.unwrap()));
        let (a, document, task) = stack_on(app).await;
        assert_eq!(a.read_pool.is_pooled(), keeps_answers);
        lists_simkl_ids(&a, &document);
        let from_simkl = [by_simkl("movie", FILM), by_simkl("series", SERIES)];
        let child = child_with_a_library(&a, &from_simkl).await;
        assert_eq!(leave(&a, None).await.0, StatusCode::OK);
        let mut listed = Vec::new();
        for (kind, ids) in [("movie", vec![FILM, UNRATED_FILM, PLAIN_FILM]), ("series", vec![SERIES, PLAIN_SERIES])] {
            let cards = listed_under_simkl_ids(&a, kind).await;
            listed.extend(ids.into_iter().map(|id| card_of(&cards, id)));
        }
        for turn in ["first", "second"] {
            enter(&a, &child).await;
            for card in &listed {
                assert_eq!(card["metadata_origin"]["connection_id"], format!("addon:{LISTS_SIMKL_IDS}"));
                assert_eq!(answers(&a, &child, card).await, for_kids, "{} in a kids profile, {turn} time", id_of(card));
            }
            for kind in ["movie", "series"] {
                assert_eq!(listed_under_simkl_ids(&a, kind).await, Vec::<Value>::new(), "{turn} time");
            }
            assert_eq!(served(&a, &child, &from_simkl).await, shown(&from_simkl, &[]), "rated by Simkl, {turn} time");
            let unrated = detail(&a, "movie", &by_simkl("movie", UNRATED_FILM)).await;
            assert_eq!(unrated.0, StatusCode::FORBIDDEN, "not rated by Simkl, {turn} time");
            assert_eq!(leave(&a, None).await.0, StatusCode::OK);
            for card in &listed {
                assert_eq!(answers(&a, "1", card).await, without_limits, "{} without limits, {turn} time", id_of(card));
            }
        }
        task.abort();
    }
}
