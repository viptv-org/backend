use super::*;
use crate::{
    auth_integration_tests::fixture,
    test_support::{is_port_probe, request, spawn},
    App,
};
use axum::{
    http::StatusCode,
    response::IntoResponse,
    routing::get,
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
    base: String,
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
    let base = format!("http://{address}");
    let url = format!("{base}/manifest.json");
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
                if is_port_probe(req.method(), &path) {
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
    FakeAddon { base, url, calls, manifest, task }
}

struct BlockingAddon {
    addon: FakeAddon,
    released: Arc<AtomicBool>,
}

async fn blocking_addon(manifest: Value) -> BlockingAddon {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let base = format!("http://{address}");
    let url = format!("{base}/manifest.json");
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
                if is_port_probe(req.method(), &path) {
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
        addon: FakeAddon { base, url, calls, manifest, task },
        released,
    }
}

fn player_manifest(id: &str, name: &str, types: &[&str], prefixes: &[&str]) -> Value {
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
    db.execute("INSERT OR IGNORE INTO auth_profiles VALUES(?1,?2)", params![account, profile])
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

fn media_identity(id: &str, kind: &str, coords: Option<(u32, u32)>) -> Value {
    json!({
        "id": id,
        "kind": kind,
        "ids": [],
        "episode": coords.map(|(season, episode)| json!({"order":"aired","season":season,"episode":episode})),
        "edition": null,
    })
}

fn play_body(
    attempt: &str,
    sequence: u64,
    event: &str,
    identity: Value,
    parent: Option<Value>,
    position: u64,
    duration: u64,
) -> Value {
    let mut body = json!({
        "attempt_id": attempt,
        "sequence": sequence,
        "identity": identity,
        "event": event,
        "position_millis": position,
        "duration_millis": duration,
    });
    if let Some(parent) = parent {
        body["parent_identity"] = parent;
    }
    body
}

async fn playback(app: &App, token: &str, profile: i64, body: Value) -> (StatusCode, Value) {
    request(
        app,
        token,
        "POST",
        &format!("/api/profiles/{profile}/playback-events"),
        body,
    )
    .await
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

async fn list(app: &App, token: &str) -> Value {
    let (status, body) = request(app, token, "GET", "/api/addons", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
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

#[tokio::test]
async fn player_events_dispatch_expected_paths_ids_and_only_get() {
    let addon = fake_addon(player_manifest(
        "org.example.tracker",
        "Example tracker",
        &["movie", "series"],
        &["tt"],
    ))
    .await;
    let app = app();
    let (status, installed) = install(&app, "member-token-1", &addon.url, json!({"allow_tracking":true})).await;
    assert_eq!(status, StatusCode::OK, "{installed}");
    assert_eq!(installed["tracking"]["tracking"], true);
    assert_eq!(installed["tracking"]["capability"], "Tracking");
    assert_eq!(installed["tracking"]["state"], "active");
    assert_eq!(installed["tracking"]["events"], json!(["player"]));
    assert_eq!(installed["tracking"]["scope"]["player"]["types"], json!(["movie", "series"]));
    assert_eq!(installed["tracking"]["scope"]["player"]["id_prefixes"], json!(["tt"]));
    assert_eq!(installed["tracking_state"], "active");

    let (status, _) = playback(
        &app,
        "member-token-1",
        1,
        play_body(
            "movie-attempt",
            1,
            "start",
            media_identity("tt1234567", "movie", None),
            None,
            0,
            100_000,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let calls = wait_calls(&addon.calls, 1).await;
    assert_eq!(
        calls[0].uri,
        "/player/movie/tt1234567/action=start&currentTime=0&duration=100000.json"
    );

    let (status, _) = playback(
        &app,
        "member-token-1",
        1,
        play_body(
            "movie-attempt",
            2,
            "pause",
            media_identity("tt1234567", "movie", None),
            None,
            25_000,
            100_000,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let calls = wait_calls(&addon.calls, 2).await;
    assert_eq!(
        calls[1].uri,
        "/player/movie/tt1234567/action=pause&currentTime=25000&duration=100000.json"
    );

    let (status, _) = playback(
        &app,
        "member-token-1",
        1,
        play_body(
            "movie-attempt",
            3,
            "stop",
            media_identity("tt1234567", "movie", None),
            None,
            100_000,
            100_000,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let calls = wait_calls(&addon.calls, 3).await;
    assert_eq!(
        calls[2].uri,
        "/player/movie/tt1234567/action=stop&currentTime=100000&duration=100000.json"
    );

    let (status, _) = playback(
        &app,
        "member-token-1",
        1,
        play_body(
            "episode-attempt",
            1,
            "start",
            media_identity("tt7654321:1:2", "series", Some((1, 2))),
            Some(media_identity("tt7654321", "series", None)),
            0,
            50_000,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let calls = wait_calls(&addon.calls, 4).await;
    assert_eq!(
        calls[3].uri,
        "/player/series/tt7654321:1:2/action=start&currentTime=0&duration=50000.json"
    );
    assert!(calls
        .iter()
        .filter(|call| tracking_path(&call.uri))
        .all(|call| call.method == "GET"), "{calls:?}");
    assert!(calls.iter().all(|call| !call.uri.contains("action=") || !call.uri.ends_with(".json/")));
}

#[tokio::test]
async fn a_short_open_of_a_finished_title_is_not_reported_as_a_start() {
    let addon = fake_addon(player_manifest("org.example.tracker", "Example tracker", &["movie", "series"], &["tt"])).await;
    let app = app();
    let (status, installed) = install(&app, "member-token-1", &addon.url, json!({"allow_tracking":true})).await;
    assert_eq!(status, StatusCode::OK, "{installed}");
    let film = media_identity("tt1234567", "movie", None);
    let (status, saved) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/progress",
        json!({"ended":true,"record":{"identity":film,"provider_id":"stremio","title":"Film","poster":null,"landscape":null,"position_millis":100_000,"duration_millis":100_000,"updated_at_millis":0,"completed_at_millis":null}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    for (sequence, event, position) in [(1, "start", 0), (2, "pause", 4_999), (3, "start", 4_999), (4, "pause", 25_000)] {
        let (status, answer) = playback(&app, "member-token-1", 1, play_body("again", sequence, event, film.clone(), None, position, 100_000)).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
    }
    let calls = wait_calls(&addon.calls, 1).await;
    assert_eq!(calls[0].uri, "/player/movie/tt1234567/action=pause&currentTime=25000&duration=100000.json", "{calls:?}");
    assert_eq!(calls.len(), 1, "{calls:?}");
}

#[tokio::test]
async fn resource_type_and_prefix_filtering_and_addon_episode_id_survive() {
    let addon = fake_addon(player_manifest(
        "org.example.kitsu",
        "Kitsu tracker",
        &["series"],
        &["kitsu:"],
    ))
    .await;
    let app = app();
    let (status, installed) = install(&app, "member-token-1", &addon.url, json!({"allow_tracking":true})).await;
    assert_eq!(status, StatusCode::OK, "{installed}");

    let (status, _) = playback(
        &app,
        "member-token-1",
        1,
        play_body(
            "movie",
            1,
            "start",
            media_identity("tt1234567", "movie", None),
            None,
            0,
            10_000,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = playback(
        &app,
        "member-token-1",
        1,
        play_body(
            "wrong-prefix",
            1,
            "start",
            media_identity("mal:42:1:1", "series", Some((1, 1))),
            Some(media_identity("mal:42", "series", None)),
            0,
            10_000,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    app.addons.tracking_queue.drained().await;
    assert!(addon.calls.lock().unwrap().is_empty());

    let (status, _) = playback(
        &app,
        "member-token-1",
        1,
        play_body(
            "kitsu",
            1,
            "start",
            media_identity("kitsu:11:2:5", "series", Some((2, 5))),
            Some(media_identity("kitsu:11", "series", None)),
            0,
            10_000,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let calls = wait_calls(&addon.calls, 1).await;
    assert_eq!(
        calls[0].uri,
        "/player/series/kitsu:11:2:5/action=start&currentTime=0&duration=10000.json"
    );
}

#[tokio::test]
async fn simkl_identities_map_only_through_verified_imdb_mappings() {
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
        );
    let simkl_task = spawn(async move {
        axum::serve(simkl_listener, simkl_router).await.unwrap();
    });
    let addon = fake_addon(player_manifest(
        "org.example.tracker",
        "Tracker",
        &["movie", "series"],
        &["tt"],
    ))
    .await;
    let mut app = app();
    app.simkl = Arc::new(crate::simkl::Service::fixture(&simkl_base));
    let (status, installed) = install(&app, "member-token-1", &addon.url, json!({"allow_tracking":true})).await;
    assert_eq!(status, StatusCode::OK, "{installed}");

    let (status, _) = playback(
        &app,
        "member-token-1",
        1,
        play_body(
            "simkl-movie",
            1,
            "start",
            media_identity("simkl:movie:10", "movie", None),
            None,
            5_000,
            120_000,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let calls = wait_calls(&addon.calls, 1).await;
    assert_eq!(
        calls[0].uri,
        "/player/movie/tt1234567/action=start&currentTime=5000&duration=120000.json"
    );

    for (attempt, identity, kind, coords, parent) in [
        (
            "unmappable",
            "simkl:movie:11",
            "movie",
            None,
            None,
        ),
        (
            "missing",
            "simkl:movie:12",
            "movie",
            None,
            None,
        ),
    ] {
        let (status, _) = playback(
            &app,
            "member-token-1",
            1,
            play_body(
                attempt,
                1,
                "start",
                media_identity(identity, kind, coords),
                parent,
                0,
                100_000,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }
    app.addons.tracking_queue.drained().await;
    assert_eq!(addon.calls.lock().unwrap().len(), 1);

    let (status, _) = playback(
        &app,
        "member-token-1",
        1,
        play_body(
            "simkl-episode",
            1,
            "start",
            media_identity("simkl:tv:20:1:2", "series", Some((1, 2))),
            Some(media_identity("simkl:tv:20", "series", None)),
            0,
            45_000,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let calls = wait_calls(&addon.calls, 2).await;
    assert_eq!(
        calls[1].uri,
        "/player/series/tt7654321:1:2/action=start&currentTime=0&duration=45000.json"
    );
    simkl_task.abort();
}

#[tokio::test]
async fn per_profile_consent_revoke_and_scope_upgrade_manage_reconsent() {
    let addon = fake_addon(player_manifest(
        "org.example.tracker",
        "Tracker",
        &["movie"],
        &["tt"],
    ))
    .await;
    let app = app();
    add_profile_session(&app, 1, 2, "profile-two-token");
    let (status, installed) = install(&app, "member-token-1", &addon.url, json!({"allow_tracking":true})).await;
    assert_eq!(status, StatusCode::OK, "{installed}");
    let addon_id = installed["id"].as_i64().unwrap();
    assert_eq!(installed["tracking"]["state"], "active");

    let listed = list(&app, "profile-two-token").await;
    assert_eq!(listed["items"][0]["tracking"]["state"], "not_sharing");
    let (status, _) = playback(
        &app,
        "profile-two-token",
        2,
        play_body(
            "p2-before",
            1,
            "start",
            media_identity("tt1234567", "movie", None),
            None,
            0,
            100_000,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    app.addons.tracking_queue.drained().await;
    assert!(addon.calls.lock().unwrap().is_empty());

    let consent_path = format!("/api/profiles/2/addons/{addon_id}/tracking-consent");
    let (status, granted) = request(
        &app,
        "profile-two-token",
        "PUT",
        &consent_path,
        json!({"consented":true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{granted}");
    assert_eq!(granted["state"], "active");
    assert_eq!(granted["tracking"]["state"], "active");
    let (status, _) = playback(
        &app,
        "profile-two-token",
        2,
        play_body(
            "p2-after",
            1,
            "start",
            media_identity("tt1234567", "movie", None),
            None,
            0,
            100_000,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    wait_calls(&addon.calls, 1).await;

    let (status, revoked) = request(
        &app,
        "profile-two-token",
        "PUT",
        &consent_path,
        json!({"consented":false}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{revoked}");
    assert_eq!(revoked["state"], "not_sharing");
    let (status, _) = playback(
        &app,
        "profile-two-token",
        2,
        play_body(
            "p2-revoked",
            1,
            "start",
            media_identity("tt1234567", "movie", None),
            None,
            0,
            100_000,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    app.addons.tracking_queue.drained().await;
    assert_eq!(addon.calls.lock().unwrap().len(), 1);
    let (status, _) = playback(
        &app,
        "member-token-1",
        1,
        play_body(
            "p1-still-active",
            1,
            "start",
            media_identity("tt1234567", "movie", None),
            None,
            0,
            100_000,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    wait_calls(&addon.calls, 2).await;

    *addon.manifest.lock().unwrap() = json!({
        "id":"org.example.tracker",
        "name":"Tracker",
        "version":"2.0.0",
        "types":["movie"],
        "resources":[
            {"name":"player","types":["movie","series"],"idPrefixes":["tt"]},
            {"name":"library","types":["movie"],"idPrefixes":["tt"]}
        ]
    });
    let (status, refreshed) = install(&app, "member-token-1", &addon.url, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{refreshed}");
    assert_eq!(refreshed["tracking"]["state"], "needs_reconsent");
    let listed = list(&app, "member-token-1").await;
    assert_eq!(listed["items"][0]["tracking"]["state"], "needs_reconsent");
    let listed_two = list(&app, "profile-two-token").await;
    assert_eq!(listed_two["items"][0]["tracking"]["state"], "not_sharing");
    let (status, _) = playback(
        &app,
        "member-token-1",
        1,
        play_body(
            "p1-paused",
            1,
            "start",
            media_identity("tt1234567", "movie", None),
            None,
            0,
            100_000,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    app.addons.tracking_queue.drained().await;
    assert_eq!(addon.calls.lock().unwrap().len(), 2);

    let listed = list(&app, "member-token-1").await;
    let stale = listed["items"][0]["tracking"]["consent"]["scope_fingerprint"]
        .as_str()
        .unwrap()
        .to_owned();
    let current = listed["items"][0]["tracking"]["scope_fingerprint"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(stale, current);
    let consent_path = format!("/api/profiles/1/addons/{addon_id}/tracking-consent");
    let (status, stale_reply) = request(
        &app,
        "member-token-1",
        "PUT",
        &consent_path,
        json!({"consented":true,"scope_fingerprint":stale}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{stale_reply}");
    assert_eq!(stale_reply["error_code"], "tracking_scope_changed");
    let (status, regranted) = request(
        &app,
        "member-token-1",
        "PUT",
        &consent_path,
        json!({"consented":true,"scope_fingerprint":current}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{regranted}");
    assert_eq!(regranted["state"], "active");
    let (status, _) = playback(
        &app,
        "member-token-1",
        1,
        play_body(
            "p1-resumed",
            1,
            "start",
            media_identity("tt1234567", "movie", None),
            None,
            0,
            100_000,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    wait_calls(&addon.calls, 3).await;

    *addon.manifest.lock().unwrap() = json!({
        "id":"org.example.tracker",
        "name":"Tracker",
        "version":"3.0.0",
        "types":["movie"],
        "resources":[{"name":"player","types":["movie"],"idPrefixes":["tt"]}]
    });
    let (status, narrowed) = install(&app, "member-token-1", &addon.url, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{narrowed}");
    assert_eq!(narrowed["tracking"]["state"], "active");

    *addon.manifest.lock().unwrap() = json!({
        "id":"org.example.tracker",
        "name":"Tracker",
        "version":"4.0.0",
        "types":["movie"],
        "resources":["meta"]
    });
    let (status, removed) = install(&app, "member-token-1", &addon.url, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{removed}");
    assert_eq!(removed["tracking"]["tracking"], false);
    assert_eq!(removed["tracking"]["state"], Value::Null);
    let count: i64 = app
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM addon_tracking_consents WHERE addon_id=?1",
            [addon_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 0);
    *addon.manifest.lock().unwrap() = player_manifest(
        "org.example.tracker",
        "Tracker",
        &["movie"],
        &["tt"],
    );
    let (status, readded) = install(&app, "member-token-1", &addon.url, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{readded}");
    assert_eq!(readded["tracking"]["state"], "not_sharing");
}

#[tokio::test]
async fn kids_profiles_never_consent_install_or_dispatch() {
    let addon = fake_addon(player_manifest(
        "org.example.tracker",
        "Tracker",
        &["movie"],
        &["tt"],
    ))
    .await;
    let app = app();
    add_profile_session(&app, 1, 2, "profile-two-token");
    let (status, installed) = install(&app, "member-token-1", &addon.url, json!({"allow_tracking":true})).await;
    assert_eq!(status, StatusCode::OK, "{installed}");
    let addon_id = installed["id"].as_i64().unwrap();
    let (status, _) = request(
        &app,
        "profile-two-token",
        "PUT",
        &format!("/api/profiles/2/addons/{addon_id}/tracking-consent"),
        json!({"consented":true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    make_kids_unlocked(&app, 2);

    let listed = list(&app, "profile-two-token").await;
    assert_eq!(listed["items"][0]["tracking"]["state"], "kids_blocked");
    assert_eq!(listed["items"][0]["tracking"]["dispatch"], false);
    let (status, refused) = request(
        &app,
        "profile-two-token",
        "PUT",
        &format!("/api/profiles/2/addons/{addon_id}/tracking-consent"),
        json!({"consented":true}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    assert_eq!(refused["error_code"], "tracking_kids_blocked");
    let (status, _) = playback(
        &app,
        "profile-two-token",
        2,
        play_body(
            "kids-playback",
            1,
            "start",
            media_identity("tt1234567", "movie", None),
            None,
            0,
            100_000,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    app.addons.tracking_queue.drained().await;
    assert!(addon.calls.lock().unwrap().is_empty());

    let second = fake_addon(player_manifest(
        "org.example.second",
        "Second",
        &["movie"],
        &["tt"],
    ))
    .await;
    let (status, refused) = install(&app, "profile-two-token", &second.url, json!({"allow_tracking":true})).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    assert_eq!(refused["error_code"], "tracking_kids_blocked");
}

#[tokio::test]
async fn simkl_overlap_defaults_off_when_opted_in_dispatches_and_non_simkl_addons_stay_active() {
    let addon = fake_addon(player_manifest(
        "com.simkl.tracker",
        "Simkl tracker",
        &["movie"],
        &["tt"],
    ))
    .await;
    let app = app();
    {
        let db = app.db.lock().unwrap();
        db.execute(
            "INSERT INTO simkl_links(profile_id,account_id,revision,credential) VALUES(1,1,1,'fixture-credential') ON CONFLICT(profile_id) DO UPDATE SET credential='fixture-credential'",
            [],
        )
        .unwrap();
    }
    let (status, installed) = install(&app, "member-token-1", &addon.url, json!({"allow_tracking":true})).await;
    assert_eq!(status, StatusCode::OK, "{installed}");
    let addon_id = installed["id"].as_i64().unwrap();
    assert_eq!(installed["tracking"]["state"], "native_overlap_paused");
    assert_eq!(installed["tracking"]["overlap"]["linked"], true);
    assert_eq!(installed["tracking"]["overlap"]["provider"], "simkl");
    assert_eq!(installed["tracking"]["overlap"]["provider_name"], "Simkl");

    let (status, _) = playback(
        &app,
        "member-token-1",
        1,
        play_body(
            "overlap-blocked",
            1,
            "start",
            media_identity("tt1234567", "movie", None),
            None,
            0,
            100_000,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    app.addons.tracking_queue.drained().await;
    assert!(addon.calls.lock().unwrap().is_empty());

    let consent_path = format!("/api/profiles/1/addons/{addon_id}/tracking-consent");
    let (status, active) = request(
        &app,
        "member-token-1",
        "PUT",
        &consent_path,
        json!({"consented":true,"native_overlap_opt_in":true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{active}");
    assert_eq!(active["state"], "active");
    let (status, _) = playback(
        &app,
        "member-token-1",
        1,
        play_body(
            "overlap-active",
            1,
            "start",
            media_identity("tt1234567", "movie", None),
            None,
            0,
            100_000,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    wait_calls(&addon.calls, 1).await;

    let (status, paused) = request(
        &app,
        "member-token-1",
        "PUT",
        &consent_path,
        json!({"native_overlap_opt_in":false}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{paused}");
    assert_eq!(paused["state"], "native_overlap_paused");
    let (status, _) = playback(
        &app,
        "member-token-1",
        1,
        play_body(
            "overlap-paused-again",
            1,
            "start",
            media_identity("tt1234567", "movie", None),
            None,
            0,
            100_000,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    app.addons.tracking_queue.drained().await;
    assert_eq!(addon.calls.lock().unwrap().len(), 1);

    app.db
        .lock()
        .unwrap()
        .execute("UPDATE simkl_links SET credential=NULL WHERE profile_id=1", [])
        .unwrap();
    let listed = list(&app, "member-token-1").await;
    assert_eq!(listed["items"][0]["tracking"]["state"], "active");
    let (status, _) = playback(
        &app,
        "member-token-1",
        1,
        play_body(
            "overlap-unlinked",
            1,
            "start",
            media_identity("tt1234567", "movie", None),
            None,
            0,
            100_000,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    wait_calls(&addon.calls, 2).await;

    app.db
        .lock()
        .unwrap()
        .execute("UPDATE simkl_links SET credential='fixture-credential' WHERE profile_id=1", [])
        .unwrap();
    let other = fake_addon(json!({
        "id":"org.example.ordinary",
        "name":"Simkl Tracker By Name Only",
        "version":"1",
        "types":["movie"],
        "resources":[{"name":"player","types":["movie"],"idPrefixes":["tt"]}]
    }))
    .await;
    let (status, other_installed) = install(&app, "member-token-1", &other.url, json!({"allow_tracking":true})).await;
    assert_eq!(status, StatusCode::OK, "{other_installed}");
    assert_eq!(other_installed["tracking"]["state"], "active");

    app.db
        .lock()
        .unwrap()
        .execute("DELETE FROM addon_credentials_v2 WHERE addon_id=?1", [addon_id])
        .unwrap();
    app.db
        .lock()
        .unwrap()
        .execute("DELETE FROM addons WHERE id=?1", [addon_id])
        .unwrap();
    app.db
        .lock()
        .unwrap()
        .execute("UPDATE simkl_links SET credential='fixture-credential' WHERE profile_id=1", [])
        .unwrap();
    let (status, reinstalled) = install(
        &app,
        "member-token-1",
        &addon.url,
        json!({"allow_tracking":true,"overlap_opt_in":true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reinstalled}");
    assert_eq!(reinstalled["tracking"]["state"], "active");
}

#[tokio::test]
async fn rapid_seeks_on_one_attempt_coalesce_to_the_latest_position() {
    let addon = fake_addon(player_manifest(
        "org.example.tracker",
        "Tracker",
        &["movie"],
        &["tt"],
    ))
    .await;
    let app = app();
    let (status, installed) = install(&app, "member-token-1", &addon.url, json!({"allow_tracking":true})).await;
    assert_eq!(status, StatusCode::OK, "{installed}");
    let (status, _) = playback(
        &app,
        "member-token-1",
        1,
        play_body(
            "scrub",
            1,
            "start",
            media_identity("tt1234567", "movie", None),
            None,
            0,
            600_000,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    wait_calls(&addon.calls, 1).await;
    let held = app.addons.tracking_queue.hold_dispatch().await;
    for sequence in 2..=13 {
        let (status, _) = playback(
            &app,
            "member-token-1",
            1,
            play_body(
                "scrub",
                sequence,
                "pause",
                media_identity("tt1234567", "movie", None),
                None,
                (sequence - 1) * 1_000,
                600_000,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }
    assert_eq!(app.addons.tracking_queue.pending_len(1), 1);
    drop(held);
    wait_calls(&addon.calls, 2).await;
    assert_eq!(app.addons.tracking_queue.pending_len(1), 0);
    let calls = addon.calls.lock().unwrap().clone();
    let pauses: Vec<_> = calls
        .iter()
        .filter(|call| call.uri.contains("action=pause"))
        .collect();
    assert_eq!(pauses.len(), 1, "{calls:?}");
    assert_eq!(
        pauses[0].uri,
        "/player/movie/tt1234567/action=pause&currentTime=12000&duration=600000.json"
    );
}

#[tokio::test]
async fn bounded_per_profile_queue_drops_excess_events() {
    let addon = blocking_addon(player_manifest(
        "org.example.tracker",
        "Tracker",
        &["movie"],
        &["tt"],
    ))
    .await;
    let app = app();
    let (status, installed) = install(&app, "member-token-1", &addon.addon.url, json!({"allow_tracking":true})).await;
    assert_eq!(status, StatusCode::OK, "{installed}");
    let held = app.addons.tracking_queue.hold_dispatch().await;
    for index in 0..80u64 {
        let id = format!("tt{:07}", 1_000_000 + index);
        let (status, _) = playback(
            &app,
            "member-token-1",
            1,
            play_body(
                &format!("queue-{index}"),
                1,
                "start",
                media_identity(&id, "movie", None),
                None,
                0,
                100_000,
            ),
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


#[tokio::test]
async fn preview_engine_projection_profile_disable_and_uninstall_lifecycle() {
    let addon = fake_addon(json!({
        "id": "org.example.mixed",
        "name": "Mixed",
        "version": "1",
        "types": ["movie"],
        "resources": ["meta", "player"],
        "types": ["movie"]
    }))
    .await;
    let app = app();
    let (status, preview) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/addons/preview",
        json!({"manifest_url": addon.url}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["tracking"]["tracking"], true);
    assert_eq!(preview["tracking"]["consent_required"], true);
    assert_eq!(preview["tracking"]["can_install"], true);
    assert!(preview["tracking"]["scope_fingerprint"].as_str().is_some());
    assert!(preview["resources"].as_array().unwrap().contains(&json!("player")));
    assert_eq!(list(&app, "member-token-1").await["items"], json!([]));

    let (status, installed) = install(&app, "member-token-1", &addon.url, json!({"allow_tracking":true})).await;
    assert_eq!(status, StatusCode::OK, "{installed}");
    let addon_id = installed["id"].as_i64().unwrap();
    let connection = app
        .addons
        .clone()
        .for_account(1)
        .engine_connections(1)
        .unwrap()
        .into_iter()
        .find(|connection| connection.id == format!("addon:{addon_id}"))
        .unwrap();
    assert!(connection
        .capabilities
        .contains(&viptv_engine::capabilities::Capability::Tracking));

    let (status, disabled) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/addon-activation",
        json!({"connection_id":format!("addon:{addon_id}"),"enabled":false}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{disabled}");
    let listed = list(&app, "member-token-1").await;
    assert_eq!(listed["items"][0]["tracking"]["state"], "profile_disabled");
    let (status, _) = playback(
        &app,
        "member-token-1",
        1,
        play_body(
            "disabled",
            1,
            "start",
            media_identity("tt1234567", "movie", None),
            None,
            0,
            100_000,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    app.addons.tracking_queue.drained().await;
    assert!(addon.calls.lock().unwrap().is_empty());

    let (status, enabled) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/addon-activation",
        json!({"connection_id":format!("addon:{addon_id}"),"enabled":true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{enabled}");
    let listed = list(&app, "member-token-1").await;
    assert_eq!(listed["items"][0]["tracking"]["state"], "active");
    let (status, _) = playback(
        &app,
        "member-token-1",
        1,
        play_body(
            "enabled",
            1,
            "start",
            media_identity("tt1234567", "movie", None),
            None,
            0,
            100_000,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    wait_calls(&addon.calls, 1).await;

    let (status, deleted) = request(
        &app,
        "member-token-1",
        "DELETE",
        &format!("/api/addons/{addon_id}"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{deleted}");
    let count: i64 = app
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM addon_tracking_consents WHERE addon_id=?1",
            [addon_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 0);
    let (status, reinstalled) = install(&app, "member-token-1", &addon.url, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{reinstalled}");
    assert_eq!(reinstalled["tracking"]["consent"]["stored"], false);
    let reinstalled_id = reinstalled["id"].as_i64().unwrap();
    let (status, _) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/addon-activation",
        json!({"connection_id":format!("addon:{reinstalled_id}"),"enabled":true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let listed = list(&app, "member-token-1").await;
    assert_eq!(listed["items"][0]["tracking"]["state"], "not_sharing");
}
