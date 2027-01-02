use super::*;
use crate::{
    app_state::ResourceLease, auth, auth_integration_tests::fixture, test_support::request, App,
};
use axum::{extract::Path, http::StatusCode, response::IntoResponse, Json, Router};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

const NATIVE_PLATFORMS: [&str; 4] = ["android_tv", "android", "ios", "desktop"];
const GATEWAY_HEALTHY: usize = 0;
const FOREIGN_MEDIA_URL: usize = 1;
const SOURCE_CONNECTION_LIMIT: usize = 2;
const GATEWAY_SCOPES_MISSING: usize = 6;
const GATEWAY_CACHE_FULL: usize = 7;
const INPUT_CLEANUP_PENDING: usize = 16;
const NATIVE_MP4_WITHOUT_STEREO_AAC: usize = 20;
const MPEG_TS_RECEIVER_CAPABILITY: usize = 21;
const MPEG_TS_RECEIVER_VIDEO_ENCODE: usize = 22;
const SOURCE_WITHOUT_PICTURE: usize = 23;
const GATEWAY_KEY_REJECTED: usize = 24;
const GATEWAY_DOWN: usize = 25;
const MALFORMED_CAPABILITIES: usize = 26;
const MALFORMED_SESSION: usize = 27;
const VIDEO_ENCODERS_FULL: usize = 28;

struct Peer {
    frames: Arc<Mutex<Vec<String>>>,
    captions: Arc<Mutex<Vec<Value>>>,
    sync_records: Arc<Mutex<std::collections::HashMap<String,Value>>>,
    inputs: Arc<Mutex<Vec<Value>>>,
    outputs: Arc<Mutex<Vec<Value>>>,
    task: tokio::task::JoinHandle<()>,
    starts: Arc<Mutex<Vec<String>>>,
    stops: Arc<AtomicUsize>,
    events: Arc<Mutex<Vec<String>>>,
    capability_checks: Arc<AtomicUsize>,
    mode: Arc<AtomicUsize>,
    hold: Arc<tokio::sync::Notify>,
}
impl Peer {
    fn events(&self) -> Vec<String> {
        self.events.lock().unwrap().clone()
    }
}
impl Drop for Peer {
    fn drop(&mut self) {
        self.task.abort();
    }
}
fn lease() -> ResourceLease {
    ResourceLease {
        policy_revision: 0,
        principal: auth::Principal::Account {
            account_id: 1,
            role: "owner".into(),
            profile_id: Some(1),
            session_id: Some("s1".into()),
        },
        session_id: Some("s1".into()),
    }
}
fn source(app: &App) -> String {
    app.db.lock().unwrap().execute("INSERT OR IGNORE INTO addons(id,name,manifest_url,enabled,manifest,account_id) VALUES(1,'Fixture','https://addon.fixture.invalid/manifest.json',1,'{}',1)",[]).unwrap();
    crate::test_support::encrypt_fixture_sources(app);
    let scoped = app.clone().with_lease(lease());
    let (sources, _) = scoped.register(
        "addon:1",
        vec![json!({"url":"http://source.fixture.invalid/movie.mp4","name":"Fixture"})],
        "movie",
    );
    sources[0]["id"].as_str().unwrap().into()
}
fn body(source: &str, id: &str, platform: &str) -> Value {
    json!({"request_id":id,"stream_id":source,"client":{"platform":platform,"can_play_direct":true,"max_width":3840,"max_height":2160,"video_codecs":["h264"],"audio_codecs":["aac"]},"position":0})
}
#[tokio::test]
async fn timing_release_survives_fresh_grants_for_the_same_input() {
    let (app, _peer) = setup().await;
    source(&app);
    gateway(&app, "first", 0);
    let scoped = app.clone().with_lease(lease());
    let first = json!({"url":"https://source.fixture.invalid/first.mp4","name":"Same label"});
    let other = json!({"url":"https://source.fixture.invalid/other.mp4","name":"Same label"});
    let (cards, error) = scoped.register("addon:1", vec![first.clone(), first, other], "movie");
    assert!(error.is_none(), "{error:?}");
    assert_ne!(cards[0]["id"], cards[1]["id"]);
    assert_eq!(cards[0]["source_fingerprint"], cards[2]["source_fingerprint"]);

    let mut releases = Vec::new();
    for (index, card) in cards.iter().enumerate() {
        let platform = if index == 1 { "web" } else { "android" };
        let mut input = body(card["id"].as_str().unwrap(), &format!("timing-release-{index}"), platform);
        input["position"] = json!(index as f64 * 24.5);
        input["prepare"] = json!(index == 1);
        input["force_gateway"] = json!(index == 1);
        let (status, admitted) = request(&app, "member-token-1", "POST", "/api/playback", input).await;
        let id = admitted["id"].as_str().unwrap();
        if index == 1 {
            assert_eq!(status, StatusCode::CREATED, "{admitted}");
            assert!(admitted["delivery"].is_null());
            assert_eq!(promote(&app, id, Value::Null).await.0, StatusCode::ACCEPTED);
        } else {
            assert_eq!(status, StatusCode::ACCEPTED, "{admitted}");
        }
        let ready = settled(&app, id).await;
        assert_eq!(ready["status"], "ready", "{ready}");
        assert_eq!(ready["delivery"]["kind"], if index == 1 { "gateway" } else { "direct" });
        let release = ready["delivery"]["timing_release"].as_str().expect("ready input has release evidence");
        assert_eq!(release.len(), 64);
        assert!(release.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)));
        releases.push(release.to_owned());
    }
    assert_eq!(releases[0], releases[1]);
    assert_ne!(releases[0], releases[2]);
}

#[tokio::test]
async fn timing_release_separates_profiles_suppliers_and_credentials() {
    let (app, _peer) = setup().await;
    source(&app);
    gateway(&app, "first", 0);
    app.db.lock().unwrap().execute_batch(
        "INSERT INTO profiles(id,name,avatar_seed,presentation_complete) VALUES(2,'Other','two',1);
         INSERT INTO profile_owners VALUES(2,1,0);
         INSERT INTO auth_profiles VALUES(1,2);
         INSERT INTO addons(id,name,manifest_url,enabled,manifest,account_id)
             VALUES(2,'Other','https://second.fixture.invalid/manifest.json',1,'{}',1);",
    ).unwrap();
    crate::test_support::encrypt_fixture_sources(&app);
    let mut releases = std::collections::HashSet::new();
    for (index, (profile, supplier, authorization)) in [
        (1, "addon:1", "Bearer a"),
        (1, "addon:1", "Bearer b"),
        (1, "addon:2", "Bearer a"),
        (2, "addon:1", "Bearer a"),
    ].into_iter().enumerate() {
        app.db.lock().unwrap().execute(
            "UPDATE auth_sessions SET profile_id=?1 WHERE id='s1'",
            [profile],
        ).unwrap();
        let mut scope = lease();
        let auth::Principal::Account { profile_id, .. } = &mut scope.principal;
        *profile_id = Some(profile);
        let (cards, error) = app.clone().with_lease(scope).register(supplier, vec![json!({
            "url":"https://source.fixture.invalid/same.mp4",
            "name":"Same label",
            "behaviorHints":{"proxyHeaders":{"request":{"Authorization":authorization}}}
        })], "movie");
        assert!(error.is_none(), "{error:?}");
        let source = cards[0]["id"].as_str().unwrap();
        let (status, admitted) = request(
            &app, "member-token-1", "POST", "/api/playback",
            body(source, &format!("timing-scope-{index}"), "roku"),
        ).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{admitted}");
        let id = admitted["id"].as_str().unwrap();
        let ready = settled(&app, id).await;
        assert_eq!(ready["delivery"]["kind"], "gateway", "{ready}");
        let release = ready["delivery"]["timing_release"].as_str().unwrap();
        assert!(releases.insert(release.to_owned()), "{profile} {supplier}: reused release");
        let (status, renewed) = heartbeat(&app, id).await;
        assert_eq!(status, StatusCode::OK, "{renewed}");
        assert_eq!(renewed["delivery"]["timing_release"], release);
    }
}

#[tokio::test]
async fn timing_release_omits_unproven_inputs_and_unkeyed_playback() {
    let (mut app, _peer) = setup().await;
    let direct = source(&app);
    gateway(&app, "first", 0);
    let (cards, error) = app.clone().with_lease(lease()).register("addon:1", vec![
        json!({"url":"https://source.fixture.invalid/resolve/item","name":"Resolver"}),
        json!({"infoHash":"1".repeat(40),"name":"Unknown torrent file"}),
        json!({"infoHash":"1".repeat(40),"fileIdx":0,"name":"First file"}),
        json!({"infoHash":"1".repeat(40),"fileIdx":1,"name":"Second file"}),
    ], "movie");
    assert!(error.is_none(), "{error:?}");
    let mut proven = Vec::new();
    for (index, card) in cards.iter().enumerate() {
        let input = body(card["id"].as_str().unwrap(), &format!("timing-evidence-{index}"), "roku");
        let (status, admitted) = request(&app, "member-token-1", "POST", "/api/playback", input).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{admitted}");
        let ready = settled(&app, admitted["id"].as_str().unwrap()).await;
        assert_eq!(ready["status"], "ready", "{ready}");
        if index < 2 {
            assert!(ready["delivery"].get("timing_release").is_none(), "{ready}");
        } else {
            proven.push(ready["delivery"]["timing_release"].as_str().unwrap().to_owned());
        }
    }
    assert_ne!(proven[0], proven[1]);

    app.secret_vault = None;
    let input = body(&direct, "timing-unkeyed", "android");
    let (status, admitted) = request(&app, "member-token-1", "POST", "/api/playback", input).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{admitted}");
    let ready = settled(&app, admitted["id"].as_str().unwrap()).await;
    assert_eq!(ready["delivery"]["kind"], "direct", "{ready}");
    assert!(ready["delivery"].get("timing_release").is_none(), "{ready}");
}

#[tokio::test]
async fn timing_release_follows_the_resolved_direct_input() {
    let (mut app, _peer) = setup().await;
    let source = source(&app);
    let mut releases = Vec::new();
    for (index, target) in [
        "https://source.fixture.invalid/first.mp4",
        "https://source.fixture.invalid/second.mp4",
    ].into_iter().enumerate() {
        app.direct_probe = Arc::new(crate::gateway::direct_probe::Probe::fixture_with_mapping(
            Default::default(),
            [("http://source.fixture.invalid/movie.mp4".into(), target.into())].into(),
        ));
        let input = body(&source, &format!("timing-redirect-{index}"), "android");
        let (status, admitted) = request(&app, "member-token-1", "POST", "/api/playback", input).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{admitted}");
        let ready = settled(&app, admitted["id"].as_str().unwrap()).await;
        assert_eq!(ready["delivery"]["url"], target, "{ready}");
        releases.push(ready["delivery"]["timing_release"].as_str().unwrap().to_owned());
    }
    assert_ne!(releases[0], releases[1]);
}

#[tokio::test]
async fn desktop_playback_keeps_codec_and_display_adaptation_local() {
    for audio in ["dts", "flac", "truehd"] {
        let (app, peer) = setup().await;
        gateway(&app, "first", 1);
        let source = source(&app);
        {
            let mut streams = app.streams.lock().unwrap();
            let source = streams.get_mut(&source).unwrap();
            source.required_audio_index = Some(1);
            source.media_facts = crate::app_state::StreamMediaFacts {
                video_codec: Some("hevc".into()),
                video_ten_bit: true,
                dv_only: true,
                audio_codecs: vec![audio.into()],
                container: Some("mkv".into()),
                height: Some(4320),
                hdr_formats: vec!["hdr10".into()],
            };
        }
        let mut input = body(&source, "desktop-local-codecs", "desktop");
        input["client"]["supports_required_audio_index"] = json!(true);
        input["client"]["hdr_mode"] = json!("off");
        input["position"] = json!(31.5);
        let (status, start) = request(&app, "member-token-1", "POST", "/api/playback", input).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{start}");
        let ready = settled(&app, start["id"].as_str().unwrap()).await;
        assert_eq!(ready["status"], "ready", "{ready}");
        assert_eq!(ready["delivery"]["kind"], "direct", "{audio}: {ready}");
        assert_eq!(ready["delivery"]["position"], 31.5);
        assert_eq!(ready["delivery"]["required_audio_index"], 1);
        assert!(peer.events().is_empty());
        assert!(peer.inputs.lock().unwrap().is_empty());
    }
}
#[tokio::test]
async fn native_conflicting_server_work_is_rejected_before_preparation() {
    for platform in NATIVE_PLATFORMS {
        for endpoint in ["/api/playback", "/api/playback-decoder-start"] {
            for (field, value) in [
                ("force_gateway", json!(true)),
                ("conversion", json!("audio")),
                ("conversion", json!("video")),
                ("conversion", json!("audio_video")),
                ("audio_track", json!(2)),
                ("subtitle_track", json!(3)),
            ] {
                let (app, peer) = setup().await;
                gateway(&app, "first", 1);
                let source = source(&app);
                let mut input = body(&source, "native-conflict", platform);
                input[field] = value;
                let (status, error) = request(&app, "member-token-1", "POST", endpoint, input).await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{endpoint} {field}: {error}");
                assert_eq!(error["error_code"], "invalid_playback_request");
                assert!(peer.events().is_empty());
                assert_eq!(peer.capability_checks.load(Ordering::SeqCst), 0);
                assert_eq!(app.direct_probe.resolves.load(Ordering::SeqCst), 0);
            }
        }
    }
}
#[tokio::test]
async fn native_unavailable_sources_never_allocate_gateway_on_start_or_promotion() {
    for platform in NATIVE_PLATFORMS {
        for prepare in [false, true] {
            let (mut app, peer) = setup().await;
            gateway(&app, "first", 1);
            app.direct_probe = Arc::new(crate::gateway::direct_probe::Probe::default());
            let source = source(&app);
            app.streams.lock().unwrap().get_mut(&source).unwrap().url = "https://127.0.0.1/private.mp4".into();
            let mut input = body(&source, "native-unavailable", platform);
            input["prepare"] = json!(prepare);
            let (status, start) = request(&app, "member-token-1", "POST", "/api/playback", input).await;
            assert_eq!(status, if prepare { StatusCode::CREATED } else { StatusCode::ACCEPTED }, "{start}");
            let id = start["id"].as_str().unwrap();
            if prepare {
                assert_eq!(start["plan"]["kind"], "direct");
                assert!(peer.events().is_empty());
                let (status, promoted) = promote(&app, id, Value::Null).await;
                assert_eq!(status, StatusCode::ACCEPTED, "{promoted}");
            }
            let failed = settled(&app, id).await;
            assert_eq!(failed["status"], "failed", "{failed}");
            assert_eq!(failed["error_code"], "delivery_unsupported", "{failed}");
            assert!(failed["delivery"].is_null());
            assert_eq!(peer.capability_checks.load(Ordering::SeqCst), 0);
            assert!(peer.events().is_empty());
            assert!(peer.inputs.lock().unwrap().is_empty());
        }
    }
}
#[tokio::test]
async fn native_admission_requires_local_delivery_or_negotiated_torrent() {
    for platform in NATIVE_PLATFORMS {
        for (scenario, expected) in [
            ("no-direct", "delivery_unsupported"),
            ("required-audio", "delivery_unsupported"),
            ("torrent", "source_format_unsupported"),
        ] {
            let (app, peer) = setup().await;
            gateway(&app, "first", 1);
            let source = source(&app);
            app.streams.lock().unwrap().get_mut(&source).unwrap().url = "https://source.fixture.invalid/movie.mp4".into();
            let mut input = body(&source, "native-local-required", platform);
            input["prepare"] = json!(true);
            match scenario {
                "no-direct" => input["client"]["can_play_direct"] = json!(false),
                "required-audio" => app.streams.lock().unwrap().get_mut(&source).unwrap().required_audio_index = Some(1),
                "torrent" => {
                    let mut streams = app.streams.lock().unwrap();
                    let source = streams.get_mut(&source).unwrap();
                    source.url = "magnet:?xt=urn:btih:1111111111111111111111111111111111111111".into();
                    source.info_hash = Some("1".repeat(40));
                    source.requires_torrent_gateway = true;
                }
                _ => unreachable!(),
            }
            let (status, error) = request(&app, "member-token-1", "POST", "/api/playback", input).await;
            assert_eq!(status, StatusCode::NOT_ACCEPTABLE, "{scenario}: {error}");
            assert_eq!(error["error_code"], expected);
            assert_eq!(peer.capability_checks.load(Ordering::SeqCst), 0);
            assert!(peer.events().is_empty());
            assert_eq!(app.direct_probe.resolves.load(Ordering::SeqCst), 0);
        }
    }
}

