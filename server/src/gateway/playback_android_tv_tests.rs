use super::*;
use crate::app_state::StreamMediaFacts;
use axum::{
    body::{to_bytes, Body},
    http::Request,
};
use tower::ServiceExt;

const ANDROID_TV_IDENTITIES: [(&str, Option<&str>); 2] =
    [("android_tv", None), ("android", Some("android-tv/0.1.2589+b006f28"))];

async fn submit(app: &App, client: Option<&str>, input: Value) -> (StatusCode, Value) {
    let mut post = Request::post("/api/playback")
        .header("authorization", "Bearer member-token-1")
        .header("content-type", "application/json");
    if let Some(client) = client {
        post = post.header("x-viptv-client", client);
    }
    let response = crate::router(app.clone())
        .oneshot(post.body(Body::from(input.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 16384).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}
fn hdr_tv_body(source: &str, id: &str, platform: &str) -> Value {
    json!({"request_id":id,"stream_id":source,"position":0,"client":{
        "platform":platform,"can_play_direct":true,"supports_required_audio_index":true,
        "containers":["hls_fmp4","hls_ts"],
        "video":[
            {"codec":"h264","max_width":3840,"max_height":2160,"max_level":51},
            {"codec":"hevc","max_width":3840,"max_height":2160,"max_level":153,"ten_bit":true,"hdr":["hdr10","hlg"]}
        ],
        "audio_codecs":["aac","ac3","eac3"]
    }})
}
fn facts(video: &str, height: u32, audio: &[&str]) -> StreamMediaFacts {
    StreamMediaFacts {
        video_codec: Some(video.into()),
        height: Some(height),
        audio_codecs: audio.iter().map(|codec| (*codec).to_owned()).collect(),
        ..Default::default()
    }
}
fn described(app: &App, facts: StreamMediaFacts) -> String {
    let source = source(app);
    app.streams.lock().unwrap().get_mut(&source).unwrap().media_facts = facts;
    source
}
async fn play(app: &App, client: Option<&str>, input: Value) -> Value {
    let (status, start) = submit(app, client, input).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{start}");
    settled(app, start["id"].as_str().unwrap()).await
}
fn untouched(peer: &Peer) -> bool {
    peer.capability_checks.load(Ordering::SeqCst) == 0 && peer.events().is_empty()
}

#[tokio::test]
async fn sources_labelled_as_playable_go_to_the_player_without_asking_the_gateway() {
    let hdr = StreamMediaFacts {
        video_ten_bit: true,
        hdr_formats: vec!["hdr10".into()],
        ..facts("hevc", 2160, &["eac3"])
    };
    for (platform, client) in ANDROID_TV_IDENTITIES {
        for (name, facts) in [
            ("1080p H.264", facts("h264", 1080, &["aac"])),
            ("1080p x265", facts("x265", 1080, &["eac3"])),
            ("4K HDR10", hdr.clone()),
            ("two playable tracks", facts("avc", 1080, &["ac3", "aac"])),
        ] {
            for mode in [None, Some(GATEWAY_HEALTHY), Some(GATEWAY_KEY_REJECTED)] {
                let (app, peer) = setup().await;
                if let Some(mode) = mode {
                    gateway(&app, "first", 1);
                    peer.mode.store(mode, Ordering::SeqCst);
                }
                let source = described(&app, facts.clone());
                let mut input = hdr_tv_body(&source, "tv-native-first", platform);
                input["position"] = json!(31.5);
                let ready = play(&app, client, input).await;
                assert_eq!(ready["status"], "ready", "{platform} {name} {mode:?}: {ready}");
                assert_eq!(ready["delivery"]["kind"], "direct", "{platform} {name} {mode:?}: {ready}");
                assert_eq!(ready["delivery"]["position"], 31.5);
                assert!(untouched(&peer), "{platform} {name} {mode:?}");
            }
        }
    }
}

#[tokio::test]
async fn real_release_names_go_to_the_player_without_asking_the_gateway() {
    let (app, peer) = setup().await;
    let _ = source(&app);
    gateway(&app, "first", 1);
    let releases = [
        "Movie.2024.1080p.WEB-DL.DDP5.1.H.264-GRP.mkv",
        "Movie.2024.2160p.WEB-DL.DDP5.1.HDR.H.265-GRP.mkv",
    ];
    let raw = releases
        .iter()
        .enumerate()
        .map(|(index, title)| json!({"url":format!("http://source.fixture.invalid/{index}.mkv"),"name":"Fixture","title":title}))
        .collect();
    let (streams, error) = app.clone().with_lease(lease()).register("addon:1", raw, "movie");
    assert!(error.is_none(), "{error:?}");
    for (index, stream) in streams.iter().enumerate() {
        let input = hdr_tv_body(stream["id"].as_str().unwrap(), &format!("tv-label-{index}"), "android");
        let ready = play(&app, ANDROID_TV_IDENTITIES[1].1, input).await;
        assert_eq!(ready["delivery"]["kind"], "direct", "{}: {ready}", releases[index]);
    }
    assert!(untouched(&peer));
}

#[tokio::test]
async fn incomplete_labels_never_send_a_native_source_to_the_gateway() {
    let dolby_vision = StreamMediaFacts {
        video_ten_bit: true,
        hdr_formats: vec!["dv".into()],
        ..facts("hevc", 2160, &["eac3"])
    };
    for (platform, client) in ANDROID_TV_IDENTITIES {
        for (name, facts) in [
            ("nothing known", StreamMediaFacts::default()),
            ("audio unknown", facts("h264", 1080, &[])),
            ("resolution unknown", StreamMediaFacts { height: None, ..facts("h264", 1080, &["aac"]) }),
            ("video unknown", StreamMediaFacts { video_codec: None, ..facts("h264", 1080, &["aac"]) }),
            ("Dolby Vision with an unlisted base layer", dolby_vision.clone()),
        ] {
            let (app, peer) = setup().await;
            gateway(&app, "first", 1);
            let source = described(&app, facts);
            let ready = play(&app, client, hdr_tv_body(&source, "tv-uncertain", platform)).await;
            assert_eq!(ready["delivery"]["kind"], "direct", "{platform} {name}: {ready}");
            assert!(untouched(&peer));
        }
    }
}

#[tokio::test]
async fn unlabelled_sources_play_natively_when_no_gateway_can_inspect_them() {
    for (platform, client) in ANDROID_TV_IDENTITIES {
        for mode in [
            None,
            Some(GATEWAY_KEY_REJECTED),
            Some(GATEWAY_SCOPES_MISSING),
            Some(GATEWAY_DOWN),
            Some(GATEWAY_CACHE_FULL),
        ] {
            let (app, peer) = setup().await;
            if let Some(mode) = mode {
                gateway(&app, "first", 1);
                peer.mode.store(mode, Ordering::SeqCst);
            }
            let source = described(&app, StreamMediaFacts::default());
            let ready = play(&app, client, hdr_tv_body(&source, "tv-uninspected", platform)).await;
            assert_eq!(ready["status"], "ready", "{platform} {mode:?}: {ready}");
            assert_eq!(ready["delivery"]["kind"], "direct", "{platform} {mode:?}: {ready}");
            assert_eq!(ready["delivery"]["url"], "http://source.fixture.invalid/movie.mp4");
        }
    }
}

#[tokio::test]
async fn tv_web_gateway_refusals_are_final() {
    let mut outcomes = Vec::new();
    let expected = [
        (SOURCE_CONNECTION_LIMIT, json!("provider_connection_limit"), 0),
        (INPUT_CLEANUP_PENDING, json!("gateway_cleanup_pending"), 0),
        (VIDEO_ENCODERS_FULL, json!("gateway_encoder_capacity"), 0),
        (MPEG_TS_RECEIVER_VIDEO_ENCODE, json!("delivery_unsupported"), 0),
    ];
    for (mode, _, _) in &expected {
        let (app, peer) = setup().await;
        gateway(&app, "first", 1);
        peer.mode.store(*mode, Ordering::SeqCst);
        let source = described(&app, StreamMediaFacts::default());
        let mut input = hdr_tv_body(&source, "tv-verdict", "webos");
        input["client"]["video"] = json!([{"codec":"h264","max_height":720,"max_level":31}]);
        let failed = play(&app, None, input).await;
        assert_eq!(peer.starts.lock().unwrap().len(), 1, "{mode}: {failed}");
        outcomes.push((*mode, failed["error_code"].clone(), app.direct_probe.resolves.load(Ordering::SeqCst)));
    }
    assert_eq!(outcomes, expected);
}

#[tokio::test]
async fn a_malformed_gateway_answer_is_final_once_a_session_was_requested() {
    let mut outcomes = Vec::new();
    let expected = [
        (MALFORMED_CAPABILITIES, 0, Value::Null, json!("gateway_protocol_invalid")),
        (MALFORMED_SESSION, 1, Value::Null, json!("gateway_protocol_invalid")),
        (FOREIGN_MEDIA_URL, 1, Value::Null, json!("gateway_protocol_invalid")),
    ];
    for (mode, _, _, _) in &expected {
        let (app, peer) = setup().await;
        gateway(&app, "first", 1);
        peer.mode.store(*mode, Ordering::SeqCst);
        let source = described(&app, StreamMediaFacts::default());
        let settled = play(&app, None, hdr_tv_body(&source, "tv-malformed", "webos")).await;
        let requested = peer.starts.lock().unwrap().len();
        outcomes.push((*mode, requested, settled["delivery"]["kind"].clone(), settled["error_code"].clone()));
    }
    assert_eq!(outcomes, expected);
}

#[tokio::test]
async fn release_labels_do_not_override_local_decoding() {
    for (platform, client) in ANDROID_TV_IDENTITIES {
        for facts in [
            facts("av1", 4320, &["dts"]),
            facts("h264", 1080, &["truehd", "aac"]),
            facts("hevc", 2160, &["aac", "truehd"]),
            StreamMediaFacts { dv_only: true, ..facts("hevc", 2160, &["eac3"]) },
        ] {
            let (app, peer) = setup().await;
            gateway(&app, "first", 1);
            let source = described(&app, facts);
            let ready = play(&app, client, hdr_tv_body(&source, "tv-limits", platform)).await;
            assert_eq!(ready["delivery"]["kind"], "direct", "{platform}: {ready}");
            assert!(untouched(&peer));
        }
    }
}

#[tokio::test]
async fn explicit_server_work_cannot_override_native_playback() {
    for (field, value) in [
        ("force_gateway", json!(true)),
        ("conversion", json!("audio")),
        ("conversion", json!("video")),
        ("conversion", json!("audio_video")),
        ("audio_track", json!(2)),
        ("subtitle_track", json!(3)),
    ] {
        for (platform, client) in ANDROID_TV_IDENTITIES {
            let (app, peer) = setup().await;
            peer.mode.store(MPEG_TS_RECEIVER_CAPABILITY, Ordering::SeqCst);
            let source = described(&app, facts("h264", 1080, &["aac"]));
            let mut input = hdr_tv_body(&source, "tv-explicit-alone", platform);
            input[field] = value.clone();
            gateway(&app, "first", 1);
            let (status, refused) = submit(&app, client, input).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{field}: {refused}");
            assert_eq!(refused["error_code"], "invalid_playback_request");
            assert!(untouched(&peer));
            assert_eq!(app.direct_probe.resolves.load(Ordering::SeqCst), 0);
        }
    }
}

#[tokio::test]
async fn a_required_track_is_named_when_every_track_is_playable() {
    for supported in [true, false] {
        let (app, peer) = setup().await;
        gateway(&app, "first", 1);
        let source = described(&app, facts("h264", 1080, &["eac3", "aac"]));
        app.streams.lock().unwrap().get_mut(&source).unwrap().required_audio_index = Some(1);
        let mut input = hdr_tv_body(&source, "tv-required-track", "android");
        input["client"]["supports_required_audio_index"] = json!(supported);
        if supported {
            let ready = play(&app, ANDROID_TV_IDENTITIES[1].1, input).await;
            assert_eq!(ready["delivery"]["kind"], "direct", "{ready}");
            assert_eq!(ready["delivery"]["required_audio_index"], 1);
        } else {
            let (status, error) = submit(&app, ANDROID_TV_IDENTITIES[1].1, input).await;
            assert_eq!(status, StatusCode::NOT_ACCEPTABLE);
            assert_eq!(error["error_code"], "delivery_unsupported");
        }
        assert!(untouched(&peer));
    }
}

#[tokio::test]
async fn prepared_playback_keeps_the_native_plan() {
    for (platform, client) in ANDROID_TV_IDENTITIES {
        for (facts, mode) in [
            (facts("h264", 1080, &["aac"]), Some(GATEWAY_KEY_REJECTED)),
            (StreamMediaFacts::default(), None),
            (StreamMediaFacts::default(), Some(GATEWAY_HEALTHY)),
            (StreamMediaFacts::default(), Some(GATEWAY_DOWN)),
        ] {
            let (app, peer) = setup().await;
            if let Some(mode) = mode {
                gateway(&app, "first", 1);
                peer.mode.store(mode, Ordering::SeqCst);
            }
            let source = described(&app, facts);
            let mut input = hdr_tv_body(&source, "tv-prepared", platform);
            input["prepare"] = json!(true);
            let (status, prepared) = submit(&app, client, input).await;
            assert_eq!(status, StatusCode::CREATED, "{prepared}");
            assert_eq!(prepared["plan"]["kind"], "direct", "{platform} {mode:?}: {prepared}");
            assert!(untouched(&peer));
            let id = prepared["id"].as_str().unwrap();
            assert_eq!(promote(&app, id, Value::Null).await.0, StatusCode::ACCEPTED);
            let ready = settled(&app, id).await;
            assert!(untouched(&peer));
            assert_eq!(ready["delivery"]["kind"], "direct", "{platform} {mode:?}: {ready}");
        }
    }
}

#[tokio::test]
async fn live_channels_play_natively_regardless_of_gateway_availability() {
    for (platform, client) in ANDROID_TV_IDENTITIES {
        for mode in [None, Some(GATEWAY_DOWN), Some(GATEWAY_HEALTHY)] {
            let (app, peer) = setup().await;
            if let Some(mode) = mode {
                gateway(&app, "first", 1);
                peer.mode.store(mode, Ordering::SeqCst);
            }
            let source = live_source_fixture(&app).await;
            let ready = play(&app, client, hdr_tv_body(&source, "tv-live", platform)).await;
            assert_eq!(ready["delivery"]["kind"], "direct", "{platform} {mode:?}: {ready}");
            assert_eq!(ready["delivery"]["live"], true);
            assert!(untouched(&peer));
        }
    }
}

#[tokio::test]
async fn torrents_never_take_the_http_route() {
    for (platform, client) in ANDROID_TV_IDENTITIES {
        let (app, peer) = setup().await;
        let source = described(&app, facts("h264", 1080, &["aac"]));
        {
            let mut streams = app.streams.lock().unwrap();
            let source = streams.get_mut(&source).unwrap();
            source.url = "magnet:?xt=urn:btih:1111111111111111111111111111111111111111".into();
            source.info_hash = Some("1".repeat(40));
            source.requires_torrent_gateway = true;
        }
        gateway(&app, "first", 1);
        let (status, refused) = submit(&app, client, hdr_tv_body(&source, "tv-torrent", platform)).await;
        assert_eq!(status, StatusCode::NOT_ACCEPTABLE, "{refused}");
        assert_eq!(refused["error_code"], "source_format_unsupported");
        assert!(untouched(&peer));
        assert_eq!(app.direct_probe.resolves.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn other_televisions_still_need_inspection() {
    for platform in ["tizen", "webos", "roku", "vizio"] {
        let (app, peer) = setup().await;
        gateway(&app, "first", 1);
        let source = described(&app, facts("h264", 1080, &["aac"]));
        app.streams.lock().unwrap().get_mut(&source).unwrap().url = "https://source.fixture.invalid/movie.mp4".into();
        let ready = play(&app, None, hdr_tv_body(&source, "tv-other", platform)).await;
        assert_eq!(ready["delivery"]["kind"], "gateway", "{platform}: {ready}");

        peer.mode.store(GATEWAY_KEY_REJECTED, Ordering::SeqCst);
        let failed = play(&app, None, hdr_tv_body(&source, "tv-other-rejected", platform)).await;
        assert_eq!(failed["error_code"], "gateway_key_rejected", "{platform}: {failed}");
    }
}
