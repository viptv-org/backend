use super::blocked_versions::{blocks, enter, find_source, play, set_block};
use super::release_ratings::{approve, forget, open, revision_of, Named, FILM_IMDB, SHOW};
use super::*;

const FILM: &str = "simkl:movie:42";
const SERIES: &str = "simkl:tv:43";
const OTHER_FILM: &str = "simkl:movie:44";
const OTHER_IMDB: &str = "tt0000044";
const LISTS_SIMKL_IDS: i64 = 6;
const LISTS_THEM_TOO: i64 = 7;
const LISTS_BOTH: i64 = 8;
const PLAIN_SERIES: &str = "simkl:45";
const PLAIN_FILM: &str = "simkl:46";
const UNRATED_FILM: &str = "simkl:movie:47";
const BORROWS_EPISODES: &str = "simkl:48";
const FILM_ELSEWHERE: &str = "film:49";
const OWN_SHOW: &str = "show:9";
const EVERYWHERE: [&str; 6] = ["saved", "library", "membership", "home", "opened", "played"];

struct Document {
    imdb: Named,
    series_imdb: Named,
    certification: Named,
    listed_rating: Named,
    imdb_certification: Named,
    plain_ids_name_imdb: Arc<std::sync::atomic::AtomicBool>,
    address: std::net::SocketAddr,
}

async fn stack() -> (App, Document, tokio::task::JoinHandle<()>) {
    stack_on(crate::auth_integration_tests::fixture()).await
}

