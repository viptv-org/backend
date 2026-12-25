use super::blocked_versions::find_source;
use super::release_ratings::{approve, forget};
use super::simkl_ids::{approvals, decide};
use super::*;
use rusqlite::OptionalExtension;
use std::sync::Mutex;

const CANON: &str = "tt1234567";
const OPAQUE: &str = "film:7";
const SERIES: &str = "tt7654321";
const EPISODE: &str = "tt7654321:1:2";
const ADDON_CANON: i64 = 1;
const ADDON_OPAQUE: i64 = 2;
const ADDON_SERIES: i64 = 3;

#[derive(Clone, Copy)]
struct Choices {
    imdb: Option<&'static str>,
    canon_rating: &'static str,
    opaque_rating: &'static str,
}

type State = Arc<Mutex<Choices>>;

fn choices(imdb: Option<&'static str>, canon_rating: &'static str, opaque_rating: &'static str) -> State {
    Arc::new(Mutex::new(Choices { imdb, canon_rating, opaque_rating }))
}

async fn stack(state: State) -> (App, tokio::task::JoinHandle<()>) {
    let mut a = crate::auth_integration_tests::fixture();
    a.addons.allow_test_loopback = true;
    let meta = get(move |AxumPath((addon, kind, id)): AxumPath<(String, String, String)>| {
        let state = state.clone();
        async move {
            let choices = *state.lock().unwrap();
            let id = id.trim_end_matches(".json").to_owned();
            let meta = match (addon.as_str(), id.as_str()) {
                ("1", CANON) => json!({"id":CANON,"type":kind,"name":"Film","certification":choices.canon_rating}),
                ("2", OPAQUE) => json!({"id":OPAQUE,"type":kind,"name":"Other film","imdb_id":choices.imdb,"certification":choices.opaque_rating}),
                ("3", SERIES) => json!({"id":SERIES,"type":kind,"name":"Show","certification":"PG",
                    "videos":[{"id":EPISODE,"season":1,"episode":2,"title":"Two"}]}),
                _ => return Json(json!({})),
            };
            Json(json!({"meta":meta}))
        }
    });
    let metas = get(
        |AxumPath((addon, kind, _)): AxumPath<(String, String, String)>| async move {
            let metas = match addon.as_str() {
                "1" => vec![json!({"id":CANON,"type":kind,"name":"Film"})],
                "2" => vec![json!({"id":OPAQUE,"type":kind,"name":"Other film"})],
                _ => vec![json!({"id":SERIES,"type":kind,"name":"Show"})],
            };
            Json(json!({"metas":metas}))
        },
    );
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
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = crate::test_support::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    for (id, key, kind, prefix, catalog) in [
        (ADDON_CANON, "canon", "movie", "tt", "films"),
        (ADDON_OPAQUE, "opaque", "movie", "film", "films"),
        (ADDON_SERIES, "series", "series", "tt", "shows"),
    ] {
        let manifest = json!({"id":key,"name":key,"resources":["meta","catalog","stream"],"types":[kind],"idPrefixes":[prefix],"catalogs":[{"id":catalog,"type":kind}]});
        a.db
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO addons(id,name,manifest_url,manifest,account_id)VALUES(?1,?2,?3,?4,1)",
                params![id, key, format!("http://{address}/a/{id}/manifest.json"), manifest.to_string()],
            )
            .unwrap();
    }
    crate::test_support::encrypt_fixture_sources(&a);
    (a, task)
}

