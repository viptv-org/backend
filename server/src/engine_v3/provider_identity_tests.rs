use crate::*;
use crate::{auth_integration_tests::fixture, test_support::request};
use axum::routing::get;
use std::sync::Mutex;

type Asked = Arc<Mutex<Vec<i64>>>;

fn naruto() -> Value {
    json!({"meta":{"id":"mal:20","type":"series","name":"Naruto","imdb_id":"tt0409591","_tmdbId":"46260","_tvdbId":"78857","_malId":"20","_kitsuId":"11","_anilistId":"20","_anidbId":"2392",
        "videos":[{"id":"kitsu:11:1","season":1,"episode":1,"title":"Enter: Naruto Uzumaki!","released":"2002-10-03T00:00:00Z"},
                  {"id":"kitsu:11:2","season":1,"episode":2,"title":"My Name is Konohamaru!","released":"2002-10-10T00:00:00Z"}]}})
}

async fn stack() -> (App, tokio::task::JoinHandle<()>, Asked) {
    let asked: Asked = Default::default();
    let routes = Router::new().route(
        "/a/:addon/meta/:kind/:id",
        get({
            let asked = asked.clone();
            move |Path((addon, _, id)): Path<(i64, String, String)>| {
                let asked = asked.clone();
                async move {
                    asked.lock().unwrap().push(addon);
                    let id = id.trim_end_matches(".json");
                    axum::Json(match (addon, id) {
                        (15, "mal:20") => naruto(),
                        (15, "mal:21") => json!({"meta":{"id":"kitsu:11","type":"series","name":"Naruto","_malId":"21",
                            "videos":[{"id":"kitsu:11:1","season":1,"episode":1,"title":"Enter: Naruto Uzumaki!"}]}}),
                        (15, "mal:22") => json!({"meta":{"id":"mal:99","type":"series","name":"Another title","_malId":"99","videos":[]}}),
                        (15, _) => json!({}),
                        (4, _) => json!({"meta":{"id":id,"type":"series","name":"Cinemeta title","videos":[]}}),
                        _ => json!({}),
                    })
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = crate::test_support::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let mut app = fixture();
    app.addons.allow_test_loopback = true;
    for (id, name, manifest) in [
        (
            4i64,
            "Cinemeta",
            json!({"id":"cinemeta","name":"Cinemeta","resources":["meta"],"types":["movie","series"]}),
        ),
        (
            15i64,
            "AIO Metadata",
            json!({"id":"aio","name":"AIO Metadata","resources":["meta"],"types":["movie","series"],"idPrefixes":["tt"]}),
        ),
    ] {
        app.db.lock().unwrap().execute("INSERT INTO addons(id,name,manifest_url,manifest,account_id)VALUES(?1,?2,?3,?4,1)",params![id,name,format!("http://{address}/a/{id}/manifest.json"),manifest.to_string()]).unwrap();
    }
    crate::test_support::encrypt_fixture_sources(&app);
    (app, task, asked)
}

fn served(asked: &Asked) -> Vec<i64> {
    asked.lock().unwrap().clone()
}

#[tokio::test]
async fn an_aiometadata_title_with_kitsu_episodes_and_underscore_cross_ids_is_the_same_title() {
    let (app, task, asked) = stack().await;
    let (status, value) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/meta/series/mal:20?metadata_provider_id=stremio&metadata_addon_id=15",
        Value::Null,
    )
    .await;
    task.abort();
    assert_eq!(status, StatusCode::OK, "{value}");
    let mut asked = served(&asked);
    assert_eq!(asked.first(), Some(&15), "{asked:?}");
    asked.remove(0);
    asked.sort();
    assert_eq!(asked, vec![4, 15], "the show layout is looked up among the metadata add-ons");
    let item = &value["item"];
    assert_eq!(item["identity"]["id"], "mal:20");
    assert_eq!(item["metadata_origin"]["connection_id"], "addon:15");
    let ids = item["identity"]["ids"].as_array().unwrap();
    for (namespace, id) in [
        ("imdb", "tt0409591"),
        ("tmdb", "46260"),
        ("tvdb", "78857"),
        ("mal", "20"),
        ("kitsu", "11"),
        ("anilist", "20"),
        ("anidb", "2392"),
    ] {
        assert!(
            ids.iter()
                .any(|value| value["namespace"] == namespace && value["value"] == id),
            "{namespace}:{id} missing from {ids:?}"
        );
    }
    let episodes = value["episodes"].as_array().unwrap();
    assert_eq!(episodes.len(), 2);
    assert_eq!(episodes[0]["identity"]["id"], "kitsu:11:1");
    assert_eq!(episodes[1]["identity"]["id"], "kitsu:11:2");
    assert_eq!(episodes[0]["parent_identity"]["id"], "mal:20");
    assert_eq!(
        episodes[0]["parent_identity"]["ids"],
        item["identity"]["ids"]
    );
}

#[tokio::test]
async fn an_explicit_addon_is_asked_for_a_title_its_manifest_does_not_advertise() {
    let (app, task, asked) = stack().await;
    let (status, value) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/meta/series/mal:20?provider_id=stremio&addon_id=15",
        Value::Null,
    )
    .await;
    task.abort();
    assert_eq!(status, StatusCode::OK, "{value}");
    let mut asked = served(&asked);
    assert_eq!(asked.first(), Some(&15), "{asked:?}");
    asked.remove(0);
    asked.sort();
    assert_eq!(asked, vec![4, 15], "the show layout is looked up among the metadata add-ons");
    assert_eq!(value["item"]["metadata_origin"]["connection_id"], "addon:15");
    assert_eq!(value["item"]["title"], "Naruto");
}

#[tokio::test]
async fn a_provider_document_that_asserts_the_requested_id_in_another_namespace_is_the_same_title() {
    let (app, task, asked) = stack().await;
    let (status, value) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/meta/series/mal:21?provider_id=stremio&addon_id=15",
        Value::Null,
    )
    .await;
    task.abort();
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(served(&asked), vec![15]);
    assert_eq!(value["item"]["identity"]["id"], "mal:21");
    assert_eq!(value["episodes"][0]["identity"]["id"], "kitsu:11:1");
}

#[tokio::test]
async fn a_different_title_in_the_same_namespace_is_rejected() {
    let (app, task, _) = stack().await;
    let (status, value) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/meta/series/mal:22?provider_id=stremio&addon_id=15",
        Value::Null,
    )
    .await;
    task.abort();
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{value}");
    assert_eq!(value["error"], "Provider returned a different title");
}

#[tokio::test]
async fn an_explicit_addon_that_cannot_answer_reports_it_instead_of_using_another_addon() {
    let (app, task, asked) = stack().await;
    let (status, value) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/meta/series/tt1111111?provider_id=stremio&addon_id=15",
        Value::Null,
    )
    .await;
    task.abort();
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{value}");
    assert_eq!(
        value["error"],
        "The selected metadata add-on did not return this title"
    );
    assert_eq!(served(&asked), vec![15]);
}