async fn stack_on(mut a: App) -> (App, Document, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let document = Document {
        imdb: Named::default(),
        series_imdb: Named::default(),
        certification: Named::default(),
        listed_rating: Named::default(),
        imdb_certification: Named::default(),
        plain_ids_name_imdb: Arc::default(),
        address,
    };
    *document.imdb.lock().unwrap() = Some(FILM_IMDB);
    let (imdb, series_imdb) = (document.imdb.clone(), document.series_imdb.clone());
    let (certification, listed_rating) = (document.certification.clone(), document.listed_rating.clone());
    let (imdb_certification, plain_ids_name_imdb) = (document.imdb_certification.clone(), document.plain_ids_name_imdb.clone());
    let meta = get(move |AxumPath((addon, _, id)): AxumPath<(String, String, String)>| {
        let own = [LISTS_SIMKL_IDS, LISTS_THEM_TOO].iter().any(|listing| addon == listing.to_string());
        let listed_rating = listed_rating.lock().unwrap().unwrap_or("R");
        let rating = if own { listed_rating } else { "PG" };
        let (imdb, series_imdb) = (*imdb.lock().unwrap(), series_imdb.lock().unwrap().unwrap_or(SHOW));
        let certification = certification.lock().unwrap().unwrap_or("PG");
        let imdb_certification = *imdb_certification.lock().unwrap();
        let plain = |imdb: &'static str| plain_ids_name_imdb.load(Ordering::SeqCst).then_some(imdb);
        let (plain_film_imdb, plain_series_imdb) = (plain(FILM_IMDB), plain(SHOW));
        async move {
            Json(match id.trim_end_matches(".json") {
                FILM => json!({"meta":{"id":FILM,"type":"movie","name":"Film","imdb_id":imdb,"certification":if own { rating } else { certification }}}),
                UNRATED_FILM => json!({"meta":{"id":UNRATED_FILM,"type":"movie","name":"Unrated film","certification":own.then_some("G")}}),
                FILM_IMDB => json!({"meta":{"id":FILM_IMDB,"type":"movie","name":"Film","certification":imdb_certification.unwrap_or(certification)}}),
                FILM_ELSEWHERE => json!({"meta":{"id":FILM_ELSEWHERE,"type":"movie","name":"Film","imdb_id":FILM_IMDB,"certification":imdb_certification}}),
                other @ (OTHER_FILM | OTHER_IMDB) => json!({"meta":{"id":other,"type":"movie","name":"Other film","imdb_id":OTHER_IMDB,"certification":"PG"}}),
                SERIES => json!({"meta":{"id":SERIES,"type":"series","name":"Show","imdb_id":series_imdb,"certification":rating,
                    "videos":[{"id":"simkl:tv:43:1:1","season":1,"episode":1}]}}),
                PLAIN_FILM => json!({"meta":{"id":PLAIN_FILM,"type":"movie","name":"Plain film","imdb_id":plain_film_imdb}}),
                PLAIN_SERIES => json!({"meta":{"id":PLAIN_SERIES,"type":"series","name":"Plain show","imdb_id":plain_series_imdb,
                    "videos":[{"id":"simkl:45:1","season":1,"episode":1}]}}),
                BORROWS_EPISODES => json!({"meta":{"id":BORROWS_EPISODES,"type":"series","name":"Another show","certification":listed_rating,
                    "videos":[{"id":"tt0409591:1:1","season":1,"episode":1},{"id":"show:9:1","season":1,"episode":2}]}}),
                OWN_SHOW => json!({"meta":{"id":OWN_SHOW,"type":"series","name":"Own show","certification":"PG",
                    "videos":[{"id":"show:9:1","season":1,"episode":1}]}}),
                SHOW => json!({"meta":{"id":SHOW,"type":"series","name":"Show","certification":imdb_certification.unwrap_or("PG"),
                    "videos":[{"id":"tt0409591:1:1","season":1,"episode":1}]}}),
                _ => json!({}),
            })
        }
    });
    let metas = get(|AxumPath(path): AxumPath<Vec<(String, String)>>| async move {
        let own = [LISTS_SIMKL_IDS, LISTS_THEM_TOO].iter().any(|listing| path[0].1 == listing.to_string());
        let (kind, ids) = match (own, path[1].1 == "movie") {
            (_, false) if path[0].1 == LISTS_BOTH.to_string() => ("series", vec![(SHOW, "PG"), (OWN_SHOW, "PG"), (BORROWS_EPISODES, "R")]),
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
            get(|AxumPath((addon, _, _)): AxumPath<(String, String, String)>| async move {
                Json(json!({"streams":[{"url":"http://fixture.invalid/film.mp4","name":format!("Fixture {addon}")}]}))
            }),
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

async fn listed_by(a: &App, addon: i64, kind: &str) -> Vec<Value> {
    let path = format!("/api/discover?type={kind}&catalog={kind}&addon_id={addon}");
    let (status, page) = request(a, "member-token-1", "GET", &path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    page["cards"].as_array().unwrap().clone()
}

async fn listed_under_simkl_ids(a: &App, kind: &str) -> Vec<Value> {
    listed_by(a, LISTS_SIMKL_IDS, kind).await
}

async fn started(a: &App, card: &Value) -> StatusCode {
    let identity = &card["identity"];
    let source = json!({"type":identity["kind"],"id":identity["id"],"metadata_origin":card["metadata_origin"],"card":card,"only_addons":true});
    match find_source(a, source).await {
        Ok(source) => play(a, &source).await,
        Err(status) => status,
    }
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
    let episode = document["episodes"].as_array().and_then(|episodes| episodes.first());
    assert_eq!(episode.is_some(), kind == "series" && opened == StatusCode::OK, "an episode of {}", id_of(card));
    let played = started(a, episode.unwrap_or(card)).await;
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
    lists(a, document, LISTS_SIMKL_IDS, &["simkl"]);
}

fn lists(a: &App, document: &Document, addon: i64, prefixes: &[&str]) {
    let extra = json!([{"name":"search"}]);
    let manifest = json!({"id":format!("lists-{addon}"),"name":"Simkl ids","resources":["meta","catalog","stream"],"types":["series","movie"],"idPrefixes":prefixes,
        "catalogs":[{"id":"series","type":"series","extra":extra},{"id":"movie","type":"movie","extra":extra}]});
    a.db.lock()
        .unwrap()
        .execute(
            "INSERT INTO addons(id,name,manifest_url,manifest,account_id)VALUES(?1,'Simkl ids',?2,?3,1)",
            params![addon, format!("http://{}/a/{addon}/manifest.json", document.address), manifest.to_string()],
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

fn holds(origins: &Value, page: &Value, card: &Value) -> bool {
    match page {
        Value::Array(values) => values.iter().any(|value| holds(origins, value, card)),
        Value::Object(fields) => {
            let origin = page["o"].as_u64().map_or(&page["metadata_origin"], |index| &origins[index as usize]);
            page["identity"]["id"] == card["identity"]["id"] && *origin == card["metadata_origin"]
                || fields.values().any(|value| holds(origins, value, card))
        }
        _ => false,
    }
}

async fn places(a: &App, profile: &str, card: &Value) -> Vec<&'static str> {
    let addon = card["metadata_origin"]["connection_id"].as_str().unwrap().trim_start_matches("addon:");
    let kind = card["identity"]["kind"].as_str().unwrap();
    let mut places = Vec::new();
    for (place, path) in [
        ("catalog", format!("/api/discover?type={kind}&catalog={kind}&addon_id={addon}")),
        ("search", "/api/search?query=Listed".to_owned()),
        ("library", format!("/api/v4/profiles/{profile}/library")),
        ("membership", format!("/api/profiles/{profile}/library/membership")),
        ("home", format!("/api/v4/profiles/{profile}/home/rows")),
    ] {
        let (status, page) = request(a, "member-token-1", "GET", &path, Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{path}: {page}");
        if holds(&page["origins"], &page, card) {
            places.push(place);
        }
    }
    places
}

type Answers = Vec<(&'static str, StatusCode, Option<String>)>;

async fn state(a: &App, profile: &str, card: &Value) -> (Answers, Vec<&'static str>) {
    let answers = answers(a, profile, card).await;
    (answers, places(a, profile, card).await)
}

fn closed() -> (Answers, Vec<&'static str>) {
    let refused = Some("This title is unavailable in this kids profile".to_owned());
    let answers = vec![
        ("details", StatusCode::FORBIDDEN, refused.clone()),
        ("opened", StatusCode::FORBIDDEN, refused.clone()),
        ("played", StatusCode::FORBIDDEN, None),
        ("saved", StatusCode::FORBIDDEN, refused),
    ];
    (answers, Vec::new())
}

fn available() -> (Answers, Vec<&'static str>) {
    let answers = vec![
        ("details", StatusCode::OK, None),
        ("opened", StatusCode::OK, None),
        ("played", StatusCode::ACCEPTED, None),
        ("saved", StatusCode::OK, None),
    ];
    (answers, vec!["catalog", "search", "library", "membership", "home"])
}

pub(super) async fn decide(a: &App, profile: &str, card: &Value, approved: bool) -> (StatusCode, Value) {
    let identity = &card["identity"];
    let body = json!({"type":identity["kind"],"id":identity["id"],"approved":approved,"metadata_origin":card["metadata_origin"],"card":card});
    request(a, "member-token-1", "POST", &format!("/api/profiles/{profile}/approvals"), body).await
}

pub(super) async fn approvals(a: &App, profile: &str) -> Vec<(String, Value)> {
    let path = format!("/api/profiles/{profile}/approvals");
    let (status, body) = request(a, "member-token-1", "GET", &path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut approvals: Vec<_> = body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| (item["id"].as_str().unwrap().to_owned(), item["metadata_origin"]["connection_id"].clone()))
        .collect();
    approvals.sort_by(|one, other| one.0.cmp(&other.0));
    approvals
}

async fn searched_by_the_parent(a: &App, profile: &str, field: &str) -> Vec<(String, bool)> {
    let path = format!("/api/parent/search?query=Listed&profile_id={profile}");
    let (status, body) = request(a, "member-token-1", "GET", &path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut found: Vec<_> = body["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["addon_id"] == LISTS_SIMKL_IDS)
        .flat_map(|row| row["items"].as_array().unwrap())
        .map(|item| (id_of(&item["card"]).to_owned(), item[field].as_bool().unwrap()))
        .collect();
    found.sort();
    found
}

async fn offered(a: &App, profile: &str) -> Vec<(String, bool)> {
    searched_by_the_parent(a, profile, "approval_supported").await
}

async fn marked_blocked(a: &App, profile: &str) -> Vec<String> {
    let found = searched_by_the_parent(a, profile, "blocked").await;
    assert_eq!(found.len(), 5, "{found:?}");
    found.into_iter().filter(|(_, blocked)| *blocked).map(|(id, _)| id).collect()
}

async fn cards_of(a: &App, addon: i64) -> Vec<Value> {
    let mut cards = Vec::new();
    for (kind, ids) in [("movie", vec![FILM, UNRATED_FILM, PLAIN_FILM]), ("series", vec![SERIES, PLAIN_SERIES])] {
        let listed = listed_by(a, addon, kind).await;
        cards.extend(ids.into_iter().map(|id| card_of(&listed, id)));
    }
    cards
}

struct Household {
    a: App,
    child: String,
    listed: Vec<Value>,
    elsewhere: Vec<Value>,
    from_simkl: [Value; 2],
    task: tokio::task::JoinHandle<()>,
}

async fn household(db: Connection) -> Household {
    let app = crate::auth_integration_tests::seeded(crate::test_support::app_with_db(db));
    let (a, document, task) = stack_on(app).await;
    lists_simkl_ids(&a, &document);
    lists(&a, &document, LISTS_THEM_TOO, &["simkl"]);
    let from_simkl = [by_simkl("movie", FILM), by_simkl("series", SERIES)];
    let child = child_with_a_library(&a, &from_simkl).await;
    assert_eq!(leave(&a, None).await.0, StatusCode::OK);
    let (listed, elsewhere) = (cards_of(&a, LISTS_SIMKL_IDS).await, cards_of(&a, LISTS_THEM_TOO).await);
    enter(&a, &child).await;
    Household { a, child, listed, elsewhere, from_simkl, task }
}

async fn decide_all(home: &Household, approved: bool) {
    unlock(&home.a).await;
    for card in &home.listed {
        let answer = decide(&home.a, &home.child, card, approved).await;
        assert_eq!(answer, (StatusCode::OK, json!({"approved":approved})), "{}", id_of(card));
    }
}

async fn only_approved_entries_are_open(home: &Household, step: &str, approved: bool) {
    let (a, child) = (&home.a, &home.child);
    let approvals = approvals(a, child).await;
    assert_eq!(approvals.len(), if approved { home.listed.len() } else { 0 }, "{step}: {approvals:?}");
    assert!(approvals.iter().all(|(_, addon)| *addon == format!("addon:{LISTS_SIMKL_IDS}")), "{step}: {approvals:?}");
    for card in &home.listed {
        let expected = if approved { available() } else { closed() };
        assert_eq!(state(a, child, card).await, expected, "{}, {step}", id_of(card));
    }
    for card in &home.elsewhere {
        assert_eq!(state(a, child, card).await, closed(), "{} of another add-on, {step}", id_of(card));
    }
    assert_eq!(served(a, child, &home.from_simkl).await, shown(&home.from_simkl, &[]), "rated by Simkl, {step}");
    let unrated = detail(a, "movie", &by_simkl("movie", UNRATED_FILM)).await;
    assert_eq!(unrated.0, StatusCode::FORBIDDEN, "not rated by Simkl, {step}");
}

async fn an_approval_opens_only_its_own_entry(db: Connection) {
    let home = Box::pin(household(db)).await;
    let supported = [PLAIN_SERIES, PLAIN_FILM, FILM, UNRATED_FILM, SERIES].map(|id| (id.to_owned(), true));
    assert_eq!(offered(&home.a, &home.child).await, supported, "parent search");
    Box::pin(only_approved_entries_are_open(&home, "not approved", false)).await;
    for (step, approved) in [("approved", true), ("removed", false), ("approved again", true), ("removed again", false)] {
        Box::pin(decide_all(&home, approved)).await;
        Box::pin(only_approved_entries_are_open(&home, step, approved)).await;
    }
    assert_eq!(leave(&home.a, None).await.0, StatusCode::OK);
    for card in home.listed.iter().chain(&home.elsewhere) {
        assert_eq!(Box::pin(state(&home.a, "1", card)).await.0, available().0, "{} without limits", id_of(card));
    }
    home.task.abort();
}

#[tokio::test]
async fn an_approval_opens_an_addons_title_under_a_simkl_id_and_nothing_else_until_it_is_removed() {
    Box::pin(an_approval_opens_only_its_own_entry(Connection::open_in_memory().unwrap())).await;
}

#[tokio::test]
async fn an_approval_of_an_addons_title_under_a_simkl_id_and_its_removal_reach_kept_answers() {
    let dir = tempfile::tempdir().unwrap();
    let db = Connection::open(dir.path().join("viptv.sqlite")).unwrap();
    Box::pin(an_approval_opens_only_its_own_entry(db)).await;
}

#[tokio::test]
async fn an_approval_of_the_same_film_under_another_id_and_one_of_the_addons_entry_stay_apart() {
    let (a, document, task) = stack().await;
    lists_simkl_ids(&a, &document);
    let simkl = by_simkl("movie", FILM);
    open(&a, &simkl).await;
    let imdb = card_of(&catalog(&a, "movie").await, FILM_IMDB);
    open(&a, &imdb).await;
    let entry = card_of(&listed_under_simkl_ids(&a, "movie").await, FILM);
    let child = create_kids(&a, json!({"max_age":6})).await;
    enter(&a, &child).await;
    let films = [&entry, &simkl, &imdb];
    let mut history = Vec::new();
    for approved in [None, Some(&entry), Some(&simkl), Some(&imdb)] {
        if let Some(film) = approved {
            assert_eq!(decide(&a, &child, film, true).await.0, StatusCode::OK);
        }
        let mut opened = Vec::new();
        for film in films {
            opened.push(detail(&a, "movie", film).await.0.as_u16());
        }
        history.push(opened);
        if let Some(film) = approved {
            assert_eq!(decide(&a, &child, film, false).await.0, StatusCode::OK);
        }
    }
    assert_eq!(
        history,
        [[403, 403, 403], [200, 403, 403], [403, 200, 403], [403, 200, 200]],
        "Details of the add-on's entry, of Simkl's film and of the film by its IMDb id: nothing approved, then each of them approved"
    );
    task.abort();
}

#[tokio::test]
async fn a_block_outranks_the_approval_of_an_addons_title_under_a_simkl_id() {
    let (a, document, task) = stack().await;
    lists_simkl_ids(&a, &document);
    let listed = cards_of(&a, LISTS_SIMKL_IDS).await;
    let child = create_kids(&a, json!({})).await;
    enter(&a, &child).await;
    for card in &listed {
        approve(&a, &child, card).await;
        assert_eq!(state(&a, &child, card).await, available(), "{}", id_of(card));
    }
    for (card, blocked) in [(FILM, FILM), (FILM, FILM_IMDB), (SERIES, SERIES), (SERIES, SHOW), (PLAIN_SERIES, PLAIN_SERIES)] {
        let card = card_of(&listed, card);
        let kind = card["identity"]["kind"].as_str().unwrap();
        set_block(&a, &child, (kind, blocked, true)).await;
        assert_eq!(state(&a, &child, &card).await, closed(), "{} blocked as {blocked}", id_of(&card));
        set_block(&a, &child, (kind, blocked, false)).await;
        assert_eq!(state(&a, &child, &card).await, available(), "{} unblocked as {blocked}", id_of(&card));
    }
    task.abort();
}

#[tokio::test]
async fn a_title_an_addon_rates_for_adults_under_a_simkl_id_is_never_opened_by_an_approval() {
    let (a, document, task) = stack().await;
    lists_simkl_ids(&a, &document);
    let listed = cards_of(&a, LISTS_SIMKL_IDS).await;
    let child = create_kids(&a, json!({})).await;
    for card in [card_of(&listed, FILM), card_of(&listed, SERIES)] {
        enter(&a, &child).await;
        *document.listed_rating.lock().unwrap() = Some("NC-17");
        forget(&a, &card).await;
        let (_, refused) = decide(&a, &child, &card, true).await;
        assert_eq!(refused["error"], "Adult titles cannot be approved for kids profiles");
        assert_eq!(state(&a, &child, &card).await, closed(), "{} rated for adults", id_of(&card));
        *document.listed_rating.lock().unwrap() = None;
        forget(&a, &card).await;
        approve(&a, &child, &card).await;
        assert_eq!(state(&a, &child, &card).await, available(), "{} no longer rated for adults", id_of(&card));
        *document.listed_rating.lock().unwrap() = Some("NC-17");
        forget(&a, &card).await;
        assert_eq!(state(&a, &child, &card).await, closed(), "{} rated for adults after its approval", id_of(&card));
        assert_eq!(leave(&a, None).await.0, StatusCode::OK);
    }
    task.abort();
}

#[tokio::test]
async fn an_approved_title_under_a_simkl_id_closes_when_simkl_rates_it_for_adults() {
    let (a, document, task) = stack().await;
    lists_simkl_ids(&a, &document);
    let simkl = by_simkl("movie", FILM);
    open(&a, &simkl).await;
    let entry = card_of(&listed_under_simkl_ids(&a, "movie").await, FILM);
    let child = create_kids(&a, json!({})).await;
    enter(&a, &child).await;
    approve(&a, &child, &entry).await;
    assert_eq!(state(&a, &child, &entry).await, available());
    assert_eq!(leave(&a, None).await.0, StatusCode::OK);
    *document.certification.lock().unwrap() = Some("NC-17");
    forget(&a, &simkl).await;
    open(&a, &simkl).await;
    enter(&a, &child).await;
    assert_eq!(state(&a, &child, &entry).await, closed());
    task.abort();
}

#[tokio::test]
async fn an_episode_of_an_approved_series_under_a_simkl_id_waits_for_a_new_read_when_the_series_names_another_title() {
    let (a, document, task) = stack().await;
    lists_simkl_ids(&a, &document);
    let entry = card_of(&listed_under_simkl_ids(&a, "series").await, SERIES);
    let child = create_kids(&a, json!({})).await;
    enter(&a, &child).await;
    approve(&a, &child, &entry).await;
    let (status, opened) = detail(&a, "series", &entry).await;
    assert_eq!(status, StatusCode::OK, "{opened}");
    let path = format!("/api/profiles/{child}/library");
    let (status, saved) = request(&a, "member-token-1", "PUT", &path, json!({"card":opened["episodes"][0]})).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let mut history = Vec::new();
    for step in ["approved", "names another title", "read again"] {
        assert_eq!(leave(&a, None).await.0, StatusCode::OK);
        match step {
            "names another title" => {
                *document.series_imdb.lock().unwrap() = Some(OTHER_IMDB);
                forget(&a, &entry).await;
                assert_eq!(detail(&a, "series", &opened["item"]).await.0, StatusCode::CONFLICT);
            }
            "read again" => {
                open(&a, &entry).await;
            }
            _ => {}
        }
        enter(&a, &child).await;
        let (status, library) = request(&a, "member-token-1", "GET", &format!("/api/v4/profiles/{child}/library"), Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{library}");
        history.push((step, library.to_string().contains("\"simkl:tv:43:1:1\"")));
    }
    assert_eq!(history, [("approved", true), ("names another title", false), ("read again", true)], "the saved episode in the library");
    task.abort();
}

#[tokio::test]
async fn approving_a_series_leaves_the_shows_whose_episodes_it_borrows_as_they_were() {
    let (a, document, task) = stack().await;
    lists(&a, &document, LISTS_BOTH, &["simkl", "tt", "show"]);
    let listed = listed_by(&a, LISTS_BOTH, "series").await;
    let (shows, borrows) = ([SHOW, OWN_SHOW].map(|id| card_of(&listed, id)), card_of(&listed, BORROWS_EPISODES));
    for show in &shows {
        open(&a, show).await;
    }
    let child = create_kids(&a, json!({})).await;
    enter(&a, &child).await;
    let mut before = Vec::new();
    for show in &shows {
        let (answers, places) = state(&a, &child, show).await;
        assert_eq!(answers, available().0, "{}", id_of(show));
        assert!(["catalog", "search", "library", "home"].iter().all(|place| places.contains(place)), "{}: {places:?}", id_of(show));
        before.push((answers, places));
    }
    for step in ["not approved", "approved", "rated for adults", "removed"] {
        if step == "rated for adults" {
            *document.listed_rating.lock().unwrap() = Some("NC-17");
            forget(&a, &borrows).await;
        } else if step != "not approved" {
            assert_eq!(decide(&a, &child, &borrows, step == "approved").await.0, StatusCode::OK);
        }
        let expected = if step == "approved" { available() } else { closed() };
        for turn in ["first", "second"] {
            for (show, before) in shows.iter().zip(&before) {
                assert_eq!(state(&a, &child, show).await, *before, "{}, {step}, {turn} time", id_of(show));
            }
            assert_eq!(state(&a, &child, &borrows).await, expected, "the series, {step}, {turn} time");
        }
        if step == "approved" {
            let (_, document) = detail(&a, "series", &borrows).await;
            assert_eq!(document["episodes"].as_array().unwrap().len(), 2, "{document}");
        }
    }
    task.abort();
}

async fn sources(a: &App, card: &Value) -> Vec<String> {
    let wanted = json!({"type":card["identity"]["kind"],"id":card["identity"]["id"],"metadata_origin":card["metadata_origin"],"card":card,"only_addons":true});
    let (status, job) = request(a, "member-token-1", "POST", "/api/streams", wanted).await;
    assert_eq!(status, StatusCode::OK, "{job}");
    let poll = format!("/api/streams/{}", job["id"].as_str().unwrap());
    let found = crate::test_support::eventually("the source search finishes", async || {
        let (status, found) = request(a, "member-token-1", "GET", &poll, Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{found}");
        (found["done"] == true).then_some(found)
    })
    .await
    .to_string();
    [4, LISTS_SIMKL_IDS, LISTS_THEM_TOO].iter().map(|addon| format!("Fixture {addon}")).filter(|name| found.contains(name)).collect()
}

#[tokio::test]
async fn an_approved_title_under_a_simkl_id_finds_sources_only_in_the_addon_it_was_approved_in() {
    let (a, document, task) = stack().await;
    lists_simkl_ids(&a, &document);
    lists(&a, &document, LISTS_THEM_TOO, &["simkl"]);
    let simkl = by_simkl("movie", FILM);
    open(&a, &simkl).await;
    let entry = card_of(&listed_under_simkl_ids(&a, "movie").await, FILM);
    let everywhere = ["Fixture 4", "Fixture 6", "Fixture 7"];
    assert_eq!(sources(&a, &entry).await, everywhere, "without limits");
    let child = create_kids(&a, json!({})).await;
    enter(&a, &child).await;
    approve(&a, &child, &entry).await;
    assert_eq!(sources(&a, &entry).await, ["Fixture 6"], "the approved entry in a kids profile");
    assert_eq!(sources(&a, &simkl).await, everywhere, "Simkl's film in a kids profile");
    task.abort();
}

#[tokio::test]
async fn parent_search_marks_an_approved_title_under_a_simkl_id_as_blocked_when_the_block_closes_it() {
    let (a, document, task) = stack().await;
    lists_simkl_ids(&a, &document);
    let listed = cards_of(&a, LISTS_SIMKL_IDS).await;
    let child = create_kids(&a, json!({})).await;
    enter(&a, &child).await;
    for card in &listed {
        approve(&a, &child, card).await;
    }
    assert_eq!(marked_blocked(&a, &child).await, [""; 0], "nothing blocked");
    let mut results = Vec::new();
    let mut expected = Vec::new();
    for (title, blocked) in [(FILM, FILM), (FILM, FILM_IMDB), (SERIES, SERIES), (SERIES, SHOW), (PLAIN_SERIES, PLAIN_SERIES)] {
        let card = card_of(&listed, title);
        let kind = card["identity"]["kind"].as_str().unwrap();
        set_block(&a, &child, (kind, blocked, true)).await;
        let during = (detail(&a, kind, &card).await.0, marked_blocked(&a, &child).await, marked_blocked(&a, "1").await);
        set_block(&a, &child, (kind, blocked, false)).await;
        let after = (detail(&a, kind, &card).await.0, marked_blocked(&a, &child).await);
        results.push((title, blocked, during, after));
        expected.push((title, blocked, (StatusCode::FORBIDDEN, vec![title.to_owned()], Vec::new()), (StatusCode::OK, Vec::new())));
    }
    assert_eq!(results, expected, "Details and the titles marked for the child and for a profile without limits, blocked and unblocked");
    task.abort();
}

#[tokio::test]
async fn parent_search_follows_the_imdb_title_the_addons_entry_names_and_not_the_one_simkl_names() {
    let (a, document, task) = stack().await;
    lists_simkl_ids(&a, &document);
    let simkl = by_simkl("movie", FILM);
    open(&a, &simkl).await;
    let entry = card_of(&listed_under_simkl_ids(&a, "movie").await, FILM);
    let child = create_kids(&a, json!({})).await;
    enter(&a, &child).await;
    *document.imdb.lock().unwrap() = Some(OTHER_IMDB);
    forget(&a, &entry).await;
    approve(&a, &child, &entry).await;
    let mut history = Vec::new();
    for blocked in [FILM_IMDB, OTHER_IMDB] {
        set_block(&a, &child, ("movie", blocked, true)).await;
        history.push((blocked, detail(&a, "movie", &entry).await.0, marked_blocked(&a, &child).await));
        set_block(&a, &child, ("movie", blocked, false)).await;
    }
    assert_eq!(
        history,
        [(FILM_IMDB, StatusCode::OK, vec![]), (OTHER_IMDB, StatusCode::FORBIDDEN, vec![FILM.to_owned()])],
        "Details of the add-on's entry and the titles marked in parent search"
    );
    task.abort();
}

#[tokio::test]
async fn a_title_under_a_simkl_id_cannot_be_approved_while_simkl_or_its_imdb_id_rates_it_for_adults() {
    let refusal = "Adult titles cannot be approved for kids profiles";
    for by_imdb in [false, true] {
        let (a, document, task) = stack().await;
        lists_simkl_ids(&a, &document);
        document.plain_ids_name_imdb.store(true, Ordering::SeqCst);
        let rated = if by_imdb { card_of(&catalog(&a, "movie").await, FILM_IMDB) } else { by_simkl("movie", FILM) };
        let entry = card_of(&listed_under_simkl_ids(&a, "movie").await, if by_imdb { PLAIN_FILM } else { FILM });
        let rate = async |certification| {
            *document.certification.lock().unwrap() = Some(certification);
            forget(&a, &rated).await;
            open(&a, &rated).await;
        };
        let child = create_kids(&a, json!({})).await;
        rate("R").await;
        enter(&a, &child).await;
        assert_eq!(decide(&a, &child, &entry, true).await, (StatusCode::OK, json!({"approved":true})), "{} rated R", id_of(&entry));
        assert_eq!(state(&a, &child, &entry).await, available(), "{} rated R", id_of(&entry));
        assert_eq!(leave(&a, None).await.0, StatusCode::OK);
        rate("NC-17").await;
        enter(&a, &child).await;
        assert_eq!(state(&a, &child, &entry).await, closed(), "{} rated for adults after its approval", id_of(&entry));
        assert_eq!(decide(&a, &child, &entry, false).await, (StatusCode::OK, json!({"approved":false})), "{}", id_of(&entry));
        assert_eq!(approvals(&a, &child).await, [], "{} removed", id_of(&entry));
        let revision = revision_of(&a, &child);
        let (status, answer) = decide(&a, &child, &entry, true).await;
        assert_eq!((status, answer["error"].as_str()), (StatusCode::BAD_REQUEST, Some(refusal)), "{} rated for adults", id_of(&entry));
        assert_eq!(approvals(&a, &child).await, [], "{} refused", id_of(&entry));
        assert_eq!(revision_of(&a, &child), revision, "{} refused", id_of(&entry));
        assert_eq!(state(&a, &child, &entry).await, closed(), "{} refused", id_of(&entry));
        task.abort();
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum RatedAs {
    ImdbTitle,
    AnotherAddonsTitle,
}

async fn rate_imdb_title(a: &App, document: &Document, kind: &str, rated_as: RatedAs, certification: &'static str) {
    *document.imdb_certification.lock().unwrap() = Some(certification);
    let mut rated = card_of(&catalog(a, kind).await, if kind == "movie" { FILM_IMDB } else { SHOW });
    if rated_as == RatedAs::AnotherAddonsTitle {
        rated = card_of(&listed_by(a, LISTS_BOTH, kind).await, FILM_IMDB);
        rated["identity"]["id"] = json!(FILM_ELSEWHERE);
        rated["identity"]["ids"] = json!([]);
    }
    forget(a, &rated).await;
    open(a, &rated).await;
}

async fn closes_with_its_imdb_title(title: &str, kind: &str, rated_as: RatedAs) -> Vec<(&'static str, bool)> {
    let refusal = "Adult titles cannot be approved for kids profiles";
    let (a, document, task) = stack().await;
    lists_simkl_ids(&a, &document);
    lists(&a, &document, LISTS_BOTH, &["tt", "film"]);
    document.plain_ids_name_imdb.store(true, Ordering::SeqCst);
    let entry = card_of(&listed_under_simkl_ids(&a, kind).await, title);
    let child = create_kids(&a, json!({})).await;
    rate_imdb_title(&a, &document, kind, rated_as, "R").await;
    enter(&a, &child).await;
    let approved = decide(&a, &child, &entry, true).await.0 == StatusCode::OK;
    let mut history = vec![("approved while rated R", approved), ("open while rated R", state(&a, &child, &entry).await == available())];
    let episode = detail(&a, kind, &entry).await.1["episodes"][0].clone();
    if kind == "series" {
        history.push(("episode plays while rated R", started(&a, &episode).await == StatusCode::ACCEPTED));
    }
    assert_eq!(leave(&a, None).await.0, StatusCode::OK);
    rate_imdb_title(&a, &document, kind, rated_as, "NC-17").await;
    enter(&a, &child).await;
    history.push(("closed once rated 18+", state(&a, &child, &entry).await == closed()));
    if kind == "series" {
        history.push(("episode closed once rated 18+", started(&a, &episode).await == StatusCode::FORBIDDEN));
    }
    let removed = decide(&a, &child, &entry, false).await.0 == StatusCode::OK;
    history.push(("removed", removed && approvals(&a, &child).await.is_empty()));
    let (status, answer) = decide(&a, &child, &entry, true).await;
    history.push(("refused", status == StatusCode::BAD_REQUEST && answer["error"] == refusal));
    history.push(("not stored", approvals(&a, &child).await.is_empty()));
    history.push(("still closed", state(&a, &child, &entry).await == closed()));
    assert_eq!(leave(&a, None).await.0, StatusCode::OK);
    history.push(("open without limits", state(&a, "1", &entry).await.0 == available().0));
    task.abort();
    history
}

#[tokio::test]
async fn an_addons_title_under_either_form_of_a_simkl_id_closes_when_the_imdb_title_it_names_is_rated_for_adults() {
    let mut failed = Vec::new();
    for (title, kind, rated_as) in [
        (FILM, "movie", RatedAs::ImdbTitle),
        (PLAIN_FILM, "movie", RatedAs::ImdbTitle),
        (FILM, "movie", RatedAs::AnotherAddonsTitle),
        (PLAIN_FILM, "movie", RatedAs::AnotherAddonsTitle),
        (SERIES, "series", RatedAs::ImdbTitle),
        (PLAIN_SERIES, "series", RatedAs::ImdbTitle),
    ] {
        let history = Box::pin(closes_with_its_imdb_title(title, kind, rated_as)).await;
        failed.extend(history.into_iter().filter(|(_, held)| !held).map(|(step, _)| (title, rated_as, step)));
    }
    assert_eq!(failed, [], "steps that didn't hold");
}

#[tokio::test]
async fn simkls_own_title_keeps_its_own_rating_when_its_imdb_title_is_rated_for_adults() {
    let (a, document, task) = stack().await;
    let own = [by_simkl("movie", FILM), by_simkl("series", SERIES)];
    let child = child_with_a_library(&a, &own).await;
    assert_eq!(leave(&a, None).await.0, StatusCode::OK);
    for kind in ["movie", "series"] {
        rate_imdb_title(&a, &document, kind, RatedAs::ImdbTitle, "NC-17").await;
    }
    enter(&a, &child).await;
    assert_eq!(served(&a, &child, &own).await, shown(&own, &[]), "within the limits");
    policy(&a, &child, json!({"enabled":true,"max_age":6})).await;
    unlock(&a).await;
    assert_eq!(served(&a, &child, &own).await, shown(&own, &[FILM, SERIES]), "above the limits");
    for card in &own {
        approve(&a, &child, card).await;
    }
    assert_eq!(served(&a, &child, &own).await, shown(&own, &[]), "approved");
    task.abort();
}

#[tokio::test]
async fn unblocking_an_approved_title_by_its_simkl_id_says_when_a_block_on_its_imdb_title_still_closes_it() {
    let (a, document, task) = stack().await;
    lists_simkl_ids(&a, &document);
    document.plain_ids_name_imdb.store(true, Ordering::SeqCst);
    let listed = cards_of(&a, LISTS_SIMKL_IDS).await;
    let child = create_kids(&a, json!({})).await;
    enter(&a, &child).await;
    let mut results = Vec::new();
    let mut expected = Vec::new();
    for (title, imdb) in [(FILM, FILM_IMDB), (PLAIN_FILM, FILM_IMDB), (SERIES, SHOW), (PLAIN_SERIES, SHOW)] {
        let entry = card_of(&listed, title);
        let kind = entry["identity"]["kind"].as_str().unwrap();
        approve(&a, &child, &entry).await;
        let mut history = Vec::new();
        for (id, blocked) in [(imdb, true), (title, true), (title, false), (imdb, false)] {
            let answered = set_block(&a, &child, (kind, id, blocked)).await;
            history.push((id, blocked, answered, detail(&a, kind, &entry).await.0));
        }
        results.push(history);
        expected.push(vec![
            (imdb, true, true, StatusCode::FORBIDDEN),
            (title, true, true, StatusCode::FORBIDDEN),
            (title, false, true, StatusCode::FORBIDDEN),
            (imdb, false, false, StatusCode::OK),
        ]);
        assert_eq!(decide(&a, &child, &entry, false).await.0, StatusCode::OK);
    }
    assert_eq!(results, expected, "the id, the request, `blocked` in the reply, Details");
    assert_eq!(blocks(&a, &child).await, [""; 0]);
    task.abort();
}
