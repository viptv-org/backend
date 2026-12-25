use super::blocked_versions::{enter, set_block};
use super::release_ratings::approve;
use super::*;
use crate::test_support::{app_with_vault, vault};
use axum::{
    body::{to_bytes, Body},
    extract::Query,
    http::{header, Request},
};
use std::{collections::HashMap, net::SocketAddr, path::Path};
use tower::ServiceExt;

const LISTED_BY_ADDON: &str = "tt0000100";
const LISTED_BY_SIMKL: &str = "tt0000200";
const LISTED_BY_GENRE: &str = "tt0000300";
const SUITABLE: &str = "tt0000101";
const ADULT: &str = "tt0000102";
const ELSEWHERE: &str = "tt0000151";

struct Sources {
    address: SocketAddr,
    simkl_reads: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

fn title(id: &str) -> Value {
    json!({"id":id,"type":"movie","name":format!("Title {id}"),"certification":if id == ADULT { "R" } else { "PG" }})
}

fn listed(addon: &str) -> Vec<Value> {
    let ids = if addon == "4" { vec![SUITABLE, ADULT] } else { vec![ELSEWHERE] };
    ids.into_iter().map(title).collect()
}

async fn sources() -> Sources {
    let simkl_reads = Arc::new(AtomicUsize::new(0));
    let reads = simkl_reads.clone();
    let routes = Router::new()
        .route(
            "/a/:addon/meta/:kind/:id",
            get(|AxumPath((addon, _, id)): AxumPath<(String, String, String)>| async move {
                let id = id.trim_end_matches(".json");
                let mut meta = title(id);
                match id {
                    LISTED_BY_ADDON => meta["recommendations"] = json!(listed(&addon)),
                    LISTED_BY_GENRE => meta["genres"] = json!(["Action"]),
                    _ => {}
                }
                Json(json!({"meta":meta}))
            }),
        )
        .route(
            "/a/:addon/catalog/:kind/:catalog",
            get(|| async {
                let all = [LISTED_BY_ADDON, LISTED_BY_SIMKL, LISTED_BY_GENRE, SUITABLE, ADULT];
                Json(json!({"metas":all.map(title)}))
            }),
        )
        .route(
            "/a/:addon/catalog/:kind/:catalog/:extra",
            get(|AxumPath(path): AxumPath<Vec<(String, String)>>| async move { Json(json!({"metas":listed(&path[0].1)})) }),
        )
        .route(
            "/redirect",
            get(|Query(query): Query<HashMap<String, String>>| async move {
                let known = query.get("imdb").is_some_and(|imdb| imdb == LISTED_BY_SIMKL);
                crate::simkl::redirect::fixture::answer(if known { "movies/42/title" } else { "" })
            }),
        )
        .route(
            "/movies/42",
            get(move || {
                reads.fetch_add(1, Ordering::SeqCst);
                async {
                    Json(json!({"title":"Title","ids":{"simkl":42,"imdb":LISTED_BY_SIMKL},"users_recommendations":[
                        {"title":"Suitable","type":"movie","ids":{"simkl":7,"imdb":SUITABLE}},
                        {"title":"Adult","type":"movie","ids":{"simkl":8,"imdb":ADULT}}
                    ]}))
                }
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
    Sources { address, simkl_reads, task }
}

fn connect(mut a: App, sources: &Sources) -> App {
    a.addons.allow_test_loopback = true;
    a.simkl = Arc::new(crate::simkl::Service::fixture_public(&format!("http://{}", sources.address)));
    a
}

fn server(sources: &Sources, dir: Option<&Path>) -> App {
    let db = match dir {
        Some(dir) => Connection::open(dir.join("viptv.sqlite")),
        None => Connection::open_in_memory(),
    };
    let a = crate::auth_integration_tests::seeded(app_with_vault(db.unwrap(), Some(vault())));
    assert_eq!(a.read_pool.is_pooled(), dir.is_some());
    for (id, account) in [(4i64, 1i64), (5, 2)] {
        let manifest = json!({"id":format!("films-{id}"),"name":"Films","resources":["meta","catalog"],"types":["movie"],"idPrefixes":["tt"],
            "catalogs":[{"id":"top","type":"movie","extra":[{"name":"genre","options":["Action"]}]}]});
        a.db.lock()
            .unwrap()
            .execute(
                "INSERT INTO addons(id,name,manifest_url,manifest,account_id)VALUES(?1,'Films',?2,?3,?4)",
                params![id, format!("http://{}/a/{id}/manifest.json", sources.address), manifest.to_string(), account],
            )
            .unwrap();
    }
    crate::test_support::encrypt_fixture_sources(&a);
    connect(a, sources)
}

fn restarted(sources: &Sources, dir: &Path) -> App {
    let db = Connection::open(dir.join("viptv.sqlite")).unwrap();
    connect(app_with_vault(db, Some(vault())), sources)
}

#[derive(Default)]
struct Answer {
    status: u16,
    body: Value,
    etag: Option<String>,
}

impl Answer {
    fn ids(&self) -> Vec<String> {
        let cards = self.body["cards"].as_array().into_iter().flatten();
        cards.map(|card| card["identity"]["id"].as_str().unwrap().to_owned()).collect()
    }
    fn addons(&self) -> Vec<&str> {
        self.body["origins"].as_array().into_iter().flatten().filter_map(|origin| origin["connection_id"].as_str()).collect()
    }
}

struct Reader<'a> {
    token: &'a str,
    profile: &'a str,
}

impl Reader<'_> {
    async fn card(&self, a: &App, id: &str) -> Value {
        let (status, page) = request(a, self.token, "GET", "/api/discover?type=movie", Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        card_of(page["cards"].as_array().unwrap(), id)
    }
    async fn recommendations(&self, a: &App, card: &Value, known: &Answer) -> Answer {
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        query.append_pair("metadata_origin", &card["metadata_origin"].to_string());
        query.append_pair("card", &card.to_string());
        let id = card["identity"]["id"].as_str().unwrap();
        let mut asked = Request::builder()
            .uri(format!("/api/v4/profiles/{}/detail/movie/{id}/recommendations?{}", self.profile, query.finish()))
            .header("authorization", format!("Bearer {}", self.token));
        if let Some(etag) = &known.etag {
            asked = asked.header(header::IF_NONE_MATCH, etag);
        }
        let response = router(a.clone()).oneshot(asked.body(Body::empty()).unwrap()).await.unwrap();
        let status = response.status().as_u16();
        let etag = response.headers().get(header::ETAG).map(|etag| etag.to_str().unwrap().to_owned());
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        Answer { status, body: serde_json::from_slice(&bytes).unwrap_or_default(), etag }
    }
}

const FIRST: Reader = Reader { token: "member-token-1", profile: "1" };

async fn second_profile(a: &App) -> String {
    let token = "member-token-2";
    let (status, profile) = request(a, token, "POST", "/api/profiles", json!({"name":"Second"})).await;
    assert_eq!(status, StatusCode::OK, "{profile}");
    let id = profile["id"].as_str().unwrap().to_owned();
    let (status, body) = request(a, token, "POST", "/api/auth/profile", json!({"profile_id":id})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    id
}

#[tokio::test]
async fn recommendations_follow_the_limits_of_the_profile_that_reads_them() {
    let mut results = Vec::new();
    let mut expected = Vec::new();
    for pooled in [false, true] {
        for opened in [LISTED_BY_ADDON, LISTED_BY_SIMKL, LISTED_BY_GENRE] {
            let dir = tempfile::tempdir().unwrap();
            let sources = sources().await;
            let a = server(&sources, pooled.then(|| dir.path()));
            let movies = catalog(&a, "movie").await;
            for id in [opened, SUITABLE, ADULT] {
                observe(&a, "movie", &movies, id).await;
            }
            let card = card_of(&movies, opened);
            let adult = card_of(&movies, ADULT);
            let child = create_kids(&a, json!({"allow_unrated":true})).await;
            let kids = Reader { token: "member-token-1", profile: &child };
            let unknown = Answer::default();
            let before = FIRST.recommendations(&a, &card, &unknown).await;
            enter(&a, &child).await;
            let first = kids.recommendations(&a, &card, &unknown).await;
            let again = kids.recommendations(&a, &card, &first).await;
            approve(&a, &child, &adult).await;
            let approved = kids.recommendations(&a, &card, &first).await;
            set_block(&a, &child, ("movie", SUITABLE, true)).await;
            let blocked = kids.recommendations(&a, &card, &approved).await;
            set_block(&a, &child, ("movie", opened, true)).await;
            let refused = kids.recommendations(&a, &card, &blocked).await;
            assert_eq!(leave(&a, None).await.0, StatusCode::OK);
            let after = FIRST.recommendations(&a, &card, &unknown).await;
            for (what, answer, status, ids) in [
                ("before", before, 200, vec![SUITABLE, ADULT]),
                ("kids", first, 200, vec![SUITABLE]),
                ("kids again", again, 304, vec![]),
                ("one approved", approved, 200, vec![SUITABLE, ADULT]),
                ("the other blocked", blocked, 200, vec![ADULT]),
                ("the title blocked", refused, 403, vec![]),
                ("after", after, 200, vec![SUITABLE, ADULT]),
            ] {
                results.push((pooled, opened, what, answer.status, answer.ids()));
                expected.push((pooled, opened, what, status, ids.into_iter().map(str::to_owned).collect()));
            }
            sources.task.abort();
        }
    }
    let wrong: Vec<_> = results.iter().zip(&expected).filter(|(result, expected)| result != expected).collect();
    assert!(wrong.is_empty(), "result and expectation: {wrong:#?}");
}

#[tokio::test]
async fn each_profile_gets_recommendations_from_its_own_addons() {
    let mut results = Vec::new();
    let mut expected = Vec::new();
    for opened in [LISTED_BY_ADDON, LISTED_BY_GENRE] {
        for restart in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let sources = sources().await;
            let mut a = server(&sources, Some(dir.path()));
            let id = second_profile(&a).await;
            let second = Reader { token: "member-token-2", profile: &id };
            let first = FIRST.recommendations(&a, &FIRST.card(&a, opened).await, &Answer::default()).await;
            assert_eq!(first.ids(), [SUITABLE, ADULT], "{opened}");
            if restart {
                let stored = params![format!("v4_recs:movie:{opened}"), first.body.to_string(), util::now() + 3600];
                a.db.lock().unwrap().execute("INSERT INTO api_swr_cache_v1 VALUES(?1,?2,?3,?3,0)", stored).unwrap();
                a = restarted(&sources, dir.path());
            }
            let left: i64 = a
                .db
                .lock()
                .unwrap()
                .query_row("SELECT COUNT(*) FROM api_swr_cache_v1 WHERE cache_key LIKE 'v4%'", [], |r| r.get(0))
                .unwrap();
            assert_eq!(left, 0, "stored answers of an earlier version");
            let card = second.card(&a, opened).await;
            let own = second.recommendations(&a, &card, &Answer::default()).await;
            let shared: Vec<_> = own.addons().into_iter().filter(|addon| first.addons().contains(addon)).collect();
            results.push((opened, restart, own.status, own.ids(), shared.len()));
            expected.push((opened, restart, 200, vec![ELSEWHERE.to_owned()], 0));
            sources.task.abort();
        }
    }
    assert_eq!(results, expected, "title, after a restart, status, listed, add-ons of the other profile");
}

#[tokio::test]
async fn a_list_from_simkl_is_kept_over_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let sources = sources().await;
    let a = server(&sources, Some(dir.path()));
    let id = second_profile(&a).await;
    let second = Reader { token: "member-token-2", profile: &id };
    let card = FIRST.card(&a, LISTED_BY_SIMKL).await;
    let first = FIRST.recommendations(&a, &card, &Answer::default()).await;
    assert_eq!(first.ids(), [SUITABLE, ADULT]);
    let reads = sources.simkl_reads.load(Ordering::SeqCst);
    let stored = || {
        let key = format!("simkl_recs:Movie:{LISTED_BY_SIMKL}");
        crate::db_pool::swr_read(&a.db.lock().unwrap(), &a.addons.stored_keys.of(&key)).is_some()
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !stored() {
        assert!(std::time::Instant::now() < deadline, "the list is stored");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let a = restarted(&sources, dir.path());
    let card = second.card(&a, LISTED_BY_SIMKL).await;
    let own = second.recommendations(&a, &card, &Answer::default()).await;
    assert_eq!((own.status, own.ids()), (200, first.ids()));
    assert_eq!(sources.simkl_reads.load(Ordering::SeqCst), reads, "Simkl isn't asked again");
    sources.task.abort();
}