fn detail_anidb(meta: &Value) -> Option<String> {
    let (Some(kind), Some(id)) = (meta["type"].as_str(), meta["id"].as_str()) else {
        return None;
    };
    viptv_engine::stremio::detail_page(
        &json!({"meta": meta}).to_string(),
        "metadata",
        kind,
        id,
        0,
        1,
    )
    .ok()
    .and_then(|detail| {
        detail
            .item
            .identity
            .ids
            .into_iter()
            .find(|id| id.namespace == "anidb")
            .map(|id| id.value)
    })
}

fn anidb(meta: &Value) -> Option<String> {
    super::provider_identity::ids(meta)
        .into_iter()
        .find(|id| id.namespace == "anidb")
        .map(|id| id.value)
}

#[test]
fn ids_keep_the_detail_identity_on_small_oversized_and_malformed_documents() {
    let base = json!({
        "id": "mal:20",
        "type": "series",
        "name": "Naruto",
        "imdb_id": "tt0409591",
        "_malId": "20",
        "_anidbId": "2392"
    });
    let mut small = base.clone();
    small["videos"] = json!([
        {"id": "mal:20:1:1", "season": 1, "episode": 1},
        {"id": "mal:20:1:2", "season": 1, "episode": 2}
    ]);
    let mut oversized = base.clone();
    oversized["videos"] = json!([
        {"id": "mal:20:1:1", "season": 1, "episode": 1, "description": "x".repeat(2 * 1024 * 1024)}
    ]);
    let mut many = base.clone();
    many["videos"] = json!(
        (0..10001)
            .map(|n| json!({"id": format!("mal:20:1:{}", n + 1), "season": 1, "episode": n + 1}))
            .collect::<Vec<_>>()
    );
    let mut malformed = base.clone();
    malformed["id"] = json!("x".repeat(513));

    assert_eq!(detail_anidb(&small).as_deref(), Some("2392"));
    assert_eq!(detail_anidb(&oversized), None);
    assert_eq!(detail_anidb(&many), None);
    assert_eq!(detail_anidb(&malformed), None);
    for meta in [&small, &oversized, &many, &malformed] {
        assert_eq!(anidb(meta), detail_anidb(meta));
    }
    let ids = super::provider_identity::ids(&small);
    let pairs: Vec<_> = ids
        .iter()
        .map(|id| (id.namespace.as_str(), id.value.as_str()))
        .collect();
    assert_eq!(
        pairs,
        vec![
            ("imdb", "tt0409591"),
            ("mal", "20"),
            ("anidb", "2392"),
        ]
    );
}