#[tokio::test]
async fn desktop_direct_tracks_are_available_for_local_discovery_only_during_the_lease() {
    let (app, peer) = setup().await;
    gateway(&app, "first", 1);
    let source = live_source_fixture(&app).await;
    let mut input = body(&source, "desktop-direct-live-tracks", "desktop");
    input["prepare"] = json!(true);
    let token = "member-token-1";
    let (status, start) = request(&app, token, "POST", "/api/playback", input).await;
    assert_eq!(status, StatusCode::CREATED, "{start}");
    assert_eq!(start["plan"]["kind"], "direct");
    assert_eq!(start["actions"]["tracks"], false);
    let id = start["id"].as_str().unwrap();
    let path = format!("/api/playback/{id}");
    assert_eq!(promote(&app, id, Value::Null).await.0, StatusCode::ACCEPTED);
    let ready = settled(&app, id).await;
    assert_eq!(ready["delivery"]["kind"], "direct", "{ready}");
    assert_eq!(ready["actions"]["tracks"], true);
    assert_eq!(ready["actions"]["subtitle_style"], false);
    assert!(ready["delivery"].get("audio_tracks").is_none());
    assert!(ready["delivery"].get("subtitle_tracks").is_none());

    let heartbeat = format!("{path}/heartbeat");
    let (status, renewed) = request(&app, token, "POST", &heartbeat, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{renewed}");
    assert_eq!(renewed["actions"]["tracks"], true);
    let (status, _) = request(&app, "member-token-2", "GET", &path, Value::Null).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(request(&app, token, "DELETE", &path, Value::Null).await.0, StatusCode::OK);
    let (_, released) = request(&app, token, "GET", &path, Value::Null).await;
    assert_eq!(released["actions"]["tracks"], false);
    assert!(peer.events().is_empty());
}

#[tokio::test]
async fn network_tvs_inspect_audio_even_with_compatible_release_hints() {
    for (platform, audio, modern) in [
        ("webos", vec![], false),
        ("tizen", vec!["aac", "dts"], true),
        ("webos", vec!["dts", "aac"], true),
        ("vizio", vec!["aac"], true),
    ] {
        let (app, peer) = setup().await;
        gateway(&app, "first", 1);
        let source = source(&app);
        {
            let mut streams = app.streams.lock().unwrap();
            let source = streams.get_mut(&source).unwrap();
            source.url = "https://source.fixture.invalid/movie.mp4".into();
            source.media_facts = crate::app_state::StreamMediaFacts {
                video_codec: Some("h264".into()),
                audio_codecs: audio.into_iter().map(str::to_owned).collect(),
                container: Some("mp4".into()),
                height: Some(1080),
                ..Default::default()
            };
        }
        let mut start = body(&source, "network-tv-audio", platform);
        if modern {
            start["client"]["containers"] = json!(["hls_fmp4", "mp4"]);
            start["client"]["video"] = json!([{"codec":"h264","max_height":1080,"max_level":41}]);
        }
        let (status, start) = request(&app, "member-token-1", "POST", "/api/playback", start).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{platform}: {start}");
        let ready = settled(&app, start["id"].as_str().unwrap()).await;
        assert_eq!(ready["delivery"]["kind"], "gateway", "{platform}: {ready}");
        assert_eq!(peer.outputs.lock().unwrap()[0]["audio_policy"], "stereo_aac", "{platform}");
    }
}

#[tokio::test]
async fn tv_decoder_envelope_is_independent_of_hls_transport() {
    for (mode, platform, mp4) in [
        (MPEG_TS_RECEIVER_CAPABILITY, "tizen", false),
        (MPEG_TS_RECEIVER_CAPABILITY, "webos", true),
        (9, "webos", true),
    ] {
        let (app, peer) = setup().await;
        gateway(&app, "first", 1);
        peer.mode.store(mode, Ordering::SeqCst);
        let source = source(&app);
        let mut input = body(&source, "tv-decoder-envelope", platform);
        if mp4 {
            input["client"]["containers"] = json!(["mp4"]);
            input["client"]["video"] = json!([{"codec":"h264","max_height":720,"max_level":41}]);
        }
        let (status, start) = request(&app, "member-token-1", "POST", "/api/playback", input).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{start}");
        let ready = settled(&app, start["id"].as_str().unwrap()).await;
        assert_eq!(ready["delivery"]["kind"], "gateway", "{ready}");
        let outputs = peer.outputs.lock().unwrap();
        let output = &outputs[0];
        if mode == MPEG_TS_RECEIVER_CAPABILITY {
            assert_eq!(output["receiver"]["hls_ts_only"], true);
            assert_eq!(output["receiver"]["video"][0]["max_level"], 41);
            assert_eq!(output["receiver"]["video"][0]["max_height"], if mp4 { 720 } else { 1080 });
            assert_eq!(output["conversion"], "auto");
            assert_eq!(ready["delivery"]["format"], if mp4 { "mp4" } else { "hls" });
        } else {
            assert!(output.get("receiver").is_none(), "{output}");
            assert_eq!(output["conversion"], "video");
            assert_eq!(output["max_height"], 720);
            assert_eq!(ready["delivery"]["format"], "hls");
        }
        assert_eq!(output["audio_policy"], "stereo_aac");
    }
}

#[tokio::test]
async fn tv_rejects_h264_encode_above_its_decoder_level() {
    for (mode, conversion, accepted, starts_gateway) in [
        (9, "auto", false, false),
        (MPEG_TS_RECEIVER_CAPABILITY, "video", false, false),
        (MPEG_TS_RECEIVER_CAPABILITY, "auto", true, true),
        (MPEG_TS_RECEIVER_VIDEO_ENCODE, "auto", false, true),
    ] {
        let (app, peer) = setup().await;
        gateway(&app, "first", 1);
        peer.mode.store(mode, Ordering::SeqCst);
        let source = source(&app);
        let mut input = body(&source, "tv-lower-avc-level", "webos");
        input["client"]["containers"] = json!(["hls_ts"]);
        input["client"]["video"] = json!([{"codec":"h264","max_height":720,"max_level":31}]);
        input["conversion"] = json!(conversion);
        let (status, start) = request(&app, "member-token-1", "POST", "/api/playback", input).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{start}");
        let ready = settled(&app, start["id"].as_str().unwrap()).await;
        if accepted {
            assert_eq!(ready["delivery"]["video_mode"], "copy", "{ready}");
        } else {
            assert_eq!(ready["error_code"], "delivery_unsupported", "{ready}");
            assert!(ready["delivery"].is_null(), "{ready}");
        }
        {
            let outputs = peer.outputs.lock().unwrap();
            assert_eq!(!outputs.is_empty(), starts_gateway);
            if starts_gateway {
                assert_eq!(outputs[0]["receiver"]["video"][0]["max_level"], 31);
            }
        }
        if mode == MPEG_TS_RECEIVER_VIDEO_ENCODE {
            peer.mode.store(MPEG_TS_RECEIVER_CAPABILITY, Ordering::SeqCst);
            let retry = body(&source, "tv-reject-retry", "webos");
            let (status, retry) = request(&app, "member-token-1", "POST", "/api/playback", retry).await;
            assert_eq!(status, StatusCode::ACCEPTED, "{retry}");
            let retry_id = retry["id"].as_str().unwrap();
            assert_eq!(settled(&app, retry_id).await["status"], "ready");
            let (status, _) = request(
                &app, "member-token-1", "DELETE", &format!("/api/playback/{retry_id}"), Value::Null,
            ).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(peer.events(), ["create:viewer_1", "delete:viewer_1", "create:viewer_2", "delete:viewer_2"]);
        }
    }
}

#[tokio::test]
async fn legacy_android_tv_identity_preserves_replay_scope_without_gateway_inspection() {
    use axum::{
        body::{to_bytes, Body},
        http::Request,
    };
    use tower::ServiceExt;

    async fn submit(app: &App, identity: &str, input: Value) -> (StatusCode, Value) {
        let response = crate::router(app.clone()).oneshot(
            Request::post("/api/playback")
                .header("authorization", "Bearer member-token-1")
                .header("content-type", "application/json")
                .header("x-viptv-client", identity)
                .body(Body::from(input.to_string()))
                .unwrap(),
        ).await.unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 16384).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    let (app, peer) = setup().await;
    gateway(&app, "first", 1);
    peer.mode.store(MPEG_TS_RECEIVER_CAPABILITY, Ordering::SeqCst);
    let source = source(&app);
    for (index, (identity, purpose, expected)) in [
        ("android-tv/0.1.2589+b006f28", "playback", "direct"),
        ("android-phone/1.0", "playback", "direct"),
        ("android-tv/", "playback", "direct"),
        ("android-tv/1.0", "download", "direct"),
    ].into_iter().enumerate() {
        let mut input = body(&source, &format!("legacy-android-{index}"), "android");
        input["purpose"] = json!(purpose);
        let (status, response) = submit(&app, identity, input.clone()).await;
        let ready = if purpose == "download" {
            assert_eq!(status, StatusCode::OK, "{response}");
            response
        } else {
            assert_eq!(status, StatusCode::ACCEPTED, "{response}");
            let id = response["id"].as_str().unwrap();
            let ready = settled(&app, id).await;
            if index == 0 {
                let (status, replay) = submit(&app, identity, input.clone()).await;
                assert_eq!(status, StatusCode::OK, "{replay}");
                assert_eq!(replay["id"], id);
                let (status, conflict) = submit(&app, "android-phone/1.0", input).await;
                assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
                assert_eq!(conflict["error_code"], "playback_conflict");
            }
            ready
        };
        assert_eq!(ready["delivery"]["kind"], expected, "{identity}, {purpose}: {ready}");
    }
    assert_eq!(peer.capability_checks.load(Ordering::SeqCst), 0);
    assert!(peer.events().is_empty());
}

#[tokio::test]
async fn roku_release_hints_never_authorize_uninspected_direct_audio() {
    for audio in [vec![], vec!["aac", "dts"], vec!["dts", "aac"], vec!["eac3"]] {
        for modern in [false, true] {
            let (app, peer) = setup().await;
            gateway(&app, "first", 1);
            let source = source(&app);
            {
                let mut streams = app.streams.lock().unwrap();
                let source = streams.get_mut(&source).unwrap();
                source.url = "https://source.fixture.invalid/clean.mp4".into();
                source.media_facts = crate::app_state::StreamMediaFacts {
                    video_codec: Some("h264".into()),
                    audio_codecs: audio.iter().map(|codec| (*codec).into()).collect(),
                    container: Some("mp4".into()),
                    height: Some(1080),
                    ..Default::default()
                };
            }
            let mut input = body(&source, "roku-inspected-audio", "roku");
            input["client"]["audio_codecs"] = json!(["aac", "eac3"]);
            if modern {
                input["client"]["containers"] = json!(["hls_fmp4", "mp4"]);
                input["client"]["video"] = json!([{"codec":"h264","max_height":1080,"max_level":41}]);
            }
            let (status, start) = request(&app, "member-token-1", "POST", "/api/playback", input).await;
            assert_eq!(status, StatusCode::ACCEPTED, "{start}");
            let ready = settled(&app, start["id"].as_str().unwrap()).await;
            assert_eq!(ready["delivery"]["kind"], "gateway", "{audio:?} {modern}: {ready}");
            assert_eq!(peer.outputs.lock().unwrap()[0]["audio_policy"], "stereo_aac");
            assert_eq!(app.direct_probe.resolves.load(Ordering::SeqCst), 0);
        }
    }
}
#[tokio::test]
async fn tv_audio_recovery_preserves_track_selection_and_clock_across_gateway_versions() {
    for (platform, mode, conversion, expected) in [
        ("roku", NATIVE_MP4_WITHOUT_STEREO_AAC, "auto", Some("audio")),
        ("tizen", NATIVE_MP4_WITHOUT_STEREO_AAC, "audio", None),
        ("webos", NATIVE_MP4_WITHOUT_STEREO_AAC, "video", Some("audio_video")),
        ("vizio", NATIVE_MP4_WITHOUT_STEREO_AAC, "audio_video", Some("audio_video")),
        ("webos", 0, "audio", Some("audio")),
        ("webos", MPEG_TS_RECEIVER_VIDEO_ENCODE, "audio", None),
        ("roku", MPEG_TS_RECEIVER_CAPABILITY, "audio", Some("audio")),
        ("roku", 0, "audio_video", Some("audio_video")),
    ] {
        let (app, peer) = setup().await;
        gateway(&app, "first", 1);
        peer.mode.store(mode, Ordering::SeqCst);
        let source = source(&app);
        app.streams.lock().unwrap().get_mut(&source).unwrap().url = "https://source.fixture.invalid/movie.mp4".into();
        let mut input = body(&source, "tv-audio-recovery", platform);
        input["conversion"] = json!(conversion);
        if mode != MPEG_TS_RECEIVER_CAPABILITY {
            input["client"]["containers"] = json!(["hls_fmp4", "mp4"]);
            input["client"]["video"] = json!([{"codec":"h264","max_height":1080}]);
        }
        input["client"]["audio_codecs"] = json!(["aac", "ac3", "eac3"]);
        input["audio_track"] = json!(3);
        input["subtitle_track"] = json!(5);
        input["audio_language"] = json!("fr");
        input["position"] = json!(84.5);
        let (status, start) = request(&app, "member-token-1", "POST", "/api/playback", input).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{start}");
        let ready = settled(&app, start["id"].as_str().unwrap()).await;
        let Some(expected) = expected else {
            assert_eq!(ready["error_code"], "delivery_unsupported", "{ready}");
            assert!(ready["delivery"].is_null(), "{ready}");
            assert_eq!(peer.outputs.lock().unwrap().len(),
                usize::from(mode == MPEG_TS_RECEIVER_VIDEO_ENCODE));
            continue;
        };
        assert_eq!(ready["status"], "ready", "{ready}");
        assert_eq!(ready["delivery"]["timeline_offset_seconds"], 84.5);
        if conversion == "audio" {
            assert_eq!(ready["delivery"]["video_mode"], "copy");
            assert_eq!(ready["delivery"]["audio_mode"], "encode");
        }
        let outputs = peer.outputs.lock().unwrap();
        let output = &outputs[0];
        assert_eq!(output["protocol"], "hls");
        assert_eq!(output["conversion"], expected, "{conversion}: {output}");
        assert_eq!(output["audio_track"], 3);
        assert_eq!(output["subtitle_track"], 5);
        assert_eq!(output["audio_language"], "fr");
        if mode == NATIVE_MP4_WITHOUT_STEREO_AAC {
            assert_eq!(output["audio_codecs"], json!(["aac"]));
            assert!(output.get("audio_policy").is_none());
        } else {
            assert_eq!(output["audio_codecs"], json!(["aac", "ac3", "eac3"]));
            assert_eq!(output["audio_policy"], "stereo_aac");
        }
        if mode == MPEG_TS_RECEIVER_CAPABILITY {
            assert_eq!(output["receiver"]["hls_ts_only"], true);
        }
    }
}

#[tokio::test]
async fn a_source_without_a_picture_starts_and_can_have_its_sound_converted() {
    for (platform, conversion, audio_mode) in [
        ("web", "auto", "copy"),
        ("webos", "auto", "copy"),
        ("webos", "audio", "encode"),
    ] {
        let (app, peer) = setup().await;
        gateway(&app, "first", 1);
        peer.mode.store(SOURCE_WITHOUT_PICTURE, Ordering::SeqCst);
        let source = source(&app);
        let mut input = body(&source, "no-picture", platform);
        input["conversion"] = json!(conversion);
        if platform == "webos" {
            input["client"]["containers"] = json!(["hls_fmp4", "mp4"]);
            input["client"]["video"] = json!([{"codec":"h264","max_height":1080}]);
            input["client"]["audio_codecs"] = json!(["aac"]);
        }
        let (status, start) = request(&app, "member-token-1", "POST", "/api/playback", input).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{start}");
        let ready = settled(&app, start["id"].as_str().unwrap()).await;
        assert_eq!(ready["status"], "ready", "{platform} {conversion}: {ready}");
        assert_eq!(ready["delivery"]["format"], "hls");
        assert_eq!(ready["delivery"]["video_mode"], "none");
        assert_eq!(ready["delivery"]["audio_mode"], audio_mode);
    }
}

#[test]
fn a_gateway_answer_has_a_picture_or_sound_and_an_original_file_has_its_picture() {
    for (format, video_mode, audio_mode, accepted) in [
        ("hls", "none", "copy", true),
        ("hls", "none", "encode", true),
        ("hls", "copy", "none", true),
        ("hls", "none", "none", false),
        ("mp4", "copy", "none", true),
        ("mp4", "none", "copy", false),
    ] {
        let mut answer = remote("viewer_fixture");
        answer["playback"]["format"] = json!(format);
        answer["playback"]["mode"] = json!("direct");
        answer["playback"]["video_mode"] = json!(video_mode);
        answer["playback"]["audio_mode"] = json!(audio_mode);
        let delivery = protocol::Session::parse(answer)
            .unwrap()
            .delivery_for("https://gateway.fixture.invalid", true);
        match delivery {
            Ok(delivery) => {
                assert!(accepted, "{format} {video_mode} {audio_mode}");
                assert_eq!(delivery.unwrap()["video_mode"], video_mode);
            }
            Err(error) => {
                assert!(!accepted, "{format} {video_mode} {audio_mode}: {error}");
                assert_eq!(error, "gateway_protocol_invalid");
            }
        }
    }
}

#[tokio::test]
async fn roku_inspects_headerless_vod_without_using_card_container_hints() {
    let (app, peer) = setup().await;
    gateway(&app, "first", 1);
    peer.mode.store(9, Ordering::SeqCst);
    for (index, url, header, card_container, protocol, format) in [
        (0, "https://source.fixture.invalid/movie", None, "mkv", "native_mp4", "mp4"),
        (1, "https://source.fixture.invalid/movie.mp4", Some("Bearer fixture"), "mp4", "hls", "hls"),
        (2, "https://source.fixture.invalid/movie.M3U8?query=fixture", None, "mp4", "hls", "hls"),
    ] {
        let source = source(&app);
        {
            let mut streams = app.streams.lock().unwrap();
            let stream = streams.get_mut(&source).unwrap();
            stream.url = url.into();
            stream.media_facts.container = Some(card_container.into());
            if let Some(header) = header {
                stream.headers.insert("authorization".into(), header.into());
            }
        }
        let mut input = body(&source, &format!("roku-inspect-container-{index}"), "roku");
        input["client"]["containers"] = json!(["hls_fmp4", "mp4"]);
        input["client"]["video"] = json!([{"codec":"h264","max_height":1080,"max_level":41}]);
        let (status, start) = request(&app, "member-token-1", "POST", "/api/playback", input).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{start}");
        let ready = settled(&app, start["id"].as_str().unwrap()).await;
        assert_eq!(ready["delivery"]["kind"], "gateway", "{ready}");
        assert_eq!(ready["delivery"]["format"], format, "{url}: {ready}");
        assert_eq!(peer.outputs.lock().unwrap()[index]["protocol"], protocol);
        assert_eq!(peer.inputs.lock().unwrap()[index]["headers"]["authorization"], json!(header));
        assert!(ready["delivery"].get("headers").is_none());
    }
    assert_eq!(app.direct_probe.resolves.load(Ordering::SeqCst), 0);
}

async fn live_source_fixture(app: &App) -> String {
    {
        let db = app.db.lock().unwrap();
        db.execute("INSERT INTO providers(id,name,url,username,password,enabled) VALUES(1,'Fixture','http://fixture.invalid','user','password',1)", []).unwrap();
        db.execute("INSERT INTO provider_ownership VALUES(1,1)", [])
            .unwrap();
        db.execute("INSERT INTO provider_live(id,provider_id,stream_id,name,logo) VALUES('iptv:1:7',1,'7','Selected channel','https://logo.fixture.invalid/7.png')", []).unwrap();
    }
    crate::test_support::encrypt_fixture_sources(app);
    let (status, response) = request(
        app,
        "member-token-1",
        "POST",
        "/api/iptv/live/iptv:1:7/source",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    response["source"]["id"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn ready_live_admission_records_exact_profile_history_once_for_both_deliveries() {
    for (platform, delivery) in [("android", "direct"), ("roku", "gateway")] {
        let (app, _peer) = setup().await;
        if delivery == "gateway" {
            gateway(&app, "first", 1);
        }
        let source = live_source_fixture(&app).await;
        let input = body(&source, "live-history", platform);
        let (status, start) = request(
            &app,
            "member-token-1",
            "POST",
            "/api/playback",
            input.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{start}");
        let id = start["id"].as_str().unwrap();
        let ready = settled(&app, id).await;
        assert_eq!(ready["status"], "ready");
        assert_eq!(ready["delivery"]["kind"], delivery);
        assert!(ready["delivery"].get("timing_release").is_none(), "{ready}");
        let saved = || {
            app.db
                .lock()
                .unwrap()
                .query_row(
                    "SELECT profile_id,id,name,poster,position,duration,updated_at FROM progress",
                    [],
                    |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, String>(3)?,
                            row.get::<_, f64>(4)?,
                            row.get::<_, f64>(5)?,
                            row.get::<_, i64>(6)?,
                        ))
                    },
                )
                .unwrap()
        };
        let first = saved();
        assert_eq!(
            (
                first.0,
                first.1.as_str(),
                first.2.as_str(),
                first.4,
                first.5
            ),
            (1, "iptv:1:7", "Selected channel", 0.0, 0.0)
        );
        assert!(first.3.ends_with("/7.png"));
        request(&app, "member-token-1", "POST", "/api/playback", input).await;
        request(
            &app,
            "member-token-1",
            "POST",
            &format!("/api/playback/{id}/heartbeat"),
            Value::Null,
        )
        .await;
        assert_eq!(saved(), first);
        let (status, recent) = request(
            &app,
            "member-token-1",
            "GET",
            "/api/iptv/live/channels?collection=recent",
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{recent}");
        assert_eq!(recent["items"][0]["id"], "iptv:1:7");
        request(
            &app,
            "member-token-1",
            "DELETE",
            &format!("/api/playback/{id}"),
            Value::Null,
        )
        .await;
        app.db
            .lock()
            .unwrap()
            .execute(
                "UPDATE progress SET position=12,duration=45,context='{\"fixture\":true}'",
                [],
            )
            .unwrap();
        let (_, start) = request(
            &app,
            "member-token-1",
            "POST",
            "/api/playback",
            body(&source, "second-live", platform),
        )
        .await;
        assert_eq!(
            settled(&app, start["id"].as_str().unwrap()).await["status"],
            "ready"
        );
        let second = saved();
        assert_eq!((second.4, second.5), (12.0, 45.0));
        assert!(second.6 > first.6);
        let db = app.db.lock().unwrap();
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM progress", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            db.query_row("SELECT context FROM progress", [], |r| r
                .get::<_, String>(0))
                .unwrap(),
            "{\"fixture\":true}"
        );
    }
}

#[tokio::test]
async fn live_admission_keeps_native_playback_direct_without_probing_upstream() {
    for (platform, force_gateway, expected_kind) in [
        ("android", false, "direct"),
        ("desktop", false, "direct"),
        ("web", true, "gateway"),
        ("roku", false, "gateway"),
        ("android_tv", false, "direct"),
        ("tizen", false, "gateway"),
        ("webos", false, "gateway"),
        ("vizio", false, "gateway"),
    ] {
        let (app, peer) = setup().await;
        gateway(&app, "first", 1);
        let source = live_source_fixture(&app).await;
        let mut input = body(&source, "live-no-probe", platform);
        input["force_gateway"] = json!(force_gateway);
        let (status, start) = request(&app, "member-token-1", "POST", "/api/playback", input).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{start}");
        let ready = settled(&app, start["id"].as_str().unwrap()).await;
        assert_eq!(ready["status"], "ready", "{ready}");
        assert_eq!(ready["delivery"]["kind"], expected_kind, "{platform} {force_gateway}");
        if expected_kind == "gateway" {
            assert_eq!(peer.inputs.lock().unwrap()[0]["live"], true);
            let outputs = peer.outputs.lock().unwrap();
            assert_eq!(outputs[0]["protocol"], "hls");
            assert_eq!(outputs[0]["audio_policy"], if force_gateway { Value::Null } else { json!("stereo_aac") });
        } else {
            assert_eq!(ready["delivery"]["live"], true);
            assert!(peer.inputs.lock().unwrap().is_empty());
            assert_eq!(peer.capability_checks.load(Ordering::SeqCst), 0);
        }
        assert_eq!(app.direct_probe.resolves.load(Ordering::SeqCst), 0, "{platform} {force_gateway}");
    }
}

#[tokio::test]
async fn cancelled_or_removed_live_admission_does_not_record_history() {
    let (app, peer) = setup().await;
    gateway(&app, "first", 1);
    let source = live_source_fixture(&app).await;
    peer.mode.store(3, Ordering::SeqCst);
    let (_, start) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        body(&source, "cancel-live", "roku"),
    )
    .await;
    let id = start["id"].as_str().unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while peer.starts.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    request(
        &app,
        "member-token-1",
        "DELETE",
        &format!("/api/playback/{id}"),
        Value::Null,
    )
    .await;
    peer.hold.notify_one();
    tokio::time::timeout(Duration::from_secs(3), async {
        while peer.stops.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        app.db
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM progress", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
    app.db
        .lock()
        .unwrap()
        .execute("DELETE FROM provider_live", [])
        .unwrap();
    let (status, error) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        body(&source, "removed-live", "android"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{error}");
    assert_eq!(error["error_code"], "source_not_found");
    assert_eq!(
        app.db
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM progress", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn source_revoked_during_live_gateway_start_never_records_recent() {
    let (app, peer) = setup().await;
    gateway(&app, "first", 1);
    let source = live_source_fixture(&app).await;
    peer.mode.store(3, Ordering::SeqCst);
    let (_, start) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        body(&source, "revoke-live", "roku"),
    )
    .await;
    tokio::time::timeout(Duration::from_secs(3), async {
        while peer.starts.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let sweeps = app.gateway_playbacks.pause_sweeps().await;
    app.db
        .lock()
        .unwrap()
        .execute("DELETE FROM provider_ownership WHERE provider_id=1", [])
        .unwrap();
    peer.hold.notify_one();
    tokio::time::timeout(Duration::from_secs(3), async {
        while peer.stops.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let failed = settled(&app, start["id"].as_str().unwrap()).await;
    drop(sweeps);
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["error_code"], "source_not_found");
    assert_eq!(
        app.db
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM progress", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
}
fn remote(id: &str) -> Value {
    json!({"id":id,"job_id":"job_fixture","status":"ready","expires_at":crate::util::now()+60,"error_code":null,"playback":{"id":id,"url":format!("/media/{id}/pgm_fixture/index.m3u8"),"format":"hls","mode":"remux","video_mode":"copy","audio_mode":"copy","position":0,"duration":600,"live":false,"audio_tracks":[],"subtitle_tracks":[],"selected_audio":null,"selected_subtitle":null,"subtitles_supported":false}})
}
async fn setup() -> (App, Peer) {
    let mut app = fixture();
    app.secret_vault = Some(Arc::new(
        crate::secret_store::Vault::from_json(
            &json!({"active":"test","keys":{"test":STANDARD.encode([7u8;32])}}).to_string(),
        )
        .unwrap(),
    ));
    app.providers.vault = app.secret_vault.clone();
    app.addons.vault = app.secret_vault.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    app.gateway_client = client::Client::fixture(
        format!("http://{}/", listener.local_addr().unwrap())
            .parse()
            .unwrap(),
    );
    let starts = Arc::new(Mutex::new(Vec::new()));
    let outputs = Arc::new(Mutex::new(Vec::new()));
    let inputs = Arc::new(Mutex::new(Vec::new()));
    let received_inputs = inputs.clone();
    let received_outputs = outputs.clone();
    let stops = Arc::new(AtomicUsize::new(0));
    let events = Arc::new(Mutex::new(Vec::new()));
    let mode = Arc::new(AtomicUsize::new(0));
    let hold = Arc::new(tokio::sync::Notify::new());
    let created = starts.clone();
    let created_events = events.clone();
    let deleted = stops.clone();
    let deleted_events = events.clone();
    let state = mode.clone();
    let waiting = hold.clone();
    let capacity_mode = mode.clone();
    let capability_checks = Arc::new(AtomicUsize::new(0));
    let checked = capability_checks.clone();
    let captions = Arc::new(Mutex::new(Vec::new()));
    let received_captions = captions.clone();
    let sync_records=Arc::new(Mutex::new(std::collections::HashMap::<String,Value>::new()));
    let sync_post=sync_records.clone();let sync_get=sync_records.clone();let sync_put=sync_records.clone();let sync_delete=sync_records.clone();
    let frames = Arc::new(Mutex::new(Vec::new()));
    let received_frames = frames.clone();
    let returned_frames = frames.clone();
    let frame_mode = mode.clone();
    let frame_attempts = Arc::new(AtomicUsize::new(0));
    let frame_route_attempts = frame_attempts.clone();
    let protocol_mode = mode.clone();
    let session_mode = mode.clone();
    let renew_mode = mode.clone();
    let protocol = axum::routing::get(move || { let mode=protocol_mode.clone(); async move { Json(if mode.load(Ordering::SeqCst)==8 { json!({"version":2,"first_frame_ack":false}) } else { json!({"version":2,"first_frame_ack":true}) }) } });
    let create = axum::routing::post(move |Json(value): Json<Value>| {
        let created = created.clone();
        let events = created_events.clone();
        let state = state.clone();
        let waiting = waiting.clone();
        let outputs = received_outputs.clone();
        let inputs = received_inputs.clone();
        async move {
            inputs.lock().unwrap().push(value["input"].clone());
            outputs.lock().unwrap().push(value["output"].clone());
            let id = {
                let mut created = created.lock().unwrap();
                created.push(value["namespace"].as_str().unwrap().into());
                format!("viewer_{}", created.len())
            };
            events.lock().unwrap().push(format!("create:{id}"));
            if state.load(Ordering::SeqCst) == SOURCE_CONNECTION_LIMIT {
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(
                        json!({"error":{"code":"source_connection_limit","message":"never expose provider-private-credential"}}),
                    ),
                );
            }
            if state.load(Ordering::SeqCst) == INPUT_CLEANUP_PENDING {
                return (
                    StatusCode::CONFLICT,
                    Json(json!({"error":{"code":"input_cleanup_pending"}})),
                );
            }
            if state.load(Ordering::SeqCst) == GATEWAY_CACHE_FULL {
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(
                        json!({"error":{"code":"torrent_cache_capacity","message":"never expose private torrent state"}}),
                    ),
                );
            }
            if state.load(Ordering::SeqCst) == VIDEO_ENCODERS_FULL {
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(json!({"error":{"code":"encoder_capacity"}})),
                );
            }
            if state.load(Ordering::SeqCst) == MALFORMED_SESSION {
                return (StatusCode::CREATED, Json(json!({"id":id})));
            }
            if state.load(Ordering::SeqCst) == 3 {
                waiting.notified().await;
            }
            let native_mp4=matches!(state.load(Ordering::SeqCst), 9 | NATIVE_MP4_WITHOUT_STEREO_AAC | MPEG_TS_RECEIVER_CAPABILITY) && value["output"]["protocol"]=="native_mp4";
            let audio_encode = value["output"]["conversion"] == "audio" && value["output"]["audio_policy"] == "stereo_aac";
            let position = value["position_seconds"].clone();
            let mut value = remote(&id);
            if state.load(Ordering::SeqCst)==10 {value["external_captions"]=json!(["srt"]);}
            if state.load(Ordering::SeqCst)==19 {value["renew_after_seconds"]=json!(7);}
            value["playback"]["position"] = position;
            if native_mp4 {value["playback"]["format"]=json!("mp4");value["playback"]["mode"]=json!("direct");value["playback"]["url"]=json!(format!("/media/{id}/pgm_fixture/source.mp4"));}
            if state.load(Ordering::SeqCst) == MPEG_TS_RECEIVER_VIDEO_ENCODE {
                value["playback"]["video_mode"] = json!("encode");
                value["playback"]["mode"] = json!("transcode");
            }
            if state.load(Ordering::SeqCst) == SOURCE_WITHOUT_PICTURE {
                value["playback"]["video_mode"] = json!("none");
            }
            if audio_encode {
                value["playback"]["audio_mode"] = json!("encode");
                value["playback"]["mode"] = json!("transcode");
            }
            if state.load(Ordering::SeqCst) == FOREIGN_MEDIA_URL {
                value["playback"]["url"] = json!("https://foreign.invalid/private-path");
            }
            (StatusCode::CREATED, Json(value))
        }
    });
    let routes=Router::new().route("/v1/capabilities",axum::routing::get(move|headers:axum::http::HeaderMap|{let mode=capacity_mode.clone();let checked=checked.clone();async move{
        checked.fetch_add(1,Ordering::SeqCst);
        match mode.load(Ordering::SeqCst) {
            GATEWAY_KEY_REJECTED => return StatusCode::UNAUTHORIZED.into_response(),
            GATEWAY_DOWN => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
            MALFORMED_CAPABILITIES => return Json(json!({"version":"one"})).into_response(),
            _ => {}
        }
        let first=headers.get("authorization").and_then(|value|value.to_str().ok()).is_some_and(|value|value.ends_with('a'));
        let capacity=if (mode.load(Ordering::SeqCst)==4 && first)||mode.load(Ordering::SeqCst)==INPUT_CLEANUP_PENDING{0}else{2};
        let scopes=if mode.load(Ordering::SeqCst)==GATEWAY_SCOPES_MISSING {json!(["capabilities","create"])}else{json!(["capabilities","create","read","renew","release"])};
        let mut value=json!({"version":1,"ready":true,"torrent":mode.load(Ordering::SeqCst)!=5,"required_audio_index":mode.load(Ordering::SeqCst)!=11,"demuxed_receiver_audio":mode.load(Ordering::SeqCst)!=11,"subtitle_mode":mode.load(Ordering::SeqCst)!=11,"protocols":if matches!(mode.load(Ordering::SeqCst),9|NATIVE_MP4_WITHOUT_STEREO_AAC|MPEG_TS_RECEIVER_CAPABILITY){json!(["hls","native_mp4"])}else{json!(["hls"])},"namespaces":["first","second"],"scopes":scopes,"available":{"inputs":capacity,"outputs":capacity,"viewers":5}});
        if !matches!(mode.load(Ordering::SeqCst),11|NATIVE_MP4_WITHOUT_STEREO_AAC) {value["stereo_aac"]=json!(true);}
        if matches!(mode.load(Ordering::SeqCst), MPEG_TS_RECEIVER_CAPABILITY | MPEG_TS_RECEIVER_VIDEO_ENCODE) {value["receiver_hls_ts"]=json!(true);}
        if mode.load(Ordering::SeqCst)==17 {value["viewer_lease_seconds"]=json!(20);value["renew_after_seconds"]=json!(10);}
        if mode.load(Ordering::SeqCst)==18 {value["viewer_lease_seconds"]=json!(30);value["renew_after_seconds"]=json!(45);}
        Json(value).into_response()
    }}))
        .route("/v1/preparations/:id",axum::routing::get(||async{Json(json!({"stage":"fetching_metadata","private_extra":"never-forward"}))}))
        .route("/v1/sessions", create.clone())
        .route("/torrent-sessions", create.clone())
        .route("/v2/torrent-sessions", create)
        .route("/torrent-runtime-protocol", protocol.clone())
        .route("/v2/torrent-runtime-protocol", protocol)
        .route("/torrent-sessions/:id/first-frame", axum::routing::post(move |Path(id):Path<String>, Json(body):Json<Value>| { let frames=received_frames; async move { assert_eq!(body,json!({}));frames.lock().unwrap().push(id);StatusCode::NO_CONTENT }}))
        .route("/v2/torrent-sessions/:id/first-frame", axum::routing::post(move |Path(id):Path<String>, Json(body):Json<Value>| { let frames=frames.clone(); let mode=frame_mode.clone(); let attempts=frame_route_attempts.clone(); async move {
            assert_eq!(body,json!({}));
            frames.lock().unwrap().push(id);
            let not_ready = match mode.load(Ordering::SeqCst) { 12 => attempts.fetch_add(1, Ordering::SeqCst) < 2, 13 => true, _ => false };
            if not_ready { return (StatusCode::CONFLICT, Json(json!({"error":{"code":"session_not_ready"}}))).into_response(); }
            StatusCode::NO_CONTENT.into_response()
        }}))
        .route("/v1/sessions/:id",axum::routing::get(move |Path(id):Path<String>|{let mode=session_mode.clone();async move{
            let mut value=remote(&id);
            if mode.load(Ordering::SeqCst)==14 {
                value["status"]=json!("failed");
                value["error_code"]=json!("processing_failed");
                value["playback"]=Value::Null;
            }
            Json(value)
        }}).delete(move|Path(id):Path<String>|{let deleted=deleted.clone();let events=deleted_events.clone();async move{deleted.fetch_add(1,Ordering::SeqCst);events.lock().unwrap().push(format!("delete:{id}"));StatusCode::NO_CONTENT}}))
        .route("/v1/sessions/:id/captions",axum::routing::post(move |Path(id):Path<String>,headers:axum::http::HeaderMap,Json(body):Json<Value>|{let received=received_captions.clone();async move {
            assert!(headers["authorization"].to_str().unwrap().starts_with("Bearer pgk_"));
            assert!(!headers.contains_key("cookie"));assert_eq!(body.as_object().unwrap().len(),1);
            received.lock().unwrap().push(body);
            Json(json!({"url":format!("/media/{id}/pgm_fixture/caption_{}.srt","c".repeat(64)),"format":"srt","timeline_offset_seconds":0.0}))
        }}))
        .route("/v1/sessions/:id/subtitle-sync",axum::routing::post(move |Path(id):Path<String>,headers:axum::http::HeaderMap,Json(body):Json<Value>|{let records=sync_post.clone();async move{
            assert!(headers["authorization"].to_str().unwrap().starts_with("Bearer pgk_"));
            let value=json!({"version":1,"playback_generation":body["playback_generation"],"media_identity":"session_fixture","audio_identity":"audio_fixture","subtitle_hash":format!("{:x}",Sha256::digest(body["content_vtt"].as_str().unwrap().as_bytes())),"algorithm_version":"activity-offset-affine-v1","revision":1,"manual":false,"state":"unavailable","correction":null,"evidence":null});
            records.lock().unwrap().insert(id,value.clone());Json(value)
        }}).get(move |Path(id):Path<String>|{let records=sync_get.clone();async move{Json(records.lock().unwrap().get(&id).cloned().unwrap_or(Value::Null))}})
        .put(move |Path(id):Path<String>,Json(body):Json<Value>|{let records=sync_put.clone();async move{
            let mut records=records.lock().unwrap();let value=records.get_mut(&id).unwrap();
            if value["revision"]!=body["revision"]{return (StatusCode::CONFLICT,Json(json!({"error":{"code":"idempotency_conflict"}}))).into_response();}
            value["manual"]=body["manual"].clone();value["revision"]=json!(value["revision"].as_u64().unwrap()+1);Json(value.clone()).into_response()
        }})
        .delete(move |Path(id):Path<String>,Json(body):Json<Value>|{let records=sync_delete.clone();async move{let mut records=records.lock().unwrap();
            if records.get(&id).is_some_and(|r|r["playback_generation"]==body["playback_generation"]){records.remove(&id);}Json(json!({"ok":true}))
        }}))
        .route("/v1/sessions/:id/renew",axum::routing::post(move|Path(id):Path<String>|{let mode=renew_mode.clone();async move{
            match mode.load(Ordering::SeqCst) {
                14 => (StatusCode::GONE, Json(json!({"error":{"code":"session_expired"}}))).into_response(),
                15 => (StatusCode::SERVICE_UNAVAILABLE, Json(json!({"error":{"code":"not_ready"}}))).into_response(),
                _ => Json(remote(&id)).into_response(),
            }
        }}));
    let task = crate::test_support::spawn(async move {
        axum::serve(listener, routes).await.unwrap();
    });
    (
        app,
        Peer {
            captions,
            sync_records,
            frames: returned_frames,
            inputs,
            outputs,
            task,
            starts,
            stops,
            events,
            capability_checks,
            mode,
            hold,
        },
    )
}
fn gateway(app: &App, namespace: &str, priority: i64) -> String {
    let value=serde_json::from_value(json!({"name":namespace,"endpoint":format!("https://{namespace}.gateway.invalid/base/"),"namespace":namespace,"priority":priority,"integration_key":format!("pgk_{}",if namespace=="first"{"a"}else{"b"}.repeat(64))})).unwrap();
    registry::register(
        &app.db.lock().unwrap(),
        app.secret_vault.as_ref().unwrap(),
        1,
        value,
    )
    .unwrap()
    .id
}
async fn settled(app: &App, id: &str) -> Value {
    settled_for(app, "member-token-1", id).await
}

#[tokio::test]
async fn addon_torrent_playback_forwards_file_selection_and_rechecks_gateway_affinity() {
    let (mut app, peer) = setup().await;
    gateway(&app, "first", 1);
    app.addons.allow_test_loopback = true;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let addon = crate::test_support::spawn(async move {
        axum::serve(listener, Router::new().route("/stream/movie/:id", axum::routing::get(|| async {
            Json(json!({"streams":[{"infoHash":"1".repeat(40),"fileIdx":2,"name":"Fixture","sources":["tracker:https://tracker.example/announce"]},{"infoHash":"1".repeat(40),"fileIdx":3,"name":"Fixture"}]}))
        }))).await.unwrap();
    });
    app.db.lock().unwrap().execute("INSERT INTO addons(id,name,manifest_url,manifest,account_id) VALUES(1,'Fixture',?1,?2,1)",rusqlite::params![format!("{endpoint}/manifest.json"),json!({"id":"fixture","name":"Fixture","resources":["stream"],"types":["movie"]}).to_string()]).unwrap();
    crate::test_support::encrypt_fixture_sources(&app);
    let (_, start) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/streams",
        json!({"type":"movie","id":"fixture","only_addons":true}),
    )
    .await;
    let discovery = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let (_, result) = request(
                &app,
                "member-token-1",
                "GET",
                &format!("/api/streams/{}", start["id"].as_str().unwrap()),
                Value::Null,
            )
            .await;
            if result["done"] == true {
                break result;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let first = discovery["events"][0]["streams"][0]["id"].as_str().unwrap();
    let second = discovery["events"][0]["streams"][1]["id"].as_str().unwrap();
    assert_ne!(
        discovery["events"][0]["streams"][0]["source_fingerprint"],
        discovery["events"][0]["streams"][1]["source_fingerprint"]
    );
    let (status, rejected) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        body(first, "torrent-desktop", "desktop"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_ACCEPTABLE, "{rejected}");
    assert_eq!(rejected["error_code"], "source_format_unsupported");
    assert!(peer.inputs.lock().unwrap().is_empty());

    for platform in ["roku", "web"] {
        let (status, start) = request(
            &app,
            "member-token-1",
            "POST",
            "/api/playback",
            body(first, &format!("torrent-{platform}"), platform),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED);
        let ready = settled(&app, start["id"].as_str().unwrap()).await;
        assert_eq!(ready["status"], "ready");
        assert_eq!(ready["delivery"]["kind"], "gateway");
        assert_eq!(peer.inputs.lock().unwrap().last().unwrap()["file_index"], 2);
        assert_eq!(
            peer.inputs.lock().unwrap().last().unwrap()["trackers"],
            json!(["https://tracker.example/announce"])
        );
    }
    for (mode, expected) in [(5, "delivery_unsupported"), (6, "gateway_scope_missing")] {
        peer.mode.store(mode, Ordering::SeqCst);
        let before = peer.inputs.lock().unwrap().len();
        let (_, start) = request(
            &app,
            "member-token-1",
            "POST",
            "/api/playback",
            body(first, &format!("torrent-refused-{mode}"), "web"),
        )
        .await;
        let refused = settled(&app, start["id"].as_str().unwrap()).await;
        assert_eq!(refused["error_code"], expected);
        assert_eq!(peer.inputs.lock().unwrap().len(), before);
    }
    peer.mode.store(4, Ordering::SeqCst);
    gateway(&app, "second", 2);
    let (_, start) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        body(second, "torrent-other-file", "web"),
    )
    .await;
    assert_eq!(
        settled(&app, start["id"].as_str().unwrap()).await["status"],
        "ready"
    );
    assert_eq!(peer.starts.lock().unwrap().last().unwrap(), "second");
    assert_eq!(peer.inputs.lock().unwrap().last().unwrap()["file_index"], 3);
    peer.mode.store(7, Ordering::SeqCst);
    let (_, start) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        body(first, "torrent-cache-full", "web"),
    )
    .await;
    let refused = settled(&app, start["id"].as_str().unwrap()).await;
    assert_eq!(refused["error_code"], "gateway_capacity");
    assert!(!refused.to_string().contains("private torrent"));
    addon.abort();
}
async fn settled_for(app: &App, token: &str, id: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let (status, value) = request(
                app,
                token,
                "GET",
                &format!("/api/playback/{id}"),
                Value::Null,
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{value}");
            if value["status"] != "starting" {
                return value;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn reflected_private_source_headers_are_hidden_in_cards_and_preserved_for_both_lease_deliveries(
) {
    for platform in ["android", "roku"] {
        let (app, peer) = setup().await;
        source(&app);
        gateway(&app, "first", 0);
        let scoped = app.clone().with_lease(lease());
        let cookie = "session=fixture-private-cookie";
        let key = "fixture-private-api-key";
        let (cards,error)=scoped.register("addon:1",vec![json!({
            "url":"http://source.fixture.invalid/private-input","name":"French Player",
            "title":format!("French en eng {cookie} fixture-private-cookie {key}"),
            "behaviorHints":{"proxyHeaders":{"request":{"Cookie":cookie,"X-API-Key":key,"Accept-Language":"en","User-Agent":"Player"}}}
        })],"movie");
        assert!(error.is_none());
        assert_eq!(cards.len(), 1);
        let public = serde_json::to_string(&cards).unwrap();
        for secret in [cookie, "fixture-private-cookie", key, "private-input"] {
            assert!(!public.contains(secret));
        }
        let id = cards[0]["id"].as_str().unwrap();
        let (status, foreign) = request(
            &app,
            "member-token-2",
            "POST",
            "/api/playback",
            body(id, "foreign", platform),
        )
        .await;
        assert!(!status.is_success());
        assert!(!foreign.to_string().contains(key));
        assert!(!foreign.to_string().contains(cookie));
        let (status, started) = request(
            &app,
            "member-token-1",
            "POST",
            "/api/playback",
            body(id, "private-headers", platform),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED);
        let playback = started["id"].as_str().unwrap();
        let ready = settled(&app, playback).await;
        assert_eq!(ready["status"], "ready");
        let headers = if platform == "android" {
            ready["delivery"]["headers"].clone()
        } else {
            peer.inputs.lock().unwrap()[0]["headers"].clone()
        };
        assert_eq!(headers["cookie"], cookie);
        assert_eq!(headers["x-api-key"], key);
        assert_eq!(headers["accept-language"], "en");
        assert_eq!(headers["user-agent"], "Player");
        if platform == "roku" {
            assert!(!ready.to_string().contains(key));
            assert!(!ready.to_string().contains(cookie));
        }
        request(
            &app,
            "member-token-1",
            "DELETE",
            &format!("/api/playback/{playback}"),
            Value::Null,
        )
        .await;
    }
}

fn grant_member(db: &rusqlite::Connection, gateway: &str, on: bool) {
    registry::grant(db, 1, gateway, 2, on).unwrap();
}
fn share_with_all(db: &rusqlite::Connection, gateway: &str, on: bool) {
    registry::update(db, 1, gateway, serde_json::from_value(json!({"share_with_all_accounts":on})).unwrap()).unwrap();
}
#[tokio::test]
async fn playback_never_falls_back_to_another_accounts_gateway_without_a_grant() {
    member_plays_through_the_owners_gateway_only_while_widened(grant_member).await;
}
#[tokio::test]
async fn playback_uses_the_owners_gateway_shared_with_all_accounts_until_sharing_stops() {
    member_plays_through_the_owners_gateway_only_while_widened(share_with_all).await;
}
async fn member_plays_through_the_owners_gateway_only_while_widened(widen: fn(&rusqlite::Connection, &str, bool)) {
    let (app, peer) = setup().await;
    let gateway = gateway(&app, "first", 0);
    app.db.lock().unwrap().execute_batch("INSERT INTO profiles(id,name,avatar_seed,presentation_complete) VALUES(2,'Second','two',1); INSERT INTO profile_owners VALUES(2,2,0); INSERT INTO auth_profiles VALUES(2,2); UPDATE auth_sessions SET profile_id=2 WHERE account_id=2; INSERT INTO addons(id,name,manifest_url,enabled,manifest,account_id) VALUES(2,'Second','https://second.fixture.invalid/manifest.json',1,'{}',2);").unwrap();
    crate::test_support::encrypt_fixture_sources(&app);
    let lease = ResourceLease {
        policy_revision: 0,
        principal: auth::Principal::Account {
            account_id: 2,
            role: "member".into(),
            profile_id: Some(2),
            session_id: Some("s2".into()),
        },
        session_id: Some("s2".into()),
    };
    let (items, _) = app.clone().with_lease(lease).register(
        "addon:2",
        vec![json!({"url":"http://second.source.invalid/movie.mp4"})],
        "movie",
    );
    let source = items[0]["id"].as_str().unwrap();
    let (status, error) = request(
        &app,
        "member-token-2",
        "POST",
        "/api/playback",
        body(source, "private", "roku"),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(error["error_code"], "gateway_required");
    assert!(peer.starts.lock().unwrap().is_empty());
    widen(&app.db.lock().unwrap(), &gateway, true);
    let (_, start) = request(
        &app,
        "member-token-2",
        "POST",
        "/api/playback",
        body(source, "granted", "roku"),
    )
    .await;
    let id = start["id"].as_str().unwrap();
    assert_eq!(
        settled_for(&app, "member-token-2", id).await["status"],
        "ready"
    );
    widen(&app.db.lock().unwrap(), &gateway, false);
    let status = request(
        &app,
        "member-token-2",
        "POST",
        &format!("/api/playback/{id}/heartbeat"),
        Value::Null,
    )
    .await
    .0;
    assert!(matches!(status, StatusCode::NOT_FOUND | StatusCode::GONE));
    tokio::time::timeout(Duration::from_secs(3), async {
        while peer.stops.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}
#[tokio::test]
async fn native_direct_and_mandatory_gateway_policy_do_not_invoke_embedded_playback() {
    let app = fixture();
    let source = source(&app);
    for platform in ["roku", "vizio", "web", "webos"] {
        let (status, error) = request(
            &app,
            "member-token-1",
            "POST",
            "/api/playback",
            body(&source, platform, platform),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(error["error_code"], "gateway_required");
    }
    let input = body(&source, "native", "android");
    let (status, start) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        input.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let id = start["id"].as_str().unwrap();
    let ready = settled(&app, id).await;
    assert_eq!(ready["delivery"]["kind"], "direct");
    assert!(ready["delivery"]["url"]
        .as_str()
        .unwrap()
        .starts_with("http://"));
    let (_, retry) = request(&app, "member-token-1", "POST", "/api/playback", input).await;
    assert_eq!(retry["id"], id);
    assert_eq!(
        request(
            &app,
            "member-token-2",
            "GET",
            &format!("/api/playback/{id}"),
            Value::Null
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );

    request(
        &app,
        "member-token-1",
        "DELETE",
        &format!("/api/playback/{id}"),
        Value::Null,
    )
    .await;
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "POST",
            &format!("/api/playback/{id}/heartbeat"),
            Value::Null
        )
        .await
        .0,
        StatusCode::GONE
    );
}

#[tokio::test]
async fn ordinary_direct_and_gateway_heartbeat_preserve_empty_json_compatibility() {
    for platform in ["android", "roku"] {
        let (app, _peer) = setup().await;
        gateway(&app, "first", 1);
        let source = source(&app);
        let (status, start) = request(
            &app,
            "member-token-1",
            "POST",
            "/api/playback",
            body(&source, "heartbeat_compat", platform),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED);
        let id = start["id"].as_str().unwrap();
        let initial = settled(&app, id).await;
        assert_eq!(
            initial["delivery"]["kind"],
            if platform == "android" {
                "direct"
            } else {
                "gateway"
            }
        );
        let path = format!("/api/playback/{id}/heartbeat");
        for body in [json!([]), json!({"extra":true}), json!(0)] {
            let (status, response) = request(&app, "member-token-1", "POST", &path, body).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(response["error_code"], "invalid_playback_request");
        }
        for body in [Value::Null, json!({})] {
            let (status, response) = request(&app, "member-token-1", "POST", &path, body).await;
            assert_eq!(status, StatusCode::OK, "{response}");
            assert_eq!(response["id"], id);
            assert_eq!(response["status"], "ready");
            assert_eq!(response["delivery"], initial["delivery"]);
        }
    }
}

#[tokio::test]
async fn heartbeat_buffering_stats_reach_the_lease_log_and_stay_optional() {
    use tracing::instrument::WithSubscriber;
    let (app, _peer) = setup().await;
    gateway(&app, "first", 1);
    let source = source(&app);
    let (status, start) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        body(&source, "heartbeat_buffering", "android"),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let id = start["id"].as_str().unwrap().to_owned();
    let initial = settled(&app, &id).await;
    assert_eq!(initial["delivery"]["kind"], "direct");
    let path = format!("/api/playback/{id}/heartbeat");
    let heartbeat = |body: Value| {
        let (subscriber, captured) = crate::test_support::capture_logs(tracing::Level::INFO);
        let (app, path) = (app.clone(), path.clone());
        async move {
            let (status, response) = request(&app, "member-token-1", "POST", &path, body)
                .with_subscriber(subscriber)
                .await;
            let logs = captured.text();
            let line = logs
                .lines()
                .find(|line| line.contains("Playback lease state"))
                .unwrap_or_default()
                .to_owned();
            (status, response, line)
        }
    };

    let (status, response, line) = heartbeat(json!({"buffering": {
        "rebuffer_count": 2,
        "rebuffer_ms": 1500,
        "buffered_ahead_seconds": 12.5,
        "throughput_kbps": 24000,
        "source_bitrate_kbps": 8000,
        "video_decoder": "c2.android.hevc.decoder",
        "audio_decoder": "https://user:pass@host/Some.Movie.mkv",
        "dropped_frames": 3,
        "live_joins": 1,
        "live_start_seconds": -9.56,
        "live_join": "kept",
        "live_dropped_seconds": 0.0,
        "live_clock_restarted": false,
        "future_field": 1
    }}))
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["status"], "ready");
    for fact in [
        "rebuffer_count=2",
        "rebuffer_ms=1500",
        "buffered_ahead_seconds=12.5",
        "throughput_kbps=24000",
        "source_bitrate_kbps=8000",
        "video_decoder=\"c2.android.hevc.decoder\"",
        "dropped_frames=3",
        "live_joins=1",
        "live_start_seconds=-9.56",
        "live_join=\"kept\"",
        "live_dropped_seconds=0",
        "live_clock_restarted=false",
    ] {
        assert!(line.contains(fact), "missing {fact} in {line}");
    }
    let delivery_url = initial["delivery"]["url"].as_str().unwrap();
    for secret in ["audio_decoder", "future_field", "Some.Movie", "user:pass", delivery_url] {
        assert!(!line.contains(secret), "leaked {secret} in {line}");
    }

    for body in [Value::Null, json!({})] {
        let (status, response, line) = heartbeat(body).await;
        assert_eq!(status, StatusCode::OK, "{response}");
        assert_eq!(response["delivery"], initial["delivery"]);
        assert!(line.contains("Playback lease state"));
        assert!(!line.contains("rebuffer_count"), "{line}");
    }

    let (status, response, line) = heartbeat(json!({"buffering": {
        "subtitle_renderer": "media3_fallback",
        "subtitle_failure": "UnsatisfiedLinkError"
    }}))
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert!(
        line.contains("subtitle_renderer=\"media3_fallback\" subtitle_failure=\"UnsatisfiedLinkError\""),
        "{line}"
    );

    let (status, response, line) = heartbeat(json!({"buffering": {
        "subtitle_renderer": "https://host/libass",
        "subtitle_failure": "/sdcard/Some.Movie.ass"
    }}))
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert!(line.contains("Playback lease state"), "{line}");
    for secret in ["subtitle_renderer", "subtitle_failure", "Some.Movie", "https://"] {
        assert!(!line.contains(secret), "leaked {secret} in {line}");
    }

    let oversized = json!({"buffering": {"video_decoder": "x".repeat(4096)}});
    let (status, response, _) = heartbeat(oversized).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(response["error_code"], "invalid_playback_request");
}

#[tokio::test]
async fn conversion_and_track_choices_require_and_reach_the_authorized_gateway() {
    let (app, peer) = setup().await;
    let source = source(&app);
    let mut input = body(&source, "selected_tracks", "web");
    input["conversion"] = json!("audio");
    input["audio_track"] = json!(2);
    input["preferred_audio_language"] = json!("pt-BR");
    input["subtitles_off"] = json!(true);
    let (status, refused) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        input.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(refused["error_code"], "gateway_required");
    gateway(&app, "first", 0);
    let (status, start) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        input.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let ready = settled(&app, start["id"].as_str().unwrap()).await;
    assert_eq!(ready["delivery"]["kind"], "gateway");
    assert_eq!(peer.outputs.lock().unwrap()[0]["conversion"], "audio");
    assert_eq!(peer.outputs.lock().unwrap()[0]["audio_track"], 2);
    assert_eq!(
        peer.outputs.lock().unwrap()[0]["preferred_audio_language"],
        "pt-BR"
    );
    assert_eq!(peer.outputs.lock().unwrap()[0]["subtitles_off"], true);
    assert_eq!(peer.outputs.lock().unwrap()[0]["max_height"], 2160);
    input["conversion"] = json!("video");
    assert_eq!(
        request(&app, "member-token-1", "POST", "/api/playback", input)
            .await
            .0,
        StatusCode::CONFLICT
    );
    let mut bad = body(&source, "bad_tracks", "web");
    bad["subtitles_off"] = json!(true);
    bad["subtitle_track"] = json!(3);
    assert_eq!(
        request(&app, "member-token-1", "POST", "/api/playback", bad)
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn v2_profile_preferences_are_scoped_snapshots_without_quality_clamping() {
    let (app, peer) = setup().await;
    let source = source(&app);
    let save = |audio: &str, subtitle: &str| {
        app.db.lock().unwrap().execute("INSERT INTO playback_preferences(profile_id,value) VALUES(1,?1) ON CONFLICT(profile_id) DO UPDATE SET value=excluded.value", [json!({"audio_language":audio,"subtitle_language":subtitle,"subtitles_enabled":true,"quality":"480p"}).to_string()]).unwrap();
    };
    save("ja", "fr");
    let direct = body(&source, "profile_snapshot", "android");
    let (status, admission) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        direct.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let id = admission["id"].as_str().unwrap();
    let ready = settled(&app, id).await;
    assert_eq!(ready["delivery"]["kind"], "direct");
    assert_eq!(ready["delivery"]["preferences"]["audio_language"], "ja");
    assert_eq!(ready["delivery"]["preferences"]["subtitle_language"], "fr");
    assert!(ready["delivery"]["preferences"].get("quality").is_none());
    save("de", "es");
    let (status, repeated) =
        request(&app, "member-token-1", "POST", "/api/playback", direct).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(repeated["id"], id);
    assert_eq!(repeated["delivery"]["preferences"]["audio_language"], "ja");
    gateway(&app, "first", 0);
    for (platform, width, height) in [("web", 3840, 2160), ("roku", 1920, 1080)] {
        let mut managed = body(&source, &format!("profile_new_{platform}"), platform);
        managed["force_gateway"] = json!(true);
        let (status, admission) =
            request(&app, "member-token-1", "POST", "/api/playback", managed).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        assert_eq!(
            settled(&app, admission["id"].as_str().unwrap()).await["status"],
            "ready"
        );
        let output = peer.outputs.lock().unwrap().last().cloned().unwrap();
        assert_eq!(output["preferred_audio_language"], "de");
        assert_eq!(output["preferred_subtitle_language"], "es");
        assert_eq!(output["max_width"], width, "{platform}: {output}");
        assert_eq!(output["max_height"], height, "{platform}: {output}");
    }
    let mut off = body(&source, "profile_off", "roku");
    off["subtitles_off"] = json!(true);
    off["preferred_audio_language"] = json!("it");
    let (_, admission) = request(&app, "member-token-1", "POST", "/api/playback", off).await;
    assert_eq!(
        settled(&app, admission["id"].as_str().unwrap()).await["status"],
        "ready"
    );
    let output = peer.outputs.lock().unwrap().last().cloned().unwrap();
    assert_eq!(output["preferred_audio_language"], "it");
    assert!(output["preferred_subtitle_language"].is_null());
}

#[tokio::test]
async fn unsaved_preferences_match_the_shared_settings_defaults_at_admission() {
    let (app, peer) = setup().await;
    let source = source(&app);
    gateway(&app, "first", 0);
    let (status, settings) = request(&app,"member-token-1","GET","/api/profiles/1/preferences",Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert!(settings["preferences"]["preferred_audio_language"].is_null());
    assert_eq!(settings["preferences"]["subtitle_mode"], "always");
    let (_, admission) = request(&app,"member-token-1","POST","/api/playback",body(&source,"default_preferences","roku")).await;
    let ready = settled(&app,admission["id"].as_str().unwrap()).await;
    assert_eq!(ready["status"], "ready", "{ready}");
    let output = peer.outputs.lock().unwrap()[0].clone();
    assert_eq!(output["preferred_audio_language"], settings["preferences"]["preferred_audio_language"]);
    assert_eq!(output["preferred_subtitle_language"], settings["preferences"]["preferred_subtitle_language"]);
    assert_eq!(output["subtitles_off"], false);
    assert_eq!(ready["delivery"]["subtitle_appearance"]["font_scale"], settings["preferences"]["subtitle_font_scale"]);
}

#[tokio::test]
async fn legacy_saved_preferences_are_visible_in_settings_until_v3_replaces_them() {
    let (app, peer) = setup().await;
    let source = source(&app);
    gateway(&app, "first", 0);
    app.db.lock().unwrap().execute("INSERT INTO playback_preferences(profile_id,value) VALUES(1,?1)", [json!({"audio_language":"ja","subtitle_language":"fr","subtitles_enabled":false}).to_string()]).unwrap();
    let (status, settings) = request(&app,"member-token-1","GET","/api/profiles/1/preferences",Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(settings["preferences"]["preferred_audio_language"], "ja");
    assert_eq!(settings["preferences"]["preferred_subtitle_language"], "fr");
    assert_eq!(settings["preferences"]["subtitle_mode"], "never");
    let (_, admission) = request(&app,"member-token-1","POST","/api/playback",body(&source,"inherited_preferences","roku")).await;
    assert_eq!(settled(&app,admission["id"].as_str().unwrap()).await["status"],"ready");
    assert_eq!(peer.outputs.lock().unwrap()[0]["preferred_audio_language"], "ja");
    assert_eq!(peer.outputs.lock().unwrap()[0]["subtitles_off"], true);
    let mut preferences = settings["preferences"].clone();
    preferences["preferred_audio_language"] = json!("ko");
    let (status, _) = request(&app,"member-token-1","PUT","/api/profiles/1/preferences",json!({"revision":0,"preferences":preferences})).await;
    assert_eq!(status, StatusCode::OK);
    let (_, current) = request(&app,"member-token-1","GET","/api/profiles/1/preferences",Value::Null).await;
    assert_eq!(current["preferences"]["preferred_audio_language"], "ko");
    assert_eq!(current["revision"],1);
    let (_, admission) = request(&app,"member-token-1","POST","/api/playback",body(&source,"saved_v3_preferences","roku")).await;
    assert_eq!(settled(&app,admission["id"].as_str().unwrap()).await["status"],"ready");
    assert_eq!(peer.outputs.lock().unwrap()[1]["preferred_audio_language"], "ko");
}

#[tokio::test]
async fn v3_profile_preferences_reach_gateway_and_decoder_without_rewriting_retries() {
    let (app, peer) = setup().await;
    let source = source(&app);
    gateway(&app, "first", 0);
    let (_, defaults) = request(&app,"member-token-1","GET","/api/profiles/1/preferences",Value::Null).await;
    let mut preferences = defaults["preferences"].clone();
    preferences["preferred_audio_language"] = json!("ja");
    preferences["preferred_subtitle_language"] = json!("en");
    preferences["subtitle_font_scale"] = json!(1.25);
    assert_eq!(request(&app,"member-token-1","PUT","/api/profiles/1/preferences",json!({"revision":0,"preferences":preferences})).await.0,StatusCode::OK);
    let start = body(&source,"v3_preferences","roku");
    let (status, admission) = request(&app,"member-token-1","POST","/api/playback",start.clone()).await;
    assert_eq!(status,StatusCode::ACCEPTED,"{admission}");
    let ready = settled(&app,admission["id"].as_str().unwrap()).await;
    assert_eq!(ready["status"],"ready","{ready}");
    assert_eq!(peer.outputs.lock().unwrap()[0]["preferred_audio_language"],"ja");
    assert_eq!(peer.outputs.lock().unwrap()[0]["preferred_subtitle_language"],"en");
    assert_eq!(ready["delivery"]["subtitle_appearance"]["font_scale"],1.25);
    preferences["subtitle_font_scale"] = json!(0.8);
    assert_eq!(request(&app,"member-token-1","PUT","/api/profiles/1/preferences",json!({"revision":1,"preferences":preferences})).await.0,StatusCode::OK);
    let (_, repeated) = request(&app,"member-token-1","POST","/api/playback",start).await;
    assert_eq!(repeated["delivery"]["subtitle_appearance"]["font_scale"],1.25);
}

#[tokio::test]
async fn legacy_tv_subtitle_values_reach_playback_delivery_as_the_new_ones() {
    let (app, _peer) = setup().await;
    let source = source(&app);
    gateway(&app, "first", 0);
    let (_, defaults) = request(&app, "member-token-1", "GET", "/api/profiles/1/preferences", Value::Null).await;
    let mut legacy = defaults["preferences"].clone();
    legacy["subtitle_background_color"] = json!("#000000CC");
    legacy["subtitle_text_color"] = json!("#F5C542");
    legacy["subtitle_font_scale"] = json!(0.8);
    assert_eq!(
        request(&app, "member-token-1", "PUT", "/api/profiles/1/preferences", json!({"revision": 0, "preferences": legacy})).await.0,
        StatusCode::OK
    );
    let (_, admission) = request(&app, "member-token-1", "POST", "/api/playback", body(&source, "legacy_subtitle_look", "roku")).await;
    let ready = settled(&app, admission["id"].as_str().unwrap()).await;
    assert_eq!(ready["status"], "ready", "{ready}");
    assert_eq!(
        ready["delivery"]["subtitle_appearance"],
        json!({"font_scale": 0.75, "text_color": "#FFE16B", "background_color": "#BF000000", "edge_style": "auto", "lift": 0})
    );
}

#[tokio::test]
async fn never_subtitle_mode_keeps_direct_play_and_turns_subtitles_off_on_gateways() {
    let (app, peer) = setup().await;
    let scoped = app.clone().with_lease(lease());
    let _ = source(&app);
    let (https_sources, _) = scoped.register(
        "addon:1",
        vec![json!({"url":"https://source.fixture.invalid/movie.mp4","name":"Fixture HTTPS"})],
        "movie",
    );
    let https_src = https_sources[0]["id"].as_str().unwrap().to_owned();
    let (_, defaults) = request(&app,"member-token-1","GET","/api/profiles/1/preferences",Value::Null).await;
    let mut preferences = defaults["preferences"].clone();
    preferences["preferred_subtitle_language"] = json!("en");
    preferences["subtitle_mode"] = json!("never");
    assert_eq!(request(&app,"member-token-1","PUT","/api/profiles/1/preferences",json!({"revision":0,"preferences":preferences})).await.0,StatusCode::OK);
    for platform in ["android", "android_tv", "desktop", "ios", "web"] {
        let (status, admission) = request(&app,"member-token-1","POST","/api/playback",body(&https_src,&format!("never_direct_{platform}"),platform)).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{platform} {admission}");
        let ready = settled(&app,admission["id"].as_str().unwrap()).await;
        assert_eq!(ready["status"],"ready","{platform} {ready}");
        assert_eq!(ready["delivery"]["kind"],"direct","{platform} {ready}");
        assert_eq!(ready["delivery"]["preferences"]["subtitles_enabled"],false,"{platform}");
    }
    gateway(&app, "first", 0);
    for (index, (platform, can_play_direct, force_gateway)) in [
        ("web", true, true),
        ("roku", false, true),
        ("webos", true, false),
    ].into_iter().enumerate() {
        let mut start = body(&https_src,&format!("never_gateway_{platform}"),platform);
        start["client"]["can_play_direct"] = json!(can_play_direct);
        start["force_gateway"] = json!(force_gateway);
        let (_, admission) = request(&app,"member-token-1","POST","/api/playback",start).await;
        let ready = settled(&app,admission["id"].as_str().unwrap()).await;
        assert_eq!(ready["status"],"ready","{platform} {ready}");
        let output = peer.outputs.lock().unwrap()[index].clone();
        assert_eq!(output["subtitles_off"], true, "{platform}");
        assert!(output["preferred_subtitle_language"].is_null(), "{platform}");
    }
}

#[tokio::test]
async fn foreign_subtitle_mode_reaches_gateways_that_advertise_it() {
    for (legacy, platform, expected, language) in [
        (false, "roku", json!("foreign"), json!("en")),
        (true, "roku", Value::Null, json!("en")),
        (false, "web", json!("foreign"), json!("en")),
        (true, "web", Value::Null, Value::Null),
    ] {
        let (app, peer) = setup().await;
        let source = source(&app);
        gateway(&app, "first", 0);
        if legacy {
            peer.mode.store(11, Ordering::SeqCst);
        }
        let (_, defaults) = request(&app,"member-token-1","GET","/api/profiles/1/preferences",Value::Null).await;
        let mut preferences = defaults["preferences"].clone();
        preferences["preferred_audio_language"] = json!("en");
        preferences["preferred_subtitle_language"] = json!("en");
        preferences["subtitle_mode"] = json!("foreign");
        assert_eq!(request(&app,"member-token-1","PUT","/api/profiles/1/preferences",json!({"revision":0,"preferences":preferences})).await.0,StatusCode::OK);
        let (_, admission) = request(&app,"member-token-1","POST","/api/playback",{
            let mut start = body(&source,"foreign_mode",platform);
            start["client"]["can_play_direct"] = json!(platform != "roku");
            start["force_gateway"] = json!(true);
            start
        }).await;
        let ready = settled(&app,admission["id"].as_str().unwrap()).await;
        assert_eq!(ready["status"],"ready","{ready}");
        let output = peer.outputs.lock().unwrap()[0].clone();
        assert_eq!(output["subtitle_mode"], expected, "legacy={legacy} {platform}");
        assert_eq!(output["preferred_audio_language"], "en");
        assert_eq!(output["preferred_subtitle_language"], language, "legacy={legacy} {platform}");
        assert_eq!(output["subtitles_off"], false);
    }
}

#[tokio::test]
async fn remote_actions_distinguish_live_delivery_from_vod_and_end_with_the_lease() {
    let contract: Value = serde_json::from_str(include_str!("../../../fixtures/remote-viewing-v3.json")).unwrap();
    let (app, _peer) = setup().await;
    gateway(&app, "first", 0);
    let vod = source(&app);
    app.streams.lock().unwrap().get_mut(&vod).unwrap().media_id = Some("tt-fixture".into());
    let (_, admission) = request(&app,"member-token-1","POST","/api/playback",body(&vod,"remote-actions-vod","roku")).await;
    let id = admission["id"].as_str().unwrap();
    let ready = settled(&app,id).await;
    assert_eq!(ready["actions"],contract["playback_actions"]["vod"]);
    assert_eq!(ready["actions"]["pause"],true);
    assert_eq!(ready["actions"]["seek"],true);
    assert_eq!(ready["actions"]["change_source"],true);
    assert_eq!(ready["actions"]["next_episode"],false);
    assert_eq!(ready["actions"]["report_progress"],true);
    assert_eq!(ready["actions"]["tracks"],false);
    request(&app,"member-token-1","DELETE",&format!("/api/playback/{id}"),Value::Null).await;
    let (_, stopped) = request(&app,"member-token-1","GET",&format!("/api/playback/{id}"),Value::Null).await;
    assert_eq!(stopped["actions"]["seek"],false);

    let live = live_source_fixture(&app).await;
    let (_, admission) = request(&app,"member-token-1","POST","/api/playback",body(&live,"remote-actions-live","roku")).await;
    let ready = settled(&app,admission["id"].as_str().unwrap()).await;
    assert_eq!(ready["live"],true);
    assert_eq!(ready["actions"],contract["playback_actions"]["live"]);
    assert_eq!(ready["delivery"]["live"],true);
    for field in ["pause","seek","restart","next_episode","episodes","report_progress"] { assert_eq!(ready["actions"][field],false,"{field}: {ready}"); }
    assert_eq!(ready["actions"]["change_source"],true);
    let previous = ready["id"].as_str().unwrap();
    request(&app,"member-token-1","DELETE",&format!("/api/playback/{previous}"),Value::Null).await;
    let mut replacement = body(&live,"remote-actions-live-replace","roku");
    replacement["replace_source"] = json!({"playback_id":previous,"observed_position":900000.0});
    let (status,replaced) = request(&app,"member-token-1","POST","/api/playback",replacement).await;
    assert_eq!(status,StatusCode::ACCEPTED,"{replaced}");
    let ready = settled(&app,replaced["id"].as_str().unwrap()).await;
    assert_eq!(ready["delivery"]["position"],0.0);
    assert_eq!(ready["delivery"]["timeline_offset_seconds"],0.0);
}

#[tokio::test]
async fn native_source_changes_reopen_locally_at_the_observed_position() {
    for platform in NATIVE_PLATFORMS {
        let (app, peer) = setup().await;
        gateway(&app, "first", 1);
        let first = source(&app);
        let second = source(&app);
        for id in [&first, &second] {
            let mut streams = app.streams.lock().unwrap();
            let source = streams.get_mut(id).unwrap();
            source.media_id = Some("movie".into());
            source.url = format!("https://source.fixture.invalid/{id}.mp4");
        }
        let post = |input| request(&app, "member-token-1", "POST", "/api/playback", input);
        let (_, admitted) = post(body(&first, "original", platform)).await;
        let previous = admitted["id"].as_str().unwrap();
        assert_eq!(settled(&app, previous).await["delivery"]["kind"], "direct");
        let mut change = body(&second, "replacement", platform);
        change["replace_source"] = json!({"playback_id":previous, "observed_position":45.335});
        let (status, start) = post(change.clone()).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{platform}: {start}");
        let ready = settled(&app, start["id"].as_str().unwrap()).await;
        assert_eq!(ready["delivery"]["kind"], "direct", "{platform}: {ready}");
        assert_eq!(ready["delivery"]["position"], 45.335);
        assert_eq!(post(change).await.1["id"], start["id"]);
        assert_eq!(peer.capability_checks.load(Ordering::SeqCst), 0);
        assert!(peer.events().is_empty());
    }
}

#[tokio::test]
async fn source_replacement_uses_observed_position_after_release_and_rejects_other_titles() {
    let (app, peer) = setup().await;
    gateway(&app, "first", 0);
    let first = source(&app);
    let second = source(&app);
    let other = source(&app);
    {
        let mut grants = app.streams.lock().unwrap();
        for (id,title) in [(&first,"tt-current"),(&second,"tt-current"),(&other,"tt-other")] {
            grants.get_mut(id).unwrap().media_id = Some(title.into());
        }
    }
    let (_, admission) = request(&app,"member-token-1","POST","/api/playback",body(&first,"replacement-original","roku")).await;
    let previous = admission["id"].as_str().unwrap();
    assert_eq!(settled(&app,previous).await["status"],"ready");
    request(&app,"member-token-1","DELETE",&format!("/api/playback/{previous}"),Value::Null).await;
    let mut change = body(&second,"replacement-current","roku");
    change["replace_source"] = json!({"playback_id":previous,"observed_position":63.25});
    change["resume"] = json!(true);
    let (status, admitted) = request(&app,"member-token-1","POST","/api/playback",change.clone()).await;
    assert_eq!(status,StatusCode::ACCEPTED,"{admitted}");
    let ready = settled(&app,admitted["id"].as_str().unwrap()).await;
    assert_eq!(ready["delivery"]["position"],0.0,"{ready}");
    assert_eq!(ready["delivery"]["timeline_offset_seconds"],63.25,"{ready}");
    let (status,repeated) = request(&app,"member-token-1","POST","/api/playback",change.clone()).await;
    assert_eq!(status,StatusCode::OK); assert_eq!(repeated["id"],admitted["id"]);
    assert_eq!(peer.starts.lock().unwrap().len(),2);
    change["request_id"] = json!("replacement-wrong-title");
    change["stream_id"] = json!(other);
    let (status,denied) = request(&app,"member-token-1","POST","/api/playback",change).await;
    assert_eq!(status,StatusCode::BAD_REQUEST,"{denied}");
    assert_eq!(denied["error_code"],"playback_replacement_invalid");
    assert_eq!(peer.starts.lock().unwrap().len(),2);
}
#[tokio::test]
async fn gateway_selection_affinity_renewal_and_grant_revocation_are_scoped() {
    let (app, peer) = setup().await;
    let source = source(&app);
    let first = gateway(&app, "first", 20);
    let (_, start) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        body(&source, "one", "roku"),
    )
    .await;
    let id = start["id"].as_str().unwrap();
    let ready = settled(&app, id).await;
    assert_eq!(ready["delivery"]["kind"], "gateway");
    assert!(ready["delivery"]["url"]
        .as_str()
        .unwrap()
        .starts_with("https://first.gateway.invalid/base/media/"));
    gateway(&app, "second", 0);
    peer.mode.store(4, Ordering::SeqCst);
    let (_, start2) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        body(&source, "two", "vizio"),
    )
    .await;
    let id2 = start2["id"].as_str().unwrap();
    settled(&app, id2).await;
    assert_eq!(
        *peer.starts.lock().unwrap(),
        vec!["first", "first"],
        "existing-job affinity must precede a new higher-priority gateway"
    );
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "POST",
            &format!("/api/playback/{id}/heartbeat"),
            Value::Null
        )
        .await
        .0,
        StatusCode::OK
    );
    request(
        &app,
        "member-token-1",
        "DELETE",
        &format!("/api/playback/{id}"),
        Value::Null,
    )
    .await;
    assert_eq!(settled(&app, id2).await["status"], "ready");
    let sweeps = app.gateway_playbacks.pause_sweeps().await;
    registry::update(
        &app.db.lock().unwrap(),
        1,
        &first,
        serde_json::from_value(json!({"enabled":false})).unwrap(),
    )
    .unwrap();
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "POST",
            &format!("/api/playback/{id2}/heartbeat"),
            Value::Null
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    drop(sweeps);
    tokio::time::timeout(Duration::from_secs(3), async {
        while peer.stops.load(Ordering::SeqCst) < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}
#[tokio::test]
async fn renewal_reports_the_failure_that_ended_the_viewer_and_releases_it() {
    let (app, peer) = setup().await;
    let source = source(&app);
    gateway(&app, "first", 0);
    let (_, start) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        body(&source, "one", "roku"),
    )
    .await;
    let id = start["id"].as_str().unwrap().to_owned();
    let path = format!("/api/playback/{id}");
    assert_eq!(settled(&app, &id).await["status"], "ready");
    peer.mode.store(15, Ordering::SeqCst);
    let (status, transient) = request(
        &app,
        "member-token-1",
        "POST",
        &format!("/api/playback/{id}/heartbeat"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(transient["error_code"], "gateway_not_ready");
    let (_, still_ready) = request(&app, "member-token-1", "GET", &path, Value::Null).await;
    assert_eq!(
        still_ready["status"], "ready",
        "a renewal the gateway could not answer must not end playback"
    );
    peer.mode.store(14, Ordering::SeqCst);
    let (status, ended) = request(
        &app,
        "member-token-1",
        "POST",
        &format!("/api/playback/{id}/heartbeat"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(
        ended["error_code"], "gateway_processing_failed",
        "the failure the session records must reach the viewer, not an expired authorization"
    );
    let (_, failed) = request(&app, "member-token-1", "GET", &path, Value::Null).await;
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["error_code"], "gateway_processing_failed");
    assert!(failed["delivery"].is_null());
    assert_eq!(
        peer.stops.load(Ordering::SeqCst),
        1,
        "the viewer the gateway ended must be released"
    );
}
#[tokio::test]
async fn source_mutation_and_remote_failures_are_closed_and_actionable() {
    let (app, peer) = setup().await;
    let source_id = source(&app);
    gateway(&app, "first", 0);
    peer.mode.store(1, Ordering::SeqCst);
    let (_, start) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        body(&source_id, "bad-url", "roku"),
    )
    .await;
    let failed = settled(&app, start["id"].as_str().unwrap()).await;
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["error_code"], "gateway_protocol_invalid");
    assert!(failed["delivery"].is_null());
    assert!(!failed.to_string().contains("foreign.invalid"));
    peer.mode.store(2, Ordering::SeqCst);
    let (_, start) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        body(&source_id, "limit", "roku"),
    )
    .await;
    let failed = settled(&app, start["id"].as_str().unwrap()).await;
    assert_eq!(failed["error_code"], "provider_connection_limit");
    assert!(failed["error"]
        .as_str()
        .unwrap()
        .contains("connection limit"));
    assert!(!failed.to_string().contains("provider-private-credential"));
    app.db
        .lock()
        .unwrap()
        .execute(
            "UPDATE addons SET manifest_url='https://changed.invalid/manifest.json' WHERE id=1",
            [],
        )
        .unwrap();
    let (status, error) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        body(&source_id, "changed", "android"),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(error["error_code"], "source_configuration_changed");
}
#[tokio::test]
async fn stopping_during_gateway_start_releases_the_late_viewer() {
    let (app, peer) = setup().await;
    let source = source(&app);
    gateway(&app, "first", 0);
    peer.mode.store(3, Ordering::SeqCst);
    let (_, start) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        body(&source, "cancel", "roku"),
    )
    .await;
    let id = start["id"].as_str().unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while peer.starts.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    request(
        &app,
        "member-token-1",
        "DELETE",
        &format!("/api/playback/{id}"),
        Value::Null,
    )
    .await;
    peer.hold.notify_one();
    tokio::time::timeout(Duration::from_secs(3), async {
        while peer.stops.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(settled(&app, id).await["status"], "released");
}

#[tokio::test]
async fn fresh_playback_skips_full_gateways_and_unassigned_provider_sources_fail_closed() {
    let (app, peer) = setup().await;
    let id = source(&app);
    gateway(&app, "first", 0);
    gateway(&app, "second", 20);
    peer.mode.store(4, Ordering::SeqCst);
    let (_, start) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        body(&id, "capacity", "roku"),
    )
    .await;
    let ready = settled(&app, start["id"].as_str().unwrap()).await;
    assert_eq!(ready["status"], "ready");
    assert_eq!(*peer.starts.lock().unwrap(), vec!["second"]);
    app.db.lock().unwrap().execute("INSERT INTO providers(id,name,url,username,password) VALUES(1,'Unassigned','http://provider.fixture.invalid','user','password')",[]).unwrap();
    {
        let db = app.db.lock().unwrap();
        let secret = app.secret_vault.as_ref().unwrap().seal(1,"xtream","1",json!({"url":"http://provider.fixture.invalid","username":"user","password":"password"}).to_string().as_bytes()).unwrap();
        db.execute(
            "INSERT INTO provider_credentials_v2 VALUES(1,1,?1)",
            [secret],
        )
        .unwrap();
        db.execute(
            "UPDATE providers SET url='',username='',password='',credentials_version=1 WHERE id=1",
            [],
        )
        .unwrap();
    }
    let scoped = app.clone().with_lease(lease());
    let (items, _) = scoped.register(
        "iptv:1",
        vec![json!({"url":"http://provider.fixture.invalid/movie"})],
        "movie",
    );
    let (_, error) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        body(items[0]["id"].as_str().unwrap(), "unassigned", "android"),
    )
    .await;
    assert_eq!(error["error_code"], "source_not_found");
}

#[tokio::test]
async fn a_gateway_with_no_advertised_room_is_still_asked_to_start_playback() {
    let (app, peer) = setup().await;
    let id = source(&app);
    gateway(&app, "first", 0);
    peer.mode.store(4, Ordering::SeqCst);
    let (_, start) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        body(&id, "no-room", "roku"),
    )
    .await;
    let ready = settled(&app, start["id"].as_str().unwrap()).await;
    assert_eq!(ready["status"], "ready", "{ready}");
    assert_eq!(*peer.starts.lock().unwrap(), vec!["first"]);
}

#[tokio::test]
async fn a_gateway_refusal_reaches_the_viewer_instead_of_a_capacity_guess() {
    let (app, peer) = setup().await;
    let id = source(&app);
    gateway(&app, "first", 0);
    peer.mode.store(16, Ordering::SeqCst);
    let (_, start) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        body(&id, "still-closing", "roku"),
    )
    .await;
    let refused = settled(&app, start["id"].as_str().unwrap()).await;
    assert_eq!(refused["status"], "failed");
    assert_eq!(refused["error_code"], "gateway_cleanup_pending");
}

#[tokio::test]
async fn gateway_lease_timings_come_from_the_gateway_and_fall_back_when_it_omits_them() {
    let (app, peer) = setup().await;
    let source = source(&app);
    gateway(&app, "first", 0);
    for (mode, renew_after, window) in [(0, 20u64, 60u64), (17, 10, 20)] {
        peer.mode.store(mode, Ordering::SeqCst);
        let (ready, issued) = crate::test_support::stamped(async {
            let (_, start) = request(
                &app,
                "member-token-1",
                "POST",
                "/api/playback",
                body(&source, &format!("timings-{mode}"), "roku"),
            )
            .await;
            settled(&app, start["id"].as_str().unwrap()).await
        })
        .await;
        assert_eq!(ready["status"], "ready", "{ready}");
        assert_eq!(
            ready["renew_after_seconds"], renew_after,
            "the gateway's renewal cadence must reach the app: {ready}"
        );
        let expires = ready["expires_at"].as_u64().unwrap() as i64 - window as i64;
        assert!(
            issued.contains(&expires),
            "the advertised {window}s lease must bound expiry: {ready}"
        );
    }
}

#[tokio::test]
async fn a_renewal_cadence_is_kept_inside_the_lease_it_renews() {
    let (app, peer) = setup().await;
    let source = source(&app);
    gateway(&app, "first", 0);
    for (mode, renew_after) in [(18, 20u64), (19, 7)] {
        peer.mode.store(mode, Ordering::SeqCst);
        let (_, start) = request(
            &app,
            "member-token-1",
            "POST",
            "/api/playback",
            body(&source, &format!("cadence-{mode}"), "roku"),
        )
        .await;
        let ready = settled(&app, start["id"].as_str().unwrap()).await;
        assert_eq!(ready["status"], "ready", "{ready}");
        assert_eq!(
            ready["renew_after_seconds"], renew_after,
            "a cadence that would reach the lease is clamped strictly inside it, and a session's own cadence wins: {ready}"
        );
    }
}

#[cfg(target_os = "linux")]
fn isolated_public_fixture_address() {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    assert_eq!(
        std::env::var("VIPTV_TEST_ISOLATED_NETWORK").as_deref(),
        Ok("container")
    );
    assert!(
        ["/.dockerenv", "/run/.containerenv"]
            .iter()
            .any(|marker| std::path::Path::new(marker).exists()),
        "never configure a host network for this fixture"
    );
    let interfaces = std::fs::read_dir("/sys/class/net")
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect::<Vec<_>>();
    assert_eq!(
        interfaces,
        vec![std::ffi::OsString::from("lo")],
        "run with --network none"
    );
    unsafe {
        let raw = libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0);
        assert!(raw >= 0);
        let socket = OwnedFd::from_raw_fd(raw);
        let mut request: libc::ifreq = std::mem::zeroed();
        for (slot, byte) in request.ifr_name.iter_mut().zip(b"lo:fixture\0") {
            *slot = *byte as libc::c_char;
        }
        for (operation, octets) in [
            (libc::SIOCSIFADDR, [11, 255, 255, 1]),
            (libc::SIOCSIFNETMASK, [255, 255, 255, 255]),
        ] {
            let address = libc::sockaddr_in {
                sin_family: libc::AF_INET as u16,
                sin_port: 0,
                sin_addr: libc::in_addr {
                    s_addr: u32::from_ne_bytes(octets),
                },
                sin_zero: [0; 8],
            };
            request.ifr_ifru.ifru_addr =
                std::ptr::read((&address as *const libc::sockaddr_in).cast::<libc::sockaddr>());
            assert_eq!(
                libc::ioctl(socket.as_raw_fd(), operation, &request),
                0,
                "isolated fixture needs CAP_NET_ADMIN"
            );
        }
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "run only in a disposable --network none container with CAP_NET_ADMIN and VIPTV_TEST_ISOLATED_NETWORK=container"]
async fn isolated_backend_gateway_real_media_lifecycle() {
    isolated_public_fixture_address();
    let binary = std::env::var("VIPTV_TEST_GATEWAY_BINARY").unwrap();
    let ffmpeg = std::env::var("VIPTV_TEST_FFMPEG").unwrap();
    let ffprobe = std::env::var("VIPTV_TEST_FFPROBE").unwrap();
    let root = tempfile::tempdir().unwrap();
    let media_file = root.path().join("fixture.mp4");
    let output = tokio::process::Command::new(&ffmpeg)
        .kill_on_drop(true)
        .args([
            "-v",
            "error",
            "-nostdin",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x180:rate=25",
            "-t",
            "3",
            "-an",
            "-c:v",
            "libx264",
            "-threads",
            "2",
            "-preset",
            "ultrafast",
            "-g",
            "25",
            "-movflags",
            "+faststart",
        ])
        .arg(&media_file)
        .output()
        .await
        .unwrap();
    assert!(output.status.success());
    let media = std::fs::read(media_file).unwrap();
    let listener = tokio::net::TcpListener::bind("11.255.255.1:0")
        .await
        .unwrap();
    let source_address = listener.local_addr().unwrap();
    let server = crate::test_support::spawn(async move {
        axum::serve(
            listener,
            Router::new().route(
                "/movie.mp4",
                axum::routing::get(move || {
                    let media = media.clone();
                    async move { media }
                }),
            ),
        )
        .await
        .unwrap();
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let bootstrap = "isolated-playback-fixture-bootstrap-key";
    let mut child = tokio::process::Command::new(binary)
        .kill_on_drop(true)
        .env("API_KEY", bootstrap)
        .env("DATA_DIR", root.path().join("state"))
        .env("BIND_ADDRESS", address.to_string())
        .env("FFMPEG_PATH", ffmpeg)
        .env("FFPROBE_PATH", ffprobe)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            assert!(child.try_wait().unwrap().is_none());
            if tokio::net::TcpStream::connect(address).await.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let network = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let issued:Value=network.post(format!("http://{address}/v1/keys")).bearer_auth(bootstrap).json(&json!({"label":"Backend lifecycle fixture","namespaces":["first"],"scopes":["capabilities","create","read","renew","release"],"quotas":{"inputs":1,"outputs":1,"viewers":5},"expires_at":null})).send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    let mut app = fixture();
    app.secret_vault = Some(Arc::new(
        crate::secret_store::Vault::from_json(
            &json!({"active":"test","keys":{"test":STANDARD.encode([7u8;32])}}).to_string(),
        )
        .unwrap(),
    ));
    app.gateway_client = client::Client::fixture(format!("http://{address}/").parse().unwrap());
    let registration=serde_json::from_value(json!({"name":"Real fixture","endpoint":"https://first.gateway.invalid/","namespace":"first","integration_key":issued["secret"]})).unwrap();
    registry::register(
        &app.db.lock().unwrap(),
        app.secret_vault.as_ref().unwrap(),
        1,
        registration,
    )
    .unwrap();
    source(&app);
    let (items, _) = app.clone().with_lease(lease()).register(
        "addon:1",
        vec![json!({"url":format!("http://{source_address}/movie.mp4")})],
        "movie",
    );
    let (status, start) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        body(items[0]["id"].as_str().unwrap(), "real-media", "roku"),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let id = start["id"].as_str().unwrap();
    let ready = tokio::time::timeout(Duration::from_secs(40), async {
        loop {
            let (_, value) = request(
                &app,
                "member-token-1",
                "GET",
                &format!("/api/playback/{id}"),
                Value::Null,
            )
            .await;
            if value["status"] != "starting" {
                return value;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(ready["status"], "ready");
    assert_eq!(ready["delivery"]["kind"], "gateway");
    let delivery = url::Url::parse(ready["delivery"]["url"].as_str().unwrap()).unwrap();
    assert_eq!(delivery.host_str(), Some("first.gateway.invalid"));
    let playlist = network
        .get(format!("http://{address}{}", delivery.path()))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(playlist.starts_with("#EXTM3U"));
    let segment = playlist
        .lines()
        .find(|line| !line.is_empty() && !line.starts_with('#'))
        .unwrap();
    let media_url = url::Url::parse(&format!("http://{address}{}", delivery.path()))
        .unwrap()
        .join(segment)
        .unwrap();
    assert!(!network
        .get(media_url)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .bytes()
        .await
        .unwrap()
        .is_empty());

    assert_eq!(
        request(
            &app,
            "member-token-1",
            "POST",
            &format!("/api/playback/{id}/heartbeat"),
            Value::Null
        )
        .await
        .0,
        StatusCode::OK
    );
    request(
        &app,
        "member-token-1",
        "DELETE",
        &format!("/api/playback/{id}"),
        Value::Null,
    )
    .await;
    assert_eq!(
        network
            .get(format!("http://{address}{}", delivery.path()))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let pid = i32::try_from(child.id().unwrap()).unwrap();
    assert!(pid > 0);
    assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
    assert!(tokio::time::timeout(Duration::from_secs(10), child.wait())
        .await
        .unwrap()
        .unwrap()
        .success());
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn torrent_progress_is_measured_scoped_and_separate_from_authority() {
    let (app, peer) = setup().await;
    gateway(&app, "first", 1);
    source(&app);
    let (cards, error) = app.clone().with_lease(lease()).register(
        "addon:1",
        vec![json!({"infoHash":"1".repeat(40),"fileIdx":0})],
        "movie",
    );
    assert!(error.is_none());
    peer.mode.store(3, Ordering::SeqCst);
    let (_, start) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        body(cards[0]["id"].as_str().unwrap(), "progress-owner", "web"),
    )
    .await;
    let id = start["id"].as_str().unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while peer.starts.lock().unwrap().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let expiry = start["expires_at"].clone();
    let path = format!("/api/playback/{id}/progress");
    let (status, stage) = request(&app, "member-token-1", "GET", &path, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(stage, json!({"stage":"fetching_metadata"}));
    assert_eq!(
        request(&app, "member-token-2", "GET", &path, Value::Null)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    let (_, pending) = request(
        &app,
        "member-token-1",
        "GET",
        &format!("/api/playback/{id}"),
        Value::Null,
    )
    .await;
    assert!(pending["expires_at"].as_u64().unwrap() <= expiry.as_u64().unwrap());
    peer.hold.notify_one();
    assert_eq!(settled(&app, id).await["status"], "ready");
    assert_eq!(
        request(&app, "member-token-1", "GET", &path, Value::Null)
            .await
            .1,
        json!({"stage":"buffering"})
    );
    request(
        &app,
        "member-token-1",
        "DELETE",
        &format!("/api/playback/{id}"),
        Value::Null,
    )
    .await;
    assert_ne!(
        request(&app, "member-token-1", "GET", &path, Value::Null)
            .await
            .0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn decoder_start_brokers_frames_without_renewing_or_bypassing_source_authority() {
    let (app, peer) = setup().await;
    gateway(&app, "first", 0);
    source(&app);
    let (sources, _) = app.clone().with_lease(lease()).register(
        "addon:1",
        vec![json!({"url":"magnet:?xt=urn:btih:1111111111111111111111111111111111111111"})],
        "movie",
    );
    let source = sources[0]["id"].as_str().unwrap();
    let input = body(source, "decoder-start", "web");
    let (status, start) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback-decoder-start",
        input.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let id = start["id"].as_str().unwrap();
    let ready = settled(&app, id).await;
    assert_eq!(ready["status"], "ready", "{ready}");
    let authority = app.gateway_playbacks.frame_authority_facts(id);
    assert!(authority.2);
    let path = format!("/api/playback/{id}/first-frame");
    for _ in 0..2 {
        assert_eq!(
            request(&app, "member-token-1", "POST", &path, json!({}))
                .await
                .0,
            StatusCode::OK
        );
    }
    assert_eq!(peer.frames.lock().unwrap().len(), 2);
    assert_eq!(app.gateway_playbacks.frame_authority_facts(id), authority);
    assert_eq!(
        request(&app, "member-token-1", "POST", "/api/playback", input)
            .await
            .0,
        StatusCode::CONFLICT
    );
    let before = peer.frames.lock().unwrap().len();
    assert_eq!(
        request(&app, "member-token-1", "POST", &path, json!({"frame":true}))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    app.db
        .lock()
        .unwrap()
        .execute("UPDATE addons SET enabled=0 WHERE id=1", [])
        .unwrap();
    assert_ne!(
        request(&app, "member-token-1", "POST", &path, json!({}))
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(peer.frames.lock().unwrap().len(), before);
}

#[tokio::test]
async fn first_frame_waits_for_a_gateway_viewer_that_is_not_ready_yet() {
    let (app, peer) = setup().await;
    gateway(&app, "first", 0);
    source(&app);
    let (sources, _) = app.clone().with_lease(lease()).register(
        "addon:1",
        vec![json!({"url":"magnet:?xt=urn:btih:1111111111111111111111111111111111111111"})],
        "movie",
    );
    let source = sources[0]["id"].as_str().unwrap();
    peer.mode.store(12, Ordering::SeqCst);
    let (status, start) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback-decoder-start",
        body(source, "first-frame-wait", "web"),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let id = start["id"].as_str().unwrap().to_owned();
    assert_eq!(settled(&app, &id).await["status"], "ready");
    let (status, value) = request(
        &app,
        "member-token-1",
        "POST",
        &format!("/api/playback/{id}/first-frame"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(peer.frames.lock().unwrap().len(), 3);
    assert_eq!(peer.stops.load(Ordering::SeqCst), 0);
    assert_eq!(settled(&app, &id).await["status"], "ready");
}

#[tokio::test]
async fn first_frame_that_stays_not_ready_keeps_the_playback_alive() {
    let (app, peer) = setup().await;
    gateway(&app, "first", 0);
    source(&app);
    let (sources, _) = app.clone().with_lease(lease()).register(
        "addon:1",
        vec![json!({"url":"magnet:?xt=urn:btih:1111111111111111111111111111111111111111"})],
        "movie",
    );
    let source = sources[0]["id"].as_str().unwrap();
    peer.mode.store(12, Ordering::SeqCst);
    let (status, start) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback-decoder-start",
        body(source, "first-frame-retry", "web"),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let id = start["id"].as_str().unwrap().to_owned();
    assert_eq!(settled(&app, &id).await["status"], "ready");
    peer.mode.store(13, Ordering::SeqCst);
    let (status, value) = request(
        &app,
        "member-token-1",
        "POST",
        &format!("/api/playback/{id}/first-frame"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{value}");
    assert_eq!(value["error_code"], "playback_starting");
    assert_eq!(peer.stops.load(Ordering::SeqCst), 0);
    assert_eq!(settled(&app, &id).await["status"], "ready");
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "POST",
            &format!("/api/playback/{id}/heartbeat"),
            json!({})
        )
        .await
        .0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn decoder_start_refuses_gateway_without_frame_protocol_before_source_create() {
    let (app, peer) = setup().await;
    gateway(&app, "first", 0);
    source(&app);
    let (sources, _) = app.clone().with_lease(lease()).register(
        "addon:1",
        vec![json!({"url":"magnet:?xt=urn:btih:1111111111111111111111111111111111111111"})],
        "movie",
    );
    peer.mode.store(8, Ordering::SeqCst);
    let (_, start) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback-decoder-start",
        body(
            sources[0]["id"].as_str().unwrap(),
            "unsupported-ack",
            "roku",
        ),
    )
    .await;
    let failed = settled(&app, start["id"].as_str().unwrap()).await;
    assert_eq!(failed["error_code"], "delivery_unsupported");
    assert!(peer.starts.lock().unwrap().is_empty());
}

#[path = "playback_android_tv_tests.rs"]
mod android_tv_tests;
#[path = "playback_resume_tests.rs"]
mod resume_tests;

#[path="discovery_cancel_tests.rs"]
mod discovery_cancel_tests;

#[path = "playback_caption_tests.rs"]
mod caption_tests;

#[path = "playback_segment_tests.rs"]
mod segment_tests;

#[path = "playback_required_audio_tests.rs"]
mod required_audio_tests;

#[path = "playback_grant_refresh_tests.rs"]
mod grant_refresh_tests;
#[path = "playback_handover_tests.rs"]
mod handover_tests;
#[path = "playback_failure_tests.rs"]
mod failure_tests;
#[path = "playback_cast_tests.rs"]
mod cast_tests;

#[tokio::test]
async fn next_episode_action_follows_the_profile_preference() {
    let (app, _peer) = setup().await;
    gateway(&app, "first", 0);
    let source = source(&app);
    {
        let mut streams = app.streams.lock().unwrap();
        let entry = streams.get_mut(&source).unwrap();
        entry.media_id = Some("fixture-series-episode".into());
        entry.kind = "series".into();
        entry.exact_vod = Some(crate::app_state::ExactVod {
            title: "Fixture show".into(),
            series: Some("Fixture show".into()),
            season: Some(1),
            episode: Some(2),
        });
    }
    let (_, admission) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        body(&source, "next-episode-pref-default", "roku"),
    )
    .await;
    let ready = settled(&app, admission["id"].as_str().unwrap_or_else(|| panic!("admission: {admission}"))).await;
    assert_eq!(ready["actions"]["next_episode"], true, "{ready}");

    let (_, mut prefs) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/profiles/1/preferences",
        Value::Null,
    )
    .await;
    let revision = prefs["revision"].as_u64().unwrap();
    prefs["preferences"]["next_episode_button"] = json!(false);
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "PUT",
            "/api/profiles/1/preferences",
            json!({"revision": revision, "preferences": prefs["preferences"]})
        )
        .await
        .0,
        StatusCode::OK
    );
    let (_, admission) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        body(&source, "next-episode-pref-off", "roku"),
    )
    .await;
    let ready = settled(&app, admission["id"].as_str().unwrap()).await;
    assert_eq!(ready["actions"]["next_episode"], false, "{ready}");
    assert_eq!(ready["actions"]["episodes"], true, "{ready}");
}

fn prepared_body(source: &str, id: &str, platform: &str) -> Value {
    let mut value = body(source, id, platform);
    value["prepare"] = json!(true);
    value
}

async fn heartbeat(app: &App, id: &str) -> (StatusCode, Value) {
    request(
        app,
        "member-token-1",
        "POST",
        &format!("/api/playback/{id}/heartbeat"),
        Value::Null,
    )
    .await
}

async fn promote(app: &App, id: &str, body: Value) -> (StatusCode, Value) {
    request(
        app,
        "member-token-1",
        "POST",
        &format!("/api/playback/{id}/promote"),
        body,
    )
    .await
}

async fn prepared(app: &App, stream: &str, id: &str, platform: &str) -> String {
    let (status, prepared) = request(
        app,
        "member-token-1",
        "POST",
        "/api/playback",
        prepared_body(stream, id, platform),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{prepared}");
    prepared["id"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn prepared_delivery_admits_a_second_stream_without_a_viewer_until_it_replaces_the_playing_one() {
    let (app, peer) = setup().await;
    gateway(&app, "first", 1);
    let stream = source(&app);
    let (status, admission) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        body(&stream, "playing", "roku"),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{admission}");
    let playing = admission["id"].as_str().unwrap().to_owned();
    assert_eq!(settled(&app, &playing).await["status"], "ready");
    assert_eq!(peer.events(), vec!["create:viewer_1"]);

    let (status, prepared) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        prepared_body(&stream, "prepared", "roku"),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{prepared}");
    let id = prepared["id"].as_str().unwrap().to_owned();
    assert_ne!(id, playing);
    assert_eq!(prepared["status"], "prepared");
    assert_eq!(prepared["delivery"], Value::Null);
    assert_eq!(prepared["live"], false);
    assert_eq!(
        prepared["plan"],
        json!({"kind":"gateway","position":0.0,"live":false})
    );
    assert_eq!(prepared["renew_after_seconds"], 20);
    assert!(prepared["expires_at"].as_u64().unwrap() > crate::util::now() as u64);
    assert_eq!(peer.events(), vec!["create:viewer_1"]);
    assert_eq!(settled(&app, &playing).await["status"], "ready");

    let (status, renewed) = heartbeat(&app, &id).await;
    assert_eq!(status, StatusCode::OK, "{renewed}");
    assert_eq!(renewed["status"], "prepared");
    assert_eq!(peer.events(), vec!["create:viewer_1"]);

    let (status, promoted) = promote(&app, &id, json!({"replaces": playing})).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{promoted}");
    let ready = settled(&app, &id).await;
    assert_eq!(ready["status"], "ready", "{ready}");
    assert_eq!(ready["delivery"]["kind"], "gateway");
    assert!(ready.get("plan").is_none(), "{ready}");
    assert_eq!(
        peer.events(),
        vec![
            "create:viewer_1".to_owned(),
            "delete:viewer_1".to_owned(),
            "create:viewer_2".to_owned()
        ]
    );
    assert_eq!(settled(&app, &playing).await["status"], "released");
}

#[tokio::test]
async fn prepared_delivery_holds_no_provider_slot_so_promotion_replaces_the_playing_stream_without_a_second_connection(
) {
    let (app, _peer) = setup().await;
    let stream = live_source_fixture(&app).await;
    let (status, admission) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        body(&stream, "live-playing", "android"),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{admission}");
    let playing = admission["id"].as_str().unwrap().to_owned();
    let ready = settled(&app, &playing).await;
    assert_eq!(ready["status"], "ready", "{ready}");
    assert_eq!(ready["delivery"]["kind"], "direct");

    let (status, second) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        body(&stream, "live-second", "android"),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{second}");
    let second = settled(&app, second["id"].as_str().unwrap()).await;
    assert_eq!(second["status"], "failed", "{second}");
    assert_eq!(second["error_code"], "provider_connection_limit");

    let (status, prepared) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        prepared_body(&stream, "live-prepared", "android"),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{prepared}");
    let id = prepared["id"].as_str().unwrap().to_owned();
    assert_eq!(prepared["plan"]["kind"], "direct");

    let (status, promoted) = promote(&app, &id, json!({"replaces": playing})).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{promoted}");
    let ready = settled(&app, &id).await;
    assert_eq!(ready["status"], "ready", "{ready}");
    assert_eq!(ready["delivery"]["kind"], "direct");
    assert_eq!(settled(&app, &playing).await["status"], "released");
}

#[tokio::test]
async fn promotion_without_releasing_the_playing_stream_fails_closed_on_the_provider_limit() {
    let (app, _peer) = setup().await;
    let stream = live_source_fixture(&app).await;
    let (status, admission) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        body(&stream, "live-playing", "android"),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{admission}");
    let playing = admission["id"].as_str().unwrap().to_owned();
    assert_eq!(settled(&app, &playing).await["status"], "ready");

    let (status, prepared) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        prepared_body(&stream, "live-prepared", "android"),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{prepared}");
    let id = prepared["id"].as_str().unwrap().to_owned();

    let (status, promoted) = promote(&app, &id, Value::Null).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{promoted}");
    let failed = settled(&app, &id).await;
    assert_eq!(failed["status"], "failed", "{failed}");
    assert_eq!(failed["error_code"], "provider_connection_limit");
    assert_eq!(settled(&app, &playing).await["status"], "ready");
}

#[tokio::test]
async fn released_or_expired_preparation_never_touches_the_playing_playback() {
    let (app, peer) = setup().await;
    gateway(&app, "first", 1);
    let stream = source(&app);
    let (status, admission) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        body(&stream, "playing", "roku"),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{admission}");
    let playing = admission["id"].as_str().unwrap().to_owned();
    assert_eq!(settled(&app, &playing).await["status"], "ready");

    let released = prepared(&app, &stream, "released", "roku").await;
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "DELETE",
            &format!("/api/playback/{released}"),
            Value::Null,
        )
        .await
        .1,
        json!({"ok":true})
    );
    let (status, gone) = promote(&app, &released, json!({"replaces": playing})).await;
    assert_ne!(status, StatusCode::ACCEPTED, "{gone}");
    assert_eq!(gone["error_code"], "playback_expired");
    assert_eq!(peer.events(), vec!["create:viewer_1"]);

    let expired = prepared(&app, &stream, "expired", "roku").await;
    app.gateway_playbacks.lapse_lease(&expired);
    let (status, gone) = promote(&app, &expired, json!({"replaces": playing})).await;
    assert_ne!(status, StatusCode::ACCEPTED, "{gone}");
    assert_eq!(gone["error_code"], "playback_expired");
    assert_eq!(peer.events(), vec!["create:viewer_1"]);
    assert_eq!(settled(&app, &playing).await["status"], "ready");

    let repeated = prepared(&app, &stream, "repeated", "roku").await;
    let (status, promoted) = promote(&app, &repeated, json!({"replaces": playing})).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{promoted}");
    assert_eq!(settled(&app, &repeated).await["status"], "ready");
    let (status, repeated) = promote(&app, &repeated, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{repeated}");
    assert_eq!(repeated["status"], "ready");
}

#[tokio::test]
async fn preparation_rejects_requests_it_cannot_hand_over() {
    let (app, peer) = setup().await;
    gateway(&app, "first", 1);
    let stream = source(&app);
    for (name, body, code) in [
        (
            "replacement",
            json!({"request_id":"prepare-replacement","stream_id":stream,"client":{"platform":"roku","can_play_direct":true,"max_width":3840,"max_height":2160,"video_codecs":["h264"],"audio_codecs":["aac"]},"prepare":true,"replace_source":{"playback_id":"other","observed_position":12.0}}),
            "invalid_playback_request",
        ),
        (
            "decoder",
            json!({"request_id":"prepare-decoder","stream_id":stream,"client":{"platform":"roku","can_play_direct":true,"max_width":3840,"max_height":2160,"video_codecs":["h264"],"audio_codecs":["aac"]},"prepare":true}),
            "invalid_playback_request",
        ),
    ] {
        let path = if name == "decoder" {
            "/api/playback-decoder-start"
        } else {
            "/api/playback"
        };
        let (status, response) = request(&app, "member-token-1", "POST", path, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name}: {response}");
        assert_eq!(response["error_code"], code, "{name}: {response}");
    }
    let mut prepared = Vec::new();
    for index in 0..5 {
        let (status, response) = request(
            &app,
            "member-token-1",
            "POST",
            "/api/playback",
            prepared_body(&stream, &format!("prepared-{index}"), "roku"),
        )
        .await;
        if index < 4 {
            assert_eq!(status, StatusCode::CREATED, "{response}");
            prepared.push(response["id"].as_str().unwrap().to_owned());
        } else {
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{response}");
            assert_eq!(response["error_code"], "playback_capacity");
        }
    }
    request(
        &app,
        "member-token-1",
        "DELETE",
        &format!("/api/playback/{}", prepared[0]),
        Value::Null,
    )
    .await;
    let (status, response) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        prepared_body(&stream, "prepared-5", "roku"),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{response}");
    assert!(peer.events().is_empty());
}

#[tokio::test]
async fn an_abandoned_preparation_is_expired_by_the_lease_sweep() {
    let (app, peer) = setup().await;
    gateway(&app, "first", 1);
    let stream = source(&app);
    let id = prepared(&app, &stream, "abandoned", "roku").await;
    app.gateway_playbacks.lapse_lease(&id);
    let state = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let state = app
                .gateway_playbacks
                .prepared_state(&id)
                .unwrap_or_else(|| panic!("playback fixture missing"));
            if state.0 != "prepared" {
                return state;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(state, ("expired", false));
    assert!(peer.events().is_empty());
}

#[tokio::test]
async fn roku_live_never_requests_demuxed_receiver_audio() {
    let (app, peer) = setup().await;
    gateway(&app, "first", 1);
    let source = live_source_fixture(&app).await;
    let (status, start) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        json!({
            "request_id": "roku-live-demux",
            "stream_id": source,
            "client": {
                "platform": "roku",
                "can_play_direct": true,
                "containers": ["hls_fmp4", "mp4"],
                "video": [
                    {"codec": "h264", "max_height": 1080},
                    {"codec": "hevc", "max_height": 2160, "ten_bit": true, "hdr": ["hdr10"]}
                ],
                "audio_codecs": ["aac", "ac3", "eac3"]
            },
            "position": 0
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{start}");
    let ready = settled(&app, start["id"].as_str().unwrap()).await;
    assert_eq!(ready["status"], "ready", "{ready}");
    assert_eq!(ready["delivery"]["kind"], "gateway", "{ready}");
    let outputs = peer.outputs.lock().unwrap();
    let output = outputs.last().unwrap();
    assert!(
        output.get("receiver").is_none() || output["receiver"]["demuxed_audio"] != true,
        "live streams must stay on the standard gateway HLS: {output}"
    );
}

#[tokio::test]
async fn gateway_fallback_returns_delivery_unsupported_when_h264_or_aac_omitted() {
    let (app, peer) = setup().await;
    gateway(&app, "first", 0);
    let source = source(&app);
    for (req_id, video, audio) in [
        ("missing-h264", json!(["hevc"]), json!(["aac"])),
        ("missing-aac", json!(["h264"]), json!(["ac3"])),
    ] {
        let mut input = body(&source, req_id, "web");
        input["force_gateway"] = json!(true);
        input["client"]["video_codecs"] = video;
        input["client"]["audio_codecs"] = audio;
        let (status, start) = request(&app, "member-token-1", "POST", "/api/playback", input).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{start}");
        let failed = settled(&app, start["id"].as_str().unwrap()).await;
        assert_eq!(failed["status"], "failed", "{failed}");
        assert_eq!(failed["error_code"], "delivery_unsupported", "{failed}");
    }
    assert!(peer.outputs.lock().unwrap().is_empty());
}

#[tokio::test]
async fn roku_live_https_without_media_evidence_is_inspected() {
    let (app, peer) = setup().await;
    gateway(&app, "first", 1);
    let source = live_source_fixture(&app).await;
    app.streams
        .lock()
        .unwrap()
        .get_mut(&source)
        .unwrap()
        .url = "https://fixture.invalid/live.m3u8".into();
    let (status, start) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        json!({
            "request_id": "roku-live-inspected-https",
            "stream_id": source,
            "client": {
                "platform": "roku",
                "can_play_direct": true,
                "containers": ["hls_fmp4", "hls_ts", "mp4"],
                "video": [{"codec": "h264", "max_height": 1080}],
                "audio_codecs": ["aac", "ac3"]
            },
            "position": 0
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{start}");
    let ready = settled(&app, start["id"].as_str().unwrap()).await;
    assert_eq!(ready["status"], "ready", "{ready}");
    assert_eq!(ready["delivery"]["kind"], "gateway", "{ready}");
    assert_eq!(ready["delivery"]["live"], true);
    assert_eq!(
        peer.inputs.lock().unwrap()[0]["url"],
        "https://fixture.invalid/live.m3u8",
        "{ready}"
    );
    let outputs = peer.outputs.lock().unwrap();
    assert_eq!(outputs[0]["protocol"], "hls");
    assert_eq!(outputs[0]["audio_policy"], "stereo_aac");
    assert_eq!(app.direct_probe.resolves.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_restarted_registry_answers_playback_not_found_and_admits_a_fresh_request_at_the_current_position() {
    let (mut app, peer) = setup().await;
    let first = gateway(&app, "first", 0);
    let stream = source(&app);
    let (status, admission) = request(&app, "member-token-1", "POST", "/api/playback", body(&stream, "before-restart", "roku")).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{admission}");
    let id = admission["id"].as_str().unwrap().to_owned();
    assert_eq!(settled(&app, &id).await["status"], "ready");

    let previous = std::mem::replace(&mut app.gateway_playbacks, playback::Registry::new(app.db.clone()));
    let _previous_sweeps = previous.pause_sweeps().await;

    let probes = [
        ("POST", format!("/api/playback/{id}/heartbeat"), Value::Null),
        ("POST", format!("/api/playback/{id}/heartbeat"), json!({"gateway_id":first,"viewer_id":"viewer_1","namespace":"first"})),
        ("GET", format!("/api/playback/{id}"), Value::Null),
        ("GET", format!("/api/playback/{id}/progress"), Value::Null),
        ("POST", format!("/api/playback/{id}/first-frame"), json!({})),
        ("POST", format!("/api/playback/{id}/promote"), Value::Null),
        ("GET", format!("/api/playback/{id}/segments"), Value::Null),
        ("GET", format!("/api/playback/{id}/subtitle-sync"), Value::Null),
    ];
    for (method, path, payload) in probes {
        let (status, value) = request(&app, "member-token-1", method, &path, payload).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {path}: {value}");
        assert_eq!(value["error_code"], "playback_not_found", "{method} {path}: {value}");
    }
    let (status, _) = request(&app, "member-token-1", "DELETE", &format!("/api/playback/{id}"), Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(peer.stops.load(Ordering::SeqCst), 0);
    assert_eq!(peer.starts.lock().unwrap().len(), 1);

    let (status, replayed) = request(&app, "member-token-1", "POST", "/api/playback", body(&stream, "before-restart", "roku")).await;
    assert_eq!(replayed["error_code"], "playback_expired", "{status} {replayed}");
    assert_eq!(peer.starts.lock().unwrap().len(), 1);

    let mut readmission = body(&stream, "after-restart", "roku");
    readmission["position"] = json!(412.5);
    let (status, readmitted) = request(&app, "member-token-1", "POST", "/api/playback", readmission).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{readmitted}");
    let readmitted = readmitted["id"].as_str().unwrap();
    assert_ne!(readmitted, id);
    let ready = settled(&app, readmitted).await;
    assert_eq!(ready["status"], "ready", "{ready}");
    assert_eq!(ready["delivery"]["timeline_offset_seconds"], 412.5, "{ready}");
    assert_eq!(peer.starts.lock().unwrap().len(), 2);
    let (status, _) = request(&app, "member-token-1", "POST", &format!("/api/playback/{readmitted}/heartbeat"), Value::Null).await;
    assert_eq!(status, StatusCode::OK);
}

async fn gateway_playback_ended_by(change: fn(&App, &str), sweeper: bool) -> Vec<(StatusCode, Value)> {
    let (app, _peer) = setup().await;
    let gateway_id = gateway(&app, "first", 0);
    let source = source(&app);
    let (_, start) = request(&app, "member-token-1", "POST", "/api/playback", body(&source, "ended", "roku")).await;
    let id = start["id"].as_str().unwrap().to_owned();
    assert_eq!(settled(&app, &id).await["status"], "ready");
    let sweeps = if sweeper { None } else { Some(app.gateway_playbacks.pause_sweeps().await) };
    change(&app, &gateway_id);
    if sweeper {
        app.gateway_playbacks.swept(&id).await;
    }
    let path = format!("/api/playback/{id}");
    let heartbeat = request(&app, "member-token-1", "POST", &format!("{path}/heartbeat"), Value::Null).await;
    let poll = request(&app, "member-token-1", "GET", &path, Value::Null).await;
    drop(sweeps);
    [heartbeat, poll].into_iter().map(|(status, value)| (status, value["error_code"].clone())).collect()
}
#[tokio::test]
async fn gateway_playback_ended_by_the_sweeper_reports_the_request_path_reason() {
    let remove_gateway: fn(&App, &str) = |app, gateway| {
        registry::update(&app.db.lock().unwrap(), 1, gateway, serde_json::from_value(json!({"enabled":false})).unwrap()).unwrap();
    };
    let revoke_source: fn(&App, &str) = |app, _| {
        app.db.lock().unwrap().execute("UPDATE addons SET enabled=0 WHERE id=1", []).unwrap();
    };
    for (change, code) in [(remove_gateway, "gateway_not_found"), (revoke_source, "source_not_found")] {
        let requested = gateway_playback_ended_by(change, false).await;
        assert_eq!(requested[0].1, code, "{requested:?}");
        assert_eq!(gateway_playback_ended_by(change, true).await, requested);
    }
}