async fn catalog_kind_addon(a: &App, kind: &str, addon: i64) -> Vec<Value> {
    let (status, page) = request(
        a,
        "member-token-1",
        "GET",
        &format!("/api/discover?type={kind}&addon_id={addon}"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    page["cards"].as_array().cloned().unwrap_or_default()
}

async fn catalog_addon(a: &App, addon: i64) -> Vec<Value> {
    catalog_kind_addon(a, "movie", addon).await
}

fn id_of(card: &Value) -> &str {
    card["identity"]["id"].as_str().unwrap()
}

async fn read_canon_scoped(a: &App) {
    let card = card_of(&catalog_addon(a, ADDON_CANON).await, CANON);
    let (status, body) = detail(a, "movie", &card).await;
    assert_eq!(status, StatusCode::OK, "the canonical title: {body}");
}

async fn read_canon_legacy(a: &App) {
    let path = format!("/api/meta/movie/{CANON}?provider_id=stremio&addon_id={ADDON_CANON}");
    let (status, body) = request(a, "member-token-1", "GET", &path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "the canonical title without an origin: {body}");
}

fn seed_unrated_legacy(a: &App) {
    let db = a.db.lock().unwrap();
    crate::kids::observe(&db, 1, "movie", &json!({"id":CANON,"type":"movie","name":"Film"}), true).unwrap();
}

fn legacy_age(a: &App, id: &str) -> Option<Option<i64>> {
    a.db.lock()
        .unwrap()
        .query_row("SELECT age FROM kids_media WHERE account_id=1 AND kind='movie' AND id=?1", [id], |r| r.get(0))
        .optional()
        .unwrap()
}

async fn read_opaque(a: &App, state: &State, imdb: Option<&'static str>) {
    state.lock().unwrap().imdb = imdb;
    let card = card_of(&catalog_addon(a, ADDON_OPAQUE).await, OPAQUE);
    forget(a, &card).await;
    let (status, body) = detail(a, "movie", &card).await;
    assert_eq!(status, StatusCode::OK, "the other add-on's title naming {imdb:?}: {body}");
}

#[derive(Clone, Copy, PartialEq)]
enum Setup {
    Scoped,
    Legacy,
    Unrated,
}

struct Case {
    label: &'static str,
    canon_rating: &'static str,
    opaque_rating: &'static str,
    setup: Setup,
    versions: &'static [Option<&'static str>],
    allow_unrated: bool,
    hidden: bool,
    canon_listed: bool,
}

#[tokio::test]
async fn the_stricter_of_the_imdb_rating_and_the_addons_rating_counts_whichever_version_is_current() {
    let cases = [
        Case { label: "another add-on rates the IMDb id higher", canon_rating: "PG", opaque_rating: "R", setup: Setup::Scoped, versions: &[Some(CANON)], allow_unrated: false, hidden: true, canon_listed: true },
        Case { label: "the sharing version read second", canon_rating: "PG", opaque_rating: "R", setup: Setup::Scoped, versions: &[None, Some(CANON)], allow_unrated: false, hidden: true, canon_listed: true },
        Case { label: "the unshared version read second", canon_rating: "PG", opaque_rating: "R", setup: Setup::Scoped, versions: &[Some(CANON), None], allow_unrated: false, hidden: true, canon_listed: true },
        Case { label: "the IMDb id is rated higher", canon_rating: "R", opaque_rating: "PG", setup: Setup::Legacy, versions: &[Some(CANON)], allow_unrated: false, hidden: true, canon_listed: false },
        Case { label: "both ratings are within the limit", canon_rating: "PG", opaque_rating: "PG", setup: Setup::Scoped, versions: &[Some(CANON)], allow_unrated: false, hidden: false, canon_listed: true },
        Case { label: "the IMDb row is unrated and the add-on rates PG", canon_rating: "", opaque_rating: "PG", setup: Setup::Unrated, versions: &[Some(CANON)], allow_unrated: false, hidden: false, canon_listed: false },
        Case { label: "the IMDb row is unrated and the add-on rates R", canon_rating: "", opaque_rating: "R", setup: Setup::Unrated, versions: &[Some(CANON)], allow_unrated: false, hidden: true, canon_listed: false },
        Case { label: "both are unrated and the profile hides unrated", canon_rating: "", opaque_rating: "", setup: Setup::Unrated, versions: &[Some(CANON)], allow_unrated: false, hidden: true, canon_listed: false },
        Case { label: "both are unrated and the profile allows unrated", canon_rating: "", opaque_rating: "", setup: Setup::Unrated, versions: &[Some(CANON)], allow_unrated: true, hidden: false, canon_listed: true },
    ];
    let mut results = Vec::new();
    let mut expected = Vec::new();
    for case in cases {
        let state = choices(None, case.canon_rating, case.opaque_rating);
        let (a, task) = stack(state.clone()).await;
        let parent = catalog_addon(&a, ADDON_OPAQUE).await;
        assert_eq!(parent.iter().filter(|card| id_of(card) == OPAQUE).count(), 1, "a profile without limits lists the title");
        match case.setup {
            Setup::Scoped => read_canon_scoped(&a).await,
            Setup::Legacy => {
                read_canon_legacy(&a).await;
                assert_eq!(legacy_age(&a, CANON), Some(Some(if case.canon_rating == "R" { 17 } else { 10 })));
            }
            Setup::Unrated => {
                seed_unrated_legacy(&a);
                assert_eq!(legacy_age(&a, CANON), Some(None));
            }
        }
        for imdb in case.versions {
            read_opaque(&a, &state, *imdb).await;
        }
        let card = card_of(&catalog_addon(&a, ADDON_OPAQUE).await, OPAQUE);
        let child = create_kids(&a, json!({"max_age":12,"allow_unrated":case.allow_unrated})).await;
        switch(&a, &child).await;
        let shown = (
            detail(&a, "movie", &card).await.0.as_u16(),
            catalog_addon(&a, ADDON_OPAQUE).await.iter().any(|card| id_of(card) == OPAQUE),
            catalog_addon(&a, ADDON_CANON).await.iter().any(|card| id_of(card) == CANON),
        );
        unlock(&a).await;
        assert_eq!(leave(&a, None).await.0, StatusCode::OK);
        approve(&a, &child, &card).await;
        switch(&a, &child).await;
        let approved = (
            detail(&a, "movie", &card).await.0.as_u16(),
            catalog_addon(&a, ADDON_OPAQUE).await.iter().any(|card| id_of(card) == OPAQUE),
            catalog_addon(&a, ADDON_CANON).await.iter().any(|card| id_of(card) == CANON),
        );
        results.push((case.label, shown, approved));
        expected.push((
            case.label,
            if case.hidden { (403, false, case.canon_listed) } else { (200, true, case.canon_listed) },
            (200, true, case.canon_listed),
        ));
        task.abort();
    }
    assert_eq!(results, expected, "opened, listed in the other add-on, listed in the canonical add-on; before and after a parent's approval");
}

#[tokio::test]
async fn a_stored_version_counts_when_the_shown_card_has_no_row_of_its_own() {
    let mut results = Vec::new();
    let mut expected = Vec::new();
    for (opaque_rating, allowed) in [("R", false), ("PG", true)] {
        let state = choices(None, "PG", opaque_rating);
        let (a, task) = stack(state.clone()).await;
        read_canon_legacy(&a).await;
        read_opaque(&a, &state, None).await;
        let mut shown = card_of(&catalog_addon(&a, ADDON_OPAQUE).await, OPAQUE);
        shown["identity"]["ids"] = json!([{"namespace":"imdb","value":CANON}]);
        let card: viptv_engine::presentation::Card = serde_json::from_value(shown).unwrap();
        let child = create_kids(&a, json!({"max_age":12})).await;
        let principal = auth::Principal::Account {
            account_id: 1,
            role: "owner".into(),
            profile_id: Some(child.parse().unwrap()),
            session_id: None,
        };
        let db = a.db.lock().unwrap();
        let verdict = crate::kids::scoped::require_card(&db, &principal, true, &card).is_ok();
        results.push((opaque_rating, verdict));
        expected.push((opaque_rating, allowed));
        drop(db);
        task.abort();
    }
    assert_eq!(results, expected, "allowed, whichever stored version rates the title");
}

#[tokio::test]
async fn an_episode_the_legacy_root_does_not_list_follows_the_addons_rating() {
    let state = choices(None, "PG", "PG");
    let (a, task) = stack(state).await;
    let series = card_of(&catalog_kind_addon(&a, "series", ADDON_SERIES).await, SERIES);
    {
        let db = a.db.lock().unwrap();
        crate::kids::observe(&db, 1, "series", &json!({"id":SERIES,"type":"series","name":"Show","certification":"PG"}), true).unwrap();
        db.execute(
            "INSERT INTO kids_media(account_id,kind,id,parent_id,metadata,age,conflict,updated_at)VALUES(1,'series',?1,?2,'{}',10,0,?3) ON CONFLICT(account_id,kind,id)DO UPDATE SET parent_id=?2,age=10",
            params![EPISODE, SERIES, util::now()],
        )
        .unwrap();
    }
    let opened = detail(&a, "series", &series).await;
    assert_eq!(opened.0, StatusCode::OK, "the series: {}", opened.1);
    let child = create_kids(&a, json!({"max_age":12})).await;
    switch(&a, &child).await;
    let (status, page) = detail(&a, "series", &series).await;
    assert_eq!(status, StatusCode::OK, "details: {page}");
    let listed = page["episodes"].as_array().unwrap().iter().any(|episode| episode["identity"]["id"] == EPISODE);
    assert!(listed, "the episode stays listed: {page}");
    task.abort();
}

#[tokio::test]
async fn an_addon_title_whose_id_is_the_imdb_id_is_refused_when_its_own_rating_is_higher() {
    let state = choices(None, "PG", "PG");
    let (a, task) = stack(state.clone()).await;
    let card = card_of(&catalog_addon(&a, ADDON_CANON).await, CANON);
    read_canon_legacy(&a).await;
    assert_eq!(legacy_age(&a, CANON), Some(Some(10)), "the IMDb row is stored as PG");
    state.lock().unwrap().canon_rating = "R";
    forget(&a, &card).await;
    let child = create_kids(&a, json!({"max_age":12})).await;
    switch(&a, &child).await;
    let opened = detail(&a, "movie", &card).await;
    assert_eq!(opened.0, StatusCode::FORBIDDEN, "details: {}", opened.1);
    let source = find_source(
        &a,
        json!({"type":"movie","id":CANON,"metadata_origin":card["metadata_origin"],"card":card,"only_addons":true}),
    )
    .await;
    assert_eq!(source.err(), Some(StatusCode::FORBIDDEN), "starting playback");
    task.abort();
}


#[tokio::test]
async fn an_episode_of_an_approved_series_is_allowed_when_its_own_row_is_missing() {
    let mut results = Vec::new();
    let mut expected = Vec::new();
    for (rating, approved, allowed) in [("R", true, true), ("NC-17", true, false), ("R", false, false)] {
        let state = choices(None, "PG", "PG");
        let (a, task) = stack(state).await;
        let series = card_of(&catalog_kind_addon(&a, "series", ADDON_SERIES).await, SERIES);
        let episode: viptv_engine::presentation::Card = serde_json::from_value(json!({
            "identity":{"id":EPISODE,"kind":"series","ids":[],
                "episode":{"order":"aired","season":1,"episode":2},"edition":null},
            "metadata_origin":series["metadata_origin"],
            "provider_id":"stremio",
            "title":"Two",
            "badges":[]
        }))
        .unwrap();
        let child = create_kids(&a, json!({"max_age":12})).await;
        let profile: i64 = child.parse().unwrap();
        {
            let db = a.db.lock().unwrap();
            crate::kids::observe(
                &db,
                1,
                "series",
                &json!({"id":SERIES,"type":"series","name":"Show","certification":rating,
                    "videos":[{"id":EPISODE,"season":1,"episode":2,"title":"Two"}]}),
                true,
            )
            .unwrap();
            if approved {
                db.execute(
                    "INSERT INTO kids_approvals(profile_id,kind,id)VALUES(?1,'series',?2)",
                    params![profile, SERIES],
                )
                .unwrap();
            }
            let principal = auth::Principal::Account {
                account_id: 1,
                role: "owner".into(),
                profile_id: Some(profile),
                session_id: None,
            };
            let verdict = crate::kids::scoped::require_card(&db, &principal, true, &episode).is_ok();
            assert_eq!(verdict, allowed, "rating {rating}, approved {approved}");
            results.push((rating, approved, verdict));
        }
        expected.push((rating, approved, allowed));
        task.abort();
    }
    assert_eq!(results, expected, "an approval of the series covers its episode below 18");
}

#[tokio::test]
async fn a_title_rated_for_adults_by_its_imdb_id_in_another_source_cannot_be_approved() {
    let refusal = Some("Adult titles cannot be approved for kids profiles".to_owned());
    let mut results = Vec::new();
    let mut expected = Vec::new();
    for (approved, canon_rating, opaque_rating, refused) in [
        (OPAQUE, "NC-17", "PG", true),
        (OPAQUE, "R", "PG", false),
        (CANON, "PG", "NC-17", true),
        (CANON, "PG", "R", false),
    ] {
        let case = format!("{approved}: rated {canon_rating} by its IMDb id and {opaque_rating} by the other add-on");
        let state = choices(Some(CANON), canon_rating, opaque_rating);
        let (a, task) = stack(state.clone()).await;
        let card = if approved == OPAQUE {
            read_canon_legacy(&a).await;
            card_of(&catalog_addon(&a, ADDON_OPAQUE).await, OPAQUE)
        } else {
            read_opaque(&a, &state, Some(CANON)).await;
            card_of(&catalog_addon(&a, ADDON_CANON).await, CANON)
        };
        let child = create_kids(&a, json!({"max_age":6})).await;
        let (status, answer) = decide(&a, &child, &card, true).await;
        let stored = approvals(&a, &child).await.len();
        switch(&a, &child).await;
        let opened = detail(&a, "movie", &card).await.0;
        unlock(&a).await;
        let removed = decide(&a, &child, &card, false).await.0;
        let left = approvals(&a, &child).await.len();
        results.push((case.clone(), status, answer["error"].as_str().map(str::to_owned), stored, opened, removed, left));
        expected.push(if refused {
            (case, StatusCode::BAD_REQUEST, refusal.clone(), 0, StatusCode::FORBIDDEN, StatusCode::OK, 0)
        } else {
            (case, StatusCode::OK, None, 1, StatusCode::OK, StatusCode::OK, 0)
        });
        task.abort();
    }
    assert_eq!(results, expected, "the answer to approving, approvals stored, Details, the answer to removing, approvals left");
}

#[tokio::test]
async fn a_blocked_title_can_still_be_approved() {
    let (a, task) = stack(choices(Some(CANON), "PG", "R")).await;
    let card = card_of(&catalog_addon(&a, ADDON_OPAQUE).await, OPAQUE);
    let child = create_kids(&a, json!({"max_age":6})).await;
    assert!(super::blocked_versions::set_block(&a, &child, ("movie", OPAQUE, true)).await);
    let answer = decide(&a, &child, &card, true).await;
    assert_eq!(answer, (StatusCode::OK, json!({"approved":true})));
    let mut opened = Vec::new();
    for blocked in [true, false] {
        super::blocked_versions::set_block(&a, &child, ("movie", OPAQUE, blocked)).await;
        switch(&a, &child).await;
        opened.push(detail(&a, "movie", &card).await.0);
        unlock(&a).await;
        assert_eq!(leave(&a, None).await.0, StatusCode::OK);
    }
    assert_eq!(opened, [StatusCode::FORBIDDEN, StatusCode::OK], "blocked, then unblocked");
    task.abort();
}