#[test]
fn ids_do_not_read_anidb_through_malformed_videos() {
    for videos in [
        json!("not-a-list"),
        json!({"id": "mal:20:1:1"}),
        json!([{"id": "mal:20:1:1", "season": 1, "episode": 1}, "bad"]),
        json!([null]),
    ] {
        let meta = json!({
            "id": "mal:20",
            "type": "series",
            "name": "Naruto",
            "imdb_id": "tt0409591",
            "_malId": "20",
            "_anidbId": "2392",
            "videos": videos
        });
        let ids = super::provider_identity::ids(&meta);
        assert!(!ids.iter().any(|id| id.namespace == "anidb"), "{meta}");
        assert!(ids.iter().any(|id| id.namespace == "mal" && id.value == "20"));
    }
}

fn thread_cpu_time() -> std::time::Duration {
    let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    assert_eq!(unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut now) }, 0);
    std::time::Duration::new(now.tv_sec as u64, now.tv_nsec as u32)
}

#[test]
fn ids_skip_the_episode_projection_of_a_large_series() {
    let meta = json!({
        "id": "large",
        "type": "series",
        "name": "Large",
        "_anidbId": "2392",
        "videos": (0..2000)
            .map(|n| json!({
                "id": format!("large-{n}"),
                "season": 1,
                "episode": n + 1,
                "title": format!("Episode {n}"),
                "description": "x".repeat(512),
                "contentRating": "TV-Y"
            }))
            .collect::<Vec<_>>()
    });
    let raw = json!({"meta": &meta}).to_string();
    let ids_cpu = (0..3)
        .map(|_| {
            let started = thread_cpu_time();
            assert_eq!(anidb(&meta).as_deref(), Some("2392"));
            thread_cpu_time() - started
        })
        .min()
        .unwrap();
    let detail_cpu = (0..3)
        .map(|_| {
            let started = thread_cpu_time();
            let detail = viptv_engine::stremio::detail_page(
                &raw,
                "metadata",
                "series",
                "large",
                0,
                1,
            )
            .unwrap();
            assert!(detail
                .item
                .identity
                .ids
                .iter()
                .any(|id| id.namespace == "anidb"));
            thread_cpu_time() - started
        })
        .min()
        .unwrap();
    assert!(
        ids_cpu * 2 < detail_cpu,
        "ids took {ids_cpu:?} against a detail projection of {detail_cpu:?}"
    );
}
