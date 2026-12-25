use super::release_ratings::{approve, forget};
use super::*;
use std::sync::Mutex;

const CANON: &str = "tt1234567";
const OPAQUE: &str = "film:7";
const ADDON_CANON: i64 = 1;
const ADDON_OPAQUE: i64 = 2;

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
                _ => return Json(json!({})),
            };
            Json(json!({"meta":meta}))
        }
    });
    let metas = get(
        |AxumPath((addon, kind, _)): AxumPath<(String, String, String)>| async move {
            let metas = if addon == "1" {
                vec![json!({"id":CANON,"type":kind,"name":"Film"})]
            } else {
                vec![json!({"id":OPAQUE,"type":kind,"name":"Other film"})]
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
    for (id, key, prefix) in [(ADDON_CANON, "canon", "tt"), (ADDON_OPAQUE, "opaque", "film")] {
        let manifest = json!({"id":key,"name":key,"resources":["meta","catalog"],"types":["movie"],"idPrefixes":[prefix],"catalogs":[{"id":"films","type":"movie"}]});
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

async fn catalog_addon(a: &App, addon: i64) -> Vec<Value> {
    let (status, page) = request(
        a,
        "member-token-1",
        "GET",
        &format!("/api/discover?type=movie&addon_id={addon}"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    page["cards"].as_array().cloned().unwrap_or_default()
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

async fn read_opaque(a: &App, state: &State, imdb: Option<&'static str>) {
    state.lock().unwrap().imdb = imdb;
    let card = card_of(&catalog_addon(a, ADDON_OPAQUE).await, OPAQUE);
    forget(a, &card).await;
    let (status, body) = detail(a, "movie", &card).await;
    assert_eq!(status, StatusCode::OK, "the other add-on's title naming {imdb:?}: {body}");
}

struct Case {
    label: &'static str,
    canon_rating: &'static str,
    opaque_rating: &'static str,
    scoped_canon: bool,
    versions: &'static [Option<&'static str>],
    hidden: bool,
    canon_listed: bool,
}

#[tokio::test]
async fn the_stricter_of_the_imdb_rating_and_the_addons_rating_counts_whichever_version_is_current() {
    let cases = [
        Case { label: "another add-on rates the IMDb id higher", canon_rating: "PG", opaque_rating: "R", scoped_canon: true, versions: &[Some(CANON)], hidden: true, canon_listed: true },
        Case { label: "the sharing version read second", canon_rating: "PG", opaque_rating: "R", scoped_canon: true, versions: &[None, Some(CANON)], hidden: true, canon_listed: true },
        Case { label: "the unshared version read second", canon_rating: "PG", opaque_rating: "R", scoped_canon: true, versions: &[Some(CANON), None], hidden: true, canon_listed: true },
        Case { label: "the IMDb id is rated higher", canon_rating: "R", opaque_rating: "PG", scoped_canon: false, versions: &[Some(CANON)], hidden: true, canon_listed: false },
        Case { label: "both ratings are within the limit", canon_rating: "PG", opaque_rating: "PG", scoped_canon: true, versions: &[Some(CANON)], hidden: false, canon_listed: true },
    ];
    let mut results = Vec::new();
    let mut expected = Vec::new();
    for case in cases {
        let state = choices(None, case.canon_rating, case.opaque_rating);
        let (a, task) = stack(state.clone()).await;
        let parent = catalog_addon(&a, ADDON_OPAQUE).await;
        assert_eq!(parent.iter().filter(|card| id_of(card) == OPAQUE).count(), 1, "a profile without limits lists the title");
        if case.scoped_canon {
            read_canon_scoped(&a).await;
        } else {
            read_canon_legacy(&a).await;
        }
        for imdb in case.versions {
            read_opaque(&a, &state, *imdb).await;
        }
        let card = card_of(&catalog_addon(&a, ADDON_OPAQUE).await, OPAQUE);
        let child = create_kids(&a, json!({"max_age":12})).await;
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
