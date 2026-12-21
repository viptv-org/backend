use super::*;
use crate::{
    auth_integration_tests::fixture,
    test_support::{request, spawn},
    App,
};
use axum::{
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

#[derive(Clone, Debug)]
struct Call {
    method: String,
    uri: String,
}

fn tracking_path(path: &str) -> bool {
    path.starts_with("/player/") || path.starts_with("/library/")
}

struct FakeAddon {
    url: String,
    calls: Arc<Mutex<Vec<Call>>>,
    manifest: Arc<Mutex<Value>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for FakeAddon {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn fake_addon(manifest: Value) -> FakeAddon {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let url = format!("http://{address}/manifest.json");
    let calls = Arc::new(Mutex::new(Vec::<Call>::new()));
    let manifest = Arc::new(Mutex::new(manifest));
    let manifest_route = manifest.clone();
    let call_log = calls.clone();
    let router = Router::new()
        .route(
            "/manifest.json",
            get(move || {
                let manifest = manifest_route.clone();
                async move { Json(manifest.lock().unwrap().clone()) }
            }),
        )
        .fallback(move |req: axum::extract::Request| {
            let calls = call_log.clone();
            async move {
                let path = req.uri().path().to_owned();
                if path == "/" && req.method().is_safe() {
                    // The host probes new loopback listeners with safe requests to /.
                    return StatusCode::OK.into_response();
                }
                if !tracking_path(&path) {
                    return StatusCode::NOT_FOUND.into_response();
                }
                let method = req.method().as_str().to_owned();
                calls.lock().unwrap().push(Call {
                    method: method.clone(),
                    uri: req.uri().to_string(),
                });
                if method == "HEAD" {
                    return StatusCode::METHOD_NOT_ALLOWED.into_response();
                }
                Json(json!({"success": true})).into_response()
            }
        });
    let task = spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    crate::test_support::send_port_probe(address).await;
    FakeAddon {
        url,
        calls,
        manifest,
        task,
    }
}

struct BlockingAddon {
    addon: FakeAddon,
    released: Arc<AtomicBool>,
}

async fn blocking_addon(manifest: Value) -> BlockingAddon {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let url = format!("http://{address}/manifest.json");
    let calls = Arc::new(Mutex::new(Vec::<Call>::new()));
    let released = Arc::new(AtomicBool::new(false));
    let manifest = Arc::new(Mutex::new(manifest));
    let manifest_route = manifest.clone();
    let call_log = calls.clone();
    let gate = released.clone();
    let router = Router::new()
        .route(
            "/manifest.json",
            get(move || {
                let manifest = manifest_route.clone();
                async move { Json(manifest.lock().unwrap().clone()) }
            }),
        )
        .fallback(move |req: axum::extract::Request| {
            let calls = call_log.clone();
            let released = gate.clone();
            async move {
                let path = req.uri().path().to_owned();
                if path == "/" && req.method().is_safe() {
                    // The host probes new loopback listeners with safe requests to /.
                    return StatusCode::OK.into_response();
                }
                if !tracking_path(&path) {
                    return StatusCode::NOT_FOUND.into_response();
                }
                let method = req.method().as_str().to_owned();
                calls.lock().unwrap().push(Call {
                    method: method.clone(),
                    uri: req.uri().to_string(),
                });
                if method == "HEAD" {
                    return StatusCode::METHOD_NOT_ALLOWED.into_response();
                }
                while !released.load(Ordering::SeqCst) {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
                Json(json!({"success": true})).into_response()
            }
        });
    let task = spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    crate::test_support::send_port_probe(address).await;
    BlockingAddon {
        addon: FakeAddon {
            url,
            calls,
            manifest,
            task,
        },
        released,
    }
}

fn library_manifest(id: &str, name: &str, types: &[&str], prefixes: &[&str]) -> Value {
    json!({
        "id": id,
        "name": name,
        "version": "1.0.0",
        "types": types,
        "resources": [{"name": "library", "types": types, "idPrefixes": prefixes}],
    })
}

fn player_only_manifest(id: &str, name: &str, types: &[&str], prefixes: &[&str]) -> Value {
    json!({
        "id": id,
        "name": name,
        "version": "1.0.0",
        "types": types,
        "resources": [{"name": "player", "types": types, "idPrefixes": prefixes}],
    })
}

fn app() -> App {
    let mut app = fixture();
    app.addons.allow_test_loopback = true;
    app
}

fn add_profile_session(app: &App, account: i64, profile: i64, token: &str) {
    let db = app.db.lock().unwrap();
    db.execute(
        "INSERT OR IGNORE INTO profiles(id,name,avatar_seed,presentation_complete) VALUES(?1,?2,'seed',1)",
        params![profile, format!("Profile {profile}")],
    )
    .unwrap();
    db.execute(
        "INSERT OR REPLACE INTO profile_owners(profile_id,account_id,created_at) VALUES(?1,?2,0)",
        params![profile, account],
    )
    .unwrap();
    db.execute(
        "INSERT OR IGNORE INTO auth_profiles VALUES(?1,?2)",
        params![account, profile],
    )
    .unwrap();
    let hash = format!("{:x}", Sha256::digest(token.as_bytes()));
    db.execute(
        "INSERT OR REPLACE INTO auth_sessions(id,account_id,profile_id,access_hash,refresh_hash,csrf_hash,kind,device_name,access_expires,refresh_expires,created_at) VALUES(?1,?2,?3,?4,?5,'unused','browser','test',?6,?6,0)",
        params![
            format!("session-p{profile}"),
            account,
            profile,
            hash,
            format!("refresh-p{profile}"),
            crate::util::now() + 3600
        ],
    )
    .unwrap();
}

fn make_kids_unlocked(app: &App, profile: i64) {
    let db = app.db.lock().unwrap();
    db.execute(
        "INSERT INTO kids_profiles(profile_id,enabled,revision) VALUES(?1,1,1) ON CONFLICT(profile_id) DO UPDATE SET enabled=1,revision=kids_profiles.revision+1",
        [profile],
    )
    .unwrap();
    db.execute(
        "INSERT INTO parent_grants(session_id,expires) VALUES(?1,?2) ON CONFLICT(session_id) DO UPDATE SET expires=excluded.expires",
        params![format!("session-p{profile}"), crate::util::now() + 3600],
    )
    .unwrap();
}

async fn install(app: &App, token: &str, url: &str, extra: Value) -> (StatusCode, Value) {
    let mut body = json!({"manifest_url": url});
    if let Some(extra) = extra.as_object() {
        for (key, value) in extra {
            body[key] = value.clone();
        }
    }
    request(app, token, "POST", "/api/addons", body).await
}

fn card(kind: &str, id: &str, title: &str) -> Value {
    json!({
        "identity": {"id": id, "kind": kind, "ids": [], "episode": null, "edition": null},
        "provider_id": "cinemeta",
        "title": title,
        "subtitle": null,
        "description": null,
        "poster": null,
        "landscape": null,
        "logo": null,
        "progress": null,
        "badges": []
    })
}

async fn wait_calls(calls: &Arc<Mutex<Vec<Call>>>, count: usize) -> Vec<Call> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let snapshot = calls.lock().unwrap().clone();
        if snapshot.len() >= count {
            return snapshot;
        }
        assert!(
            Instant::now() < deadline,
            "expected {count} addon calls, saw {snapshot:?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn decode_video_ids(uri: &str) -> Vec<String> {
    let extra = uri
        .rsplit('/')
        .next()
        .unwrap()
        .trim_end_matches(".json");
    let raw = extra
        .split('&')
        .find_map(|pair| pair.strip_prefix("videoId="))
        .expect("videoId param missing");
    raw.split(',')
        .map(|part| {
            url::form_urlencoded::parse(format!("v={part}").as_bytes())
                .next()
                .map(|(_, v)| v.into_owned())
                .unwrap()
        })
        .collect()
}

#[tokio::test]
async fn library_add_and_remove_dispatch_expected_paths_change_only_and_only_get() {
    let tracker = fake_addon(library_manifest(
        "org.example.libtracker",
        "Library tracker",
        &["movie", "series"],
        &["tt"],
    ))
    .await;
    let player_only = fake_addon(player_only_manifest(
        "org.example.playeronly",
        "Player only",
        &["movie", "series"],
        &["tt"],
    ))
    .await;
    let app = app();
    let (status, installed) = install(
        &app,
        "member-token-1",
        &tracker.url,
        json!({"allow_tracking": true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{installed}");
    assert_eq!(installed["tracking"]["state"], "active");
    let (status, _) = install(
        &app,
        "member-token-1",
        &player_only.url,
        json!({"allow_tracking": true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, body) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/library",
        json!({"card": card("movie", "tt1234567", "Example Film")}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let calls = wait_calls(&tracker.calls, 1).await;
    assert_eq!(calls[0].uri, "/library/movie/tt1234567/action=libraryAdd.json");

    let (status, _) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/library",
        json!({"card": card("movie", "tt1234567", "Example Film Updated")}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    app.addons.tracking_queue.drained().await;
    assert_eq!(tracker.calls.lock().unwrap().len(), 1);

    let (status, _) = request(
        &app,
        "member-token-1",
        "DELETE",
        "/api/profiles/1/library/movie/tt1234567",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let calls = wait_calls(&tracker.calls, 2).await;
    assert_eq!(
        calls[1].uri,
        "/library/movie/tt1234567/action=libraryRemove.json"
    );

    let (status, _) = request(
        &app,
        "member-token-1",
        "DELETE",
        "/api/profiles/1/library/movie/tt1234567",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    app.addons.tracking_queue.drained().await;
    assert_eq!(tracker.calls.lock().unwrap().len(), 2);

    let (status, _) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/profiles/1/favorites/toggle",
        json!({"id": "tt7654321", "type": "series", "name": "Example Show"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let calls = wait_calls(&tracker.calls, 3).await;
    assert_eq!(
        calls[2].uri,
        "/library/series/tt7654321/action=libraryAdd.json"
    );

    let (status, _) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/profiles/1/favorites/toggle",
        json!({"id": "tt7654321", "type": "series", "name": "Example Show"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let calls = wait_calls(&tracker.calls, 4).await;
    assert_eq!(
        calls[3].uri,
        "/library/series/tt7654321/action=libraryRemove.json"
    );

    let (status, _) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/favorites",
        json!({"id": "tt2222222", "type": "movie", "name": "Legacy Fav"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let calls = wait_calls(&tracker.calls, 5).await;
    assert_eq!(
        calls[4].uri,
        "/library/movie/tt2222222/action=libraryAdd.json"
    );
    let (status, _) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/favorites",
        json!({"id": "tt2222222", "type": "movie", "name": "Legacy Fav"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    app.addons.tracking_queue.drained().await;
    assert_eq!(tracker.calls.lock().unwrap().len(), 5);

    let (status, _) = request(
        &app,
        "member-token-1",
        "DELETE",
        "/api/profiles/1/favorites/movie/tt2222222",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let calls = wait_calls(&tracker.calls, 6).await;
    assert_eq!(
        calls[5].uri,
        "/library/movie/tt2222222/action=libraryRemove.json"
    );
    let (status, _) = request(
        &app,
        "member-token-1",
        "DELETE",
        "/api/profiles/1/favorites/movie/tt2222222",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    app.addons.tracking_queue.drained().await;
    let calls = tracker.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 6);
    assert!(calls
        .iter()
        .filter(|call| tracking_path(&call.uri))
        .all(|call| call.method == "GET"), "{calls:?}");
    assert!(player_only.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn watched_and_unwatched_whole_title_single_episode_and_change_only_diffing() {
    let tracker = fake_addon(library_manifest(
        "org.example.libtracker",
        "Library tracker",
        &["movie", "series"],
        &["tt"],
    ))
    .await;
    let app = app();
    let (status, installed) = install(
        &app,
        "member-token-1",
        &tracker.url,
        json!({"allow_tracking": true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{installed}");

    let (status, _) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/progress/correct",
        json!({"id": "tt1234567", "type": "movie", "name": "Film", "duration": 100, "action": "watched"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let calls = wait_calls(&tracker.calls, 1).await;
    assert_eq!(calls[0].uri, "/library/movie/tt1234567/action=watched.json");

    let (status, _) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/progress/correct",
        json!({"id": "tt1234567", "type": "movie", "name": "Film", "duration": 100, "action": "watched"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/progress/correct",
        json!({"id": "tt1234567", "type": "movie", "name": "Film", "duration": 100, "position": 30, "action": "position"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    app.addons.tracking_queue.drained().await;
    assert_eq!(tracker.calls.lock().unwrap().len(), 1);

    let (status, _) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/progress/correct",
        json!({"id": "tt1234567", "type": "movie", "name": "Film", "duration": 100, "action": "watched"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let calls = wait_calls(&tracker.calls, 2).await;
    assert_eq!(calls[1].uri, "/library/movie/tt1234567/action=watched.json");

    let (status, _) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/progress/correct",
        json!({"id": "tt1234567", "type": "movie", "name": "Film", "duration": 100, "action": "unwatched"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let calls = wait_calls(&tracker.calls, 3).await;
    assert_eq!(calls[2].uri, "/library/movie/tt1234567/action=unwatched.json");

    let (status, _) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/progress/correct",
        json!({"id": "tt1234567", "type": "movie", "name": "Film", "duration": 100, "action": "unwatched"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    app.addons.tracking_queue.drained().await;
    assert_eq!(tracker.calls.lock().unwrap().len(), 3);

    let (status, _) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/progress/correct",
        json!({"id": "tt7654321", "type": "series", "name": "Show", "action": "watched"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let calls = wait_calls(&tracker.calls, 4).await;
    assert_eq!(calls[3].uri, "/library/series/tt7654321/action=watched.json");

    let (status, _) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/progress/correct",
        json!({"id": "tt7654321", "type": "series", "name": "Show", "action": "unwatched"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let calls = wait_calls(&tracker.calls, 5).await;
    assert_eq!(
        calls[4].uri,
        "/library/series/tt7654321/action=unwatched.json"
    );

    let (status, _) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/progress/correct",
        json!({"id": "tt7654321:1:2", "type": "series", "name": "Show", "series_id": "tt7654321", "season": 1, "episode": 2, "action": "watched"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let calls = wait_calls(&tracker.calls, 6).await;
    assert_eq!(
        calls[5].uri,
        "/library/series/tt7654321/action=watched&videoId=tt7654321%3A1%3A2.json"
    );

    let (status, _) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/progress/correct",
        json!({"id": "tt7654321:1:2", "type": "series", "name": "Show", "series_id": "tt7654321", "season": 1, "episode": 2, "action": "watched"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    app.addons.tracking_queue.drained().await;
    assert_eq!(tracker.calls.lock().unwrap().len(), 6);

    let (status, _) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/progress/correct",
        json!({"id": "tt7654321:1:2", "type": "series", "name": "Show", "series_id": "tt7654321", "season": 1, "episode": 2, "action": "unwatched"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let calls = wait_calls(&tracker.calls, 7).await;
    assert_eq!(
        calls[6].uri,
        "/library/series/tt7654321/action=unwatched&videoId=tt7654321%3A1%3A2.json"
    );

    let origin = viptv_engine::origin::MetadataOrigin {
        provider_id: "stremio".into(),
        connection_id: Some("addon:1".into()),
        incarnation: Some("0123456789abcdef0123456789abcdef".into()),
    };
    let origin_value = serde_json::to_value(&origin).unwrap();
    let identity = json!({"id":"tt3333333","kind":"movie","ids":[{"namespace":"imdb","value":"tt3333333"}],"episode":null,"edition":null});
    let scoped_card = json!({"identity":identity,"metadata_origin":origin_value,"provider_id":"addon:1","title":"Scoped Film","subtitle":null,"description":null,"poster":null,"landscape":null,"logo":null,"progress":null,"badges":[]});
    let scoped_record = json!({"identity":identity,"metadata_origin":origin_value,"parent_identity":null,"provider_id":"addon:1","title":"Scoped Film","poster":null,"landscape":null,"position_millis":100_000,"duration_millis":100_000,"updated_at_millis":1_000,"completed_at_millis":1_000,"times_watched":1,"presentation":scoped_card,"_current_completed":true});
    app.db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO engine_scoped_records VALUES(1,'playback','shared','movie','tt3333333',?1,'tt3333333',?2,?3,NULL,1000,1)",
            params![origin.key().unwrap(), identity.to_string(), scoped_record.to_string()],
        )
        .unwrap();
    let (status, _) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/progress/correct",
        json!({"id": "tt3333333", "type": "movie", "name": "Scoped Film", "action": "watched"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    app.addons.tracking_queue.drained().await;
    assert_eq!(tracker.calls.lock().unwrap().len(), 7);

    let (status, _) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/progress/correct",
        json!({"id": "tt3333333", "type": "movie", "name": "Scoped Film", "action": "unwatched"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let calls = wait_calls(&tracker.calls, 8).await;
    assert_eq!(
        calls[7].uri,
        "/library/movie/tt3333333/action=unwatched.json"
    );
}

#[tokio::test]
async fn episode_batching_splits_at_100_and_sends_only_changed_episodes() {
    let tracker = fake_addon(library_manifest(
        "org.example.libtracker",
        "Library tracker",
        &["series"],
        &["tt"],
    ))
    .await;
    let app = app();
    let (status, installed) = install(
        &app,
        "member-token-1",
        &tracker.url,
        json!({"allow_tracking": true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{installed}");

    let mut episodes = Vec::with_capacity(250);
    let mut expected_ids = Vec::with_capacity(250);
    for season in 1..=10u32 {
        for episode in 1..=25u32 {
            let id = format!("tt7654321:{season}:{episode}");
            expected_ids.push(id.clone());
            episodes.push(json!({"id": id, "season": season, "episode": episode}));
        }
    }

    let (status, body) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/progress/correct",
        json!({"id": "tt7654321", "type": "series", "name": "Long Show", "action": "watched", "episodes": episodes}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["updated"], 250);
    assert_eq!(body["changed"], 250);

    let calls = wait_calls(&tracker.calls, 3).await;
    app.addons.tracking_queue.drained().await;
    assert_eq!(tracker.calls.lock().unwrap().len(), 3);
    let batch_sizes: Vec<usize> = calls.iter().map(|c| decode_video_ids(&c.uri).len()).collect();
    assert_eq!(batch_sizes, vec![100, 100, 50]);
    for call in &calls {
        assert_eq!(call.method, "GET");
        assert!(
            call.uri
                .starts_with("/library/series/tt7654321/action=watched&videoId="),
            "{}",
            call.uri
        );
        assert!(call.uri.ends_with(".json"), "{}", call.uri);
    }
    let received_ids: Vec<String> = calls
        .iter()
        .flat_map(|c| decode_video_ids(&c.uri))
        .collect();
    assert_eq!(received_ids, expected_ids);

    let (status, body) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/progress/correct",
        json!({"id": "tt7654321", "type": "series", "name": "Long Show", "action": "watched", "episodes": episodes}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["changed"], 0);
    app.addons.tracking_queue.drained().await;
    assert_eq!(tracker.calls.lock().unwrap().len(), 3);

    let subset: Vec<Value> = episodes[..50].to_vec();
    let (status, body) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/progress/correct",
        json!({"id": "tt7654321", "type": "series", "name": "Long Show", "action": "unwatched", "episodes": subset}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["changed"], 50);
    let calls = wait_calls(&tracker.calls, 4).await;
    assert!(
        calls[3]
            .uri
            .starts_with("/library/series/tt7654321/action=unwatched&videoId="),
        "{}",
        calls[3].uri
    );
    assert_eq!(decode_video_ids(&calls[3].uri), expected_ids[..50]);

    let (status, body) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/progress/correct",
        json!({"id": "tt7654321", "type": "series", "name": "Long Show", "action": "watched", "episodes": episodes}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["changed"], 50);
    let calls = wait_calls(&tracker.calls, 5).await;
    assert_eq!(decode_video_ids(&calls[4].uri), expected_ids[..50]);

    let (status, body) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/progress/correct",
        json!({"id": "tt7654321", "type": "series", "name": "Long Show", "action": "unwatched", "episodes": episodes}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["changed"], 250);
    let calls = wait_calls(&tracker.calls, 8).await;
    let unwatch_sizes: Vec<usize> = calls[5..8]
        .iter()
        .map(|c| decode_video_ids(&c.uri).len())
        .collect();
    assert_eq!(unwatch_sizes, vec![100, 100, 50]);
    for call in &calls[5..8] {
        assert!(
            call.uri
                .starts_with("/library/series/tt7654321/action=unwatched&videoId="),
            "{}",
            call.uri
        );
    }
}

#[tokio::test]
async fn library_resource_type_prefix_filtering_and_addon_episode_ids() {
    let kitsu = fake_addon(library_manifest(
        "org.example.kitsu",
        "Kitsu library tracker",
        &["series"],
        &["kitsu:"],
    ))
    .await;
    let app = app();
    let (status, installed) = install(
        &app,
        "member-token-1",
        &kitsu.url,
        json!({"allow_tracking": true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{installed}");

    let (status, _) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/library",
        json!({"card": card("movie", "tt1234567", "Film")}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/library",
        json!({"card": card("series", "mal:42", "MAL Anime")}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/progress/correct",
        json!({"id": "tt7654321:1:1", "type": "series", "name": "IMDb Show", "series_id": "tt7654321", "season": 1, "episode": 1, "action": "watched"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(kitsu.calls.lock().unwrap().is_empty());

    let (status, _) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/library",
        json!({"card": card("series", "kitsu:11", "Kitsu Show")}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let calls = wait_calls(&kitsu.calls, 1).await;
    assert_eq!(
        calls[0].uri,
        "/library/series/kitsu:11/action=libraryAdd.json"
    );

    let (status, _) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/progress/correct",
        json!({"id": "kitsu:11:2:5", "type": "series", "name": "Kitsu Show", "series_id": "kitsu:11", "season": 2, "episode": 5, "action": "watched"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let calls = wait_calls(&kitsu.calls, 2).await;
    assert_eq!(
        calls[1].uri,
        "/library/series/kitsu:11/action=watched&videoId=kitsu%3A11%3A2%3A5.json"
    );
}

#[tokio::test]
async fn library_simkl_identities_map_only_through_verified_imdb_mappings() {
    let simkl_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let simkl_base = format!("http://{}", simkl_listener.local_addr().unwrap());
    let simkl_router = Router::new()
        .route(
            "/movies/10",
            get(|| async {
                Json(json!({"title":"Mapped","ids":{"simkl":10,"imdb":"tt1234567"}}))
            }),
        )
        .route(
            "/movies/11",
            get(|| async { Json(json!({"title":"Unmappable","ids":{"simkl":11}})) }),
        )
        .route(
            "/tv/20",
            get(|| async {
                Json(json!({"title":"Mapped Show","ids":{"simkl":20,"imdb":"tt7654321"}}))
            }),
        )
        .route(
            "/tv/21",
            get(|| async { Json(json!({"title":"Unmappable Show","ids":{"simkl":21}})) }),
        );
    let simkl_task = spawn(async move {
        axum::serve(simkl_listener, simkl_router).await.unwrap();
    });
    let tracker = fake_addon(library_manifest(
        "org.example.libtracker",
        "Library tracker",
        &["movie", "series"],
        &["tt"],
    ))
    .await;
    let mut app = app();
    app.simkl = Arc::new(crate::simkl::Service::fixture(&simkl_base));
    let (status, installed) = install(
        &app,
        "member-token-1",
        &tracker.url,
        json!({"allow_tracking": true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{installed}");

    let (status, _) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/library",
        json!({"card": card("movie", "simkl:movie:10", "Mapped Movie")}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let calls = wait_calls(&tracker.calls, 1).await;
    assert_eq!(
        calls[0].uri,
        "/library/movie/tt1234567/action=libraryAdd.json"
    );

    let mut spoofed = card("movie", "simkl:movie:11", "Unmappable Movie");
    spoofed["identity"]["ids"] = json!([{"namespace": "imdb", "value": "tt9999999"}]);
    let (status, _) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/library",
        json!({"card": spoofed}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert_eq!(tracker.calls.lock().unwrap().len(), 1);

    let (status, _) = request(
        &app,
        "member-token-1",
        "DELETE",
        "/api/profiles/1/library/movie/simkl:movie:10",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let calls = wait_calls(&tracker.calls, 2).await;
    assert_eq!(
        calls[1].uri,
        "/library/movie/tt1234567/action=libraryRemove.json"
    );

    let (status, _) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/progress/correct",
        json!({"id": "simkl:tv:20:1:2", "type": "series", "name": "Mapped Show", "series_id": "simkl:tv:20", "season": 1, "episode": 2, "action": "watched"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let calls = wait_calls(&tracker.calls, 3).await;
    assert_eq!(
        calls[2].uri,
        "/library/series/tt7654321/action=watched&videoId=tt7654321%3A1%3A2.json"
    );

    let (status, _) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/progress/correct",
        json!({"id": "simkl:tv:21:1:1", "type": "series", "name": "Unmappable Show", "series_id": "simkl:tv:21", "season": 1, "episode": 1, "action": "watched"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert_eq!(tracker.calls.lock().unwrap().len(), 3);
    simkl_task.abort();
}

#[tokio::test]
async fn stremio_import_library_hydration_and_background_repair_never_emit_library_events() {
    let tracker = fake_addon(library_manifest(
        "org.example.libtracker",
        "Library tracker",
        &["movie", "series"],
        &["tt"],
    ))
    .await;
    let stremio_items = vec![
        json!({
            "_id": "tt1111111",
            "type": "movie",
            "name": "Imported Film",
            "removed": false,
            "temp": false,
            "state": {
                "lastWatched": "2025-01-01T00:00:00.000Z",
                "timeOffset": 98000,
                "duration": 100000,
                "timesWatched": 1
            }
        }),
        json!({
            "_id": "tt2222222",
            "type": "series",
            "name": "Imported Show",
            "removed": false,
            "temp": false,
            "state": {
                "lastWatched": "2025-01-01T00:00:00.000Z",
                "video_id": "tt2222222:1:2",
                "timeOffset": 10000,
                "duration": 100000,
                "timesWatched": 0
            }
        }),
    ];
    let stremio_router = Router::new()
        .route(
            "/login",
            post(|| async {
                Json(json!({"result":{"authKey":"synthetic-token","user":{"_id":"synthetic-source"}}}))
            }),
        )
        .route(
            "/datastoreGet",
            post(move || {
                let items = stremio_items.clone();
                async move { Json(json!({"result": items})) }
            }),
        )
        .route(
            "/addonCollectionGet",
            post(|| async { Json(json!({"result":{"addons":[]}})) }),
        );
    let stremio_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let stremio_endpoint = format!("http://{}", stremio_listener.local_addr().unwrap());
    let stremio_task = spawn(async move {
        axum::serve(stremio_listener, stremio_router).await.unwrap();
    });

    let mut app = app();
    let backup_dir = tempfile::tempdir().unwrap();
    let service = Arc::get_mut(&mut app.stremio_import).unwrap();
    service.endpoint = Some(stremio_endpoint.clone());
    service.public_metadata_endpoint = Some(stremio_endpoint);
    service.backup_directory = Some(backup_dir.path().join("backups"));
    let meta_addon = crate::engine_v3::library::hydration_tests::metadata_addon(&mut app).await;

    let (status, installed) = install(
        &app,
        "member-token-1",
        &tracker.url,
        json!({"allow_tracking": true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{installed}");

    let (status, preview) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/profiles/1/imports/stremio/preview",
        json!({"email": "synthetic@example.invalid", "password": "synthetic-private-password", "import_library": true, "import_progress": true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    let preview_id = preview["preview_id"].as_str().unwrap();
    let (status, applied) = request(
        &app,
        "member-token-1",
        "POST",
        &format!("/api/profiles/1/imports/stremio/{preview_id}/apply"),
        json!({"confirm": true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    assert_eq!(applied["summary"]["favorites_added"], 2);
    assert!(applied["summary"]["progress_added"].as_u64().unwrap() >= 1);

    let principal = crate::auth::Principal::Account {
        account_id: 1,
        role: "owner".into(),
        profile_id: Some(1),
        session_id: Some("s1".into()),
    };
    let lease = crate::ResourceLease {
        policy_revision: 0,
        principal,
        session_id: Some("s1".into()),
    };
    assert!(crate::engine_v3::library::hydration::schedule(&app, &lease, 1));
    crate::engine_v3::library::hydration::settled(&app, 1).await;
    assert!(meta_addon.calls.load(Ordering::SeqCst) >= 1);

    crate::engine_v3::anime_show_migration::run(&app)
        .await
        .unwrap();

    let (status, _) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/progress",
        json!({
            "record": {
                "identity": {"id": "tt4444444", "kind": "movie", "ids": [], "episode": null, "edition": null},
                "provider_id": "fixture",
                "title": "Watched via playback",
                "poster": null,
                "landscape": null,
                "position_millis": 100_000,
                "duration_millis": 100_000,
                "updated_at_millis": 0,
                "completed_at_millis": null,
                "parent_identity": null
            },
            "ended": true
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(
        tracker.calls.lock().unwrap().is_empty(),
        "background/import/hydration/playback-progress flows must not emit library tracking events: {:?}",
        tracker.calls.lock().unwrap()
    );
    stremio_task.abort();
}

#[tokio::test]
async fn library_events_respect_kids_consent_reconsent_profile_disable_and_simkl_overlap_fences() {
    let tracker = fake_addon(library_manifest(
        "org.example.libtracker",
        "Library tracker",
        &["movie"],
        &["tt"],
    ))
    .await;
    let app = app();
    add_profile_session(&app, 1, 2, "profile-two-token");

    let (status, installed) = install(
        &app,
        "member-token-1",
        &tracker.url,
        json!({"allow_tracking": true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{installed}");
    let addon_id = installed["id"].as_i64().unwrap();

    let (status, _) = request(
        &app,
        "profile-two-token",
        "PUT",
        "/api/profiles/2/library",
        json!({"card": card("movie", "tt1000001", "Unconsented")}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = request(
        &app,
        "profile-two-token",
        "PUT",
        "/api/profiles/2/progress/correct",
        json!({"id": "tt1000001", "type": "movie", "name": "Unconsented", "action": "watched"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(tracker.calls.lock().unwrap().is_empty());

    let p2_consent = format!("/api/profiles/2/addons/{addon_id}/tracking-consent");
    let (status, _) = request(
        &app,
        "profile-two-token",
        "PUT",
        &p2_consent,
        json!({"consented": true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = request(
        &app,
        "profile-two-token",
        "PUT",
        "/api/profiles/2/library",
        json!({"card": card("movie", "tt1000002", "Consented")}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    wait_calls(&tracker.calls, 1).await;

    let (status, _) = request(
        &app,
        "profile-two-token",
        "PUT",
        &p2_consent,
        json!({"consented": false}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = request(
        &app,
        "profile-two-token",
        "DELETE",
        "/api/profiles/2/library/movie/tt1000002",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(tracker.calls.lock().unwrap().len(), 1);

    let (status, _) = request(
        &app,
        "profile-two-token",
        "PUT",
        &p2_consent,
        json!({"consented": true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    make_kids_unlocked(&app, 2);
    {
        let db = app.db.lock().unwrap();
        db.execute(
            "INSERT INTO kids_approvals(profile_id,kind,id) VALUES(2,'movie','tt1000003')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO kids_media(account_id,kind,id,parent_id,metadata,age,conflict,updated_at) VALUES(1,'movie','tt1000003','tt1000003','{\"id\":\"tt1000003\",\"type\":\"movie\",\"name\":\"Kids Film\"}',0,0,0)",
            [],
        )
        .unwrap();
    }
    let (status, body) = request(
        &app,
        "profile-two-token",
        "PUT",
        "/api/profiles/2/library",
        json!({"card": card("movie", "tt1000003", "Kids Film")}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = request(
        &app,
        "profile-two-token",
        "PUT",
        "/api/profiles/2/progress/correct",
        json!({"id": "tt1000003", "type": "movie", "name": "Kids Film", "action": "watched"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(tracker.calls.lock().unwrap().len(), 1);

    let (status, _) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/addon-activation",
        json!({"connection_id": format!("addon:{addon_id}"), "enabled": false}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/library",
        json!({"card": card("movie", "tt1000004", "Disabled")}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(tracker.calls.lock().unwrap().len(), 1);
    let (status, _) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/addon-activation",
        json!({"connection_id": format!("addon:{addon_id}"), "enabled": true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    *tracker.manifest.lock().unwrap() = library_manifest(
        "org.example.libtracker",
        "Library tracker",
        &["movie", "series"],
        &["tt"],
    );
    let (status, upgraded) = install(&app, "member-token-1", &tracker.url, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{upgraded}");
    assert_eq!(upgraded["tracking"]["state"], "needs_reconsent");
    let (status, _) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/library",
        json!({"card": card("movie", "tt1000005", "Needs Reconsent")}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(tracker.calls.lock().unwrap().len(), 1);

    let p1_consent = format!("/api/profiles/1/addons/{addon_id}/tracking-consent");
    let (status, reconsented) = request(
        &app,
        "member-token-1",
        "PUT",
        &p1_consent,
        json!({"consented": true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reconsented}");
    assert_eq!(reconsented["state"], "active");
    let (status, _) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/library",
        json!({"card": card("series", "tt1000006", "Reconsented Show")}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    wait_calls(&tracker.calls, 2).await;
}

#[tokio::test]
async fn library_simkl_native_overlap_fence_and_opt_in() {
    let tracker = fake_addon(library_manifest(
        "org.example.libtracker",
        "Library tracker",
        &["movie"],
        &["tt"],
    ))
    .await;
    let simkl_addon = fake_addon(library_manifest(
        "com.simkl.tracker",
        "Simkl library tracker",
        &["movie"],
        &["tt"],
    ))
    .await;
    let app = app();
    app.db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO simkl_links(profile_id,account_id,revision,credential) VALUES(1,1,1,'fixture-credential') ON CONFLICT(profile_id) DO UPDATE SET credential='fixture-credential'",
            [],
        )
        .unwrap();
    let (status, installed_other) = install(
        &app,
        "member-token-1",
        &tracker.url,
        json!({"allow_tracking": true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{installed_other}");
    assert_eq!(installed_other["tracking"]["state"], "active");

    let (status, installed_simkl) = install(
        &app,
        "member-token-1",
        &simkl_addon.url,
        json!({"allow_tracking": true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{installed_simkl}");
    assert_eq!(installed_simkl["tracking"]["state"], "native_overlap_paused");
    let simkl_addon_id = installed_simkl["id"].as_i64().unwrap();

    let (status, _) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/library",
        json!({"card": card("movie", "tt1000007", "Overlap Blocked")}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    wait_calls(&tracker.calls, 1).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(simkl_addon.calls.lock().unwrap().is_empty());

    let consent_path = format!("/api/profiles/1/addons/{simkl_addon_id}/tracking-consent");
    let (status, opted_in) = request(
        &app,
        "member-token-1",
        "PUT",
        &consent_path,
        json!({"consented": true, "native_overlap_opt_in": true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{opted_in}");
    assert_eq!(opted_in["state"], "active");

    let (status, _) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/progress/correct",
        json!({"id": "tt1000007", "type": "movie", "name": "Overlap Allowed", "action": "watched"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let calls = wait_calls(&simkl_addon.calls, 1).await;
    assert_eq!(calls[0].uri, "/library/movie/tt1000007/action=watched.json");

    let (status, paused) = request(
        &app,
        "member-token-1",
        "PUT",
        &consent_path,
        json!({"native_overlap_opt_in": false}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{paused}");
    assert_eq!(paused["state"], "native_overlap_paused");
    let (status, _) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/progress/correct",
        json!({"id": "tt1000007", "type": "movie", "name": "Overlap Paused Again", "action": "unwatched"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(simkl_addon.calls.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn scoped_library_save_and_remove_dispatch_change_only_library_events() {
    let tracker = fake_addon(library_manifest(
        "org.example.libtracker",
        "Library tracker",
        &["movie"],
        &["tt"],
    ))
    .await;
    let mut app = app();
    let _meta = crate::engine_v3::library::hydration_tests::metadata_addon(&mut app).await;
    let (status, installed) = install(
        &app,
        "member-token-1",
        &tracker.url,
        json!({"allow_tracking": true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{installed}");

    let (status, detail) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/meta/movie/tt5555555?provider_id=stremio&addon_id=501",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    let scoped_card = detail["item"].clone();
    assert!(scoped_card["metadata_origin"].is_object(), "{scoped_card}");

    let (status, body) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/library",
        json!({"card": scoped_card}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let calls = wait_calls(&tracker.calls, 1).await;
    assert_eq!(calls[0].uri, "/library/movie/tt5555555/action=libraryAdd.json");

    let (status, body) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/library",
        json!({"card": scoped_card}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    app.addons.tracking_queue.drained().await;
    assert_eq!(tracker.calls.lock().unwrap().len(), 1);

    let origin_q = url::form_urlencoded::byte_serialize(
        scoped_card["metadata_origin"].to_string().as_bytes(),
    )
    .collect::<String>();
    let card_q =
        url::form_urlencoded::byte_serialize(scoped_card.to_string().as_bytes()).collect::<String>();
    let remove_path = format!(
        "/api/profiles/1/library/movie/tt5555555?metadata_origin={origin_q}&card={card_q}"
    );
    let (status, body) = request(&app, "member-token-1", "DELETE", &remove_path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let calls = wait_calls(&tracker.calls, 2).await;
    assert_eq!(
        calls[1].uri,
        "/library/movie/tt5555555/action=libraryRemove.json"
    );

    let (status, body) = request(&app, "member-token-1", "DELETE", &remove_path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    app.addons.tracking_queue.drained().await;
    assert_eq!(tracker.calls.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn library_events_respect_bounded_queue_and_never_require_head() {
    let addon = blocking_addon(library_manifest(
        "org.example.libtracker",
        "Library tracker",
        &["movie"],
        &["tt"],
    ))
    .await;
    let app = app();
    let (status, installed) = install(
        &app,
        "member-token-1",
        &addon.addon.url,
        json!({"allow_tracking": true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{installed}");

    let held = app.addons.tracking_queue.hold_dispatch().await;
    for index in 0..64u64 {
        let id = format!("tt{:07}", 2_000_000 + index);
        let (status, _) = request(
            &app,
            "member-token-1",
            "PUT",
            "/api/profiles/1/library",
            json!({"card": card("movie", &id, &format!("Film {index}"))}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }
    assert_eq!(app.addons.tracking_queue.pending_len(1), super::tracking::PROFILE_QUEUE_LIMIT);
    drop(held);
    addon.released.store(true, Ordering::SeqCst);
    app.addons.tracking_queue.drained().await;
    let calls = addon.addon.calls.lock().unwrap().len();
    assert!(
        calls > 0 && calls <= super::tracking::PROFILE_QUEUE_LIMIT + 1,
        "queue cap delivered {calls} events"
    );
    assert!(
        addon
            .addon
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|call| tracking_path(&call.uri))
            .all(|call| call.method == "GET"),
        "tracking egress never requires HEAD"
    );
}
