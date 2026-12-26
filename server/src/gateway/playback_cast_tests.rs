use super::*;
use axum::body::{to_bytes, Body};
use tower::ServiceExt;

fn cast_body(source: &str, id: &str, video: Value, audio: Value) -> Value {
    json!({"request_id":id,"stream_id":source,"force_gateway":true,"client":{"kind":"cast_receiver","can_play_direct":true,"containers":["hls_fmp4","mp4"],"video":video,"audio_codecs":audio,"text_formats":["webvtt"]},"position":0})
}

async fn cast_call(app: &App, token: &str, method: &str, path: &str, body: Option<&str>) -> (StatusCode, Value) {
    let mut builder = axum::http::Request::builder().method(method).uri(path);
    if !token.is_empty() {
        builder = builder.header("authorization", format!("Cast {token}"));
    }
    if body.is_some() {
        builder = builder.header("content-type", "application/json");
    }
    let response = crate::router(app.clone())
        .oneshot(builder.body(body.map_or_else(Body::empty, |b| Body::from(b.to_owned()))).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn raw(app: &App, path: &str) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let response = crate::router(app.clone())
        .oneshot(axum::http::Request::builder().uri(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024).await.unwrap();
    (status, headers, bytes.to_vec())
}

async fn admit(app: &App, body: Value) -> Value {
    let (status, start) = request(app, "member-token-1", "POST", "/api/playback", body).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{start}");
    start
}

#[tokio::test]
async fn receiver_facts_plan_gateway_output_for_the_device_and_never_direct() {
    let (app, peer) = setup().await;
    gateway(&app, "first", 1);
    let source = source(&app);
    let devices = [
        (
            json!([{"codec":"h264","max_height":1080}]),
            json!(["aac","dts","truehd"]),
            json!(["h264"]),
            json!(["aac"]),
            1080,
            json!({"ten_bit":false,"hdr":false,"video":[{"codec":"h264","max_height":1080,"ten_bit":false,"hdr":false}]}),
        ),
        (
            json!([{"codec":"h264","max_height":1080},{"codec":"hevc","max_height":1080}]),
            json!(["aac","mp3"]),
            json!(["h264","hevc"]),
            json!(["aac"]),
            1080,
            json!({"ten_bit":false,"hdr":false,"video":[{"codec":"h264","max_height":1080,"ten_bit":false,"hdr":false},{"codec":"hevc","max_height":1080,"ten_bit":false,"hdr":false}]}),
        ),
        (
            json!([{"codec":"h264","max_height":1080},{"codec":"hevc","max_height":2160,"ten_bit":true,"hdr":["hdr10"]}]),
            json!(["eac3","aac","ac3"]),
            json!(["h264","hevc"]),
            json!(["aac","ac3","eac3"]),
            2160,
            json!({"ten_bit":true,"hdr":true,"video":[{"codec":"h264","max_height":1080,"ten_bit":false,"hdr":false},{"codec":"hevc","max_height":2160,"ten_bit":true,"hdr":true,"hdr_formats":["hdr10"]}]}),
        ),
    ];
    for (index, (video, audio, planned_video, planned_audio, height, receiver)) in devices.into_iter().enumerate() {
        let start = admit(&app, cast_body(&source, &format!("cast-plan-{index}"), video, audio)).await;
        let token = start["cast_token"].as_str().unwrap();
        assert!(token.len() >= 32);
        for slot in ["poster", "landscape", "logo"] {
            assert!(start["cast_artwork"][slot].as_str().unwrap().starts_with(&format!("/api/cast/artwork/{}/{slot}?exp=", start["id"].as_str().unwrap())));
        }
        let ready = settled(&app, start["id"].as_str().unwrap()).await;
        assert_eq!(ready["status"], "ready", "{ready}");
        assert_eq!(ready["delivery"]["kind"], "gateway", "{ready}");
        assert!(ready["delivery"]["url"].as_str().unwrap().starts_with("https://first.gateway.invalid/base/media/"));
        let output = peer.outputs.lock().unwrap().last().cloned().unwrap();
        assert_eq!(output["protocol"], "hls");
        assert_eq!(output["video_codecs"], planned_video);
        assert_eq!(output["audio_codecs"], planned_audio);
        assert_eq!(output["max_height"], height);
        assert_eq!(output["receiver"], receiver);
        for response in [start.to_string(), ready.to_string()] {
            assert!(!response.contains("source.fixture.invalid"), "{response}");
            assert!(!response.contains("\"headers\""), "{response}");
        }
    }
    let phone = admit(&app, json!({"request_id":"phone-plan","stream_id":source,"force_gateway":true,"client":{"platform":"android","can_play_direct":false,"max_width":1920,"max_height":1080,"video_codecs":["h264","hevc"],"audio_codecs":["aac"]}})).await;
    settled(&app, phone["id"].as_str().unwrap()).await;
    assert!(phone.get("cast_token").is_none());
    assert!(peer.outputs.lock().unwrap().last().unwrap().get("receiver").is_none());
}

#[tokio::test]
async fn cast_facts_must_be_complete_and_only_on_cast_clients() {
    let (app, _peer) = setup().await;
    gateway(&app, "first", 1);
    let source = source(&app);
    let h264 = json!([{"codec":"h264","max_height":1080}]);
    let mut android = cast_body(&source, "cast-android", h264.clone(), json!(["aac"]));
    android["client"]["platform"] = json!("android");
    let mut no_hls = cast_body(&source, "cast-no-hls", h264.clone(), json!(["aac"]));
    no_hls["client"]["containers"] = json!(["mp4"]);
    let mut download = cast_body(&source, "cast-download", h264.clone(), json!(["aac"]));
    download["purpose"] = json!("download");
    let mut mixed = body(&source, "native-with-cast-facts", "android");
    mixed["client"]["containers"] = json!(["hls_fmp4"]);
    let mut unnamed = body(&source, "no-platform", "android");
    unnamed["client"].as_object_mut().unwrap().remove("platform");
    for (input, code) in [
        (android, "invalid_playback_request"),
        (no_hls, "invalid_playback_request"),
        (download, "invalid_playback_request"),
        (mixed, "invalid_playback_request"),
        (unnamed, "invalid_playback_request"),
        (cast_body(&source, "cast-no-h264", json!([{"codec":"hevc","max_height":2160,"ten_bit":true}]), json!(["aac"])), "delivery_unsupported"),
        (cast_body(&source, "cast-no-aac", h264, json!(["ac3"])), "delivery_unsupported"),
    ] {
        let (status, error) = request(&app, "member-token-1", "POST", "/api/playback", input).await;
        assert!(status.is_client_error(), "{error}");
        assert_eq!(error["error_code"], code, "{error}");
    }
    let (status, plain) = request(&app, "member-token-1", "POST", "/api/playback", body(&source, "plain", "android")).await;
    assert!(status.is_success(), "{plain}");
    assert!(plain.get("cast_token").is_none());
}

#[tokio::test]
async fn cast_token_reaches_only_its_own_lease_controls_and_is_revoked_on_release() {
    let (app, _peer) = setup().await;
    gateway(&app, "first", 1);
    let source = source(&app);
    let cast = admit(&app, cast_body(&source, "cast-scope", json!([{"codec":"h264","max_height":1080}]), json!(["aac"]))).await;
    let other = admit(&app, body(&source, "phone-scope", "android")).await;
    let id = cast["id"].as_str().unwrap();
    let other_id = other["id"].as_str().unwrap();
    let token = cast["cast_token"].as_str().unwrap();
    settled(&app, id).await;
    let (status, renewed) = cast_call(&app, token, "POST", &format!("/api/playback/{id}/heartbeat"), None).await;
    assert_eq!(status, StatusCode::OK, "{renewed}");
    assert_eq!(renewed["status"], "ready");
    let (status, frame) = cast_call(&app, token, "POST", &format!("/api/playback/{id}/first-frame"), Some("{}")).await;
    assert_eq!(status, StatusCode::OK, "{frame}");
    for (method, path, body) in [
        ("GET", format!("/api/playback/{id}"), None),
        ("POST", format!("/api/playback/{other_id}/heartbeat"), None),
        ("DELETE", format!("/api/playback/{other_id}"), None),
        ("POST", format!("/api/playback/{id}/promote"), Some("{}")),
        ("POST", format!("/api/playback/{id}/subtitles"), Some("{}")),
        ("POST", "/api/playback".to_owned(), Some("{}")),
        ("GET", "/api/bootstrap".to_owned(), None),
        ("GET", "/api/profiles".to_owned(), None),
        ("GET", "/api/auth/me".to_owned(), None),
        ("GET", "/api/profiles/1/progress/page".to_owned(), None),
        ("PUT", "/api/profiles/2/progress".to_owned(), Some("{}")),
        ("POST", "/api/auth/logout".to_owned(), Some("{}")),
    ] {
        let (status, error) = cast_call(&app, token, method, &path, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}: {error}");
    }
    let (status, _) = cast_call(&app, &"0".repeat(64), "POST", &format!("/api/playback/{id}/heartbeat"), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = request(&app, "member-token-2", "GET", &format!("/api/playback/{id}"), Value::Null).await;
    assert!(!status.is_success());
    let (status, released) = cast_call(&app, token, "DELETE", &format!("/api/playback/{id}"), None).await;
    assert_eq!(status, StatusCode::OK, "{released}");
    let (status, phone) = request(&app, "member-token-1", "GET", &format!("/api/playback/{id}"), Value::Null).await;
    assert_eq!((status, phone["status"].as_str()), (StatusCode::OK, Some("released")), "{phone}");
    let (status, _) = cast_call(&app, token, "POST", &format!("/api/playback/{id}/heartbeat"), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, still) = request(&app, "member-token-1", "GET", &format!("/api/playback/{other_id}"), Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{still}");
    assert_ne!(still["status"], "released");
}

#[tokio::test]
async fn every_owner_lease_response_carries_the_cast_admission_while_it_holds_the_lease() {
    let (app, _peer) = setup().await;
    gateway(&app, "first", 1);
    let source = source(&app);
    let cast = admit(&app, cast_body(&source, "cast-poll", json!([{"codec":"h264","max_height":1080}]), json!(["aac"]))).await;
    let phone = admit(&app, body(&source, "phone-poll", "android")).await;
    let id = cast["id"].as_str().unwrap();
    let phone_id = phone["id"].as_str().unwrap();
    let token = cast["cast_token"].as_str().unwrap();
    let assert_admission = |label: &str, value: &Value| {
        assert_eq!(value["cast_token"].as_str(), Some(token), "{label}: {value}");
        for slot in ["poster", "landscape", "logo"] {
            assert!(value["cast_artwork"][slot].as_str().unwrap().starts_with(&format!("/api/cast/artwork/{id}/{slot}?exp=")), "{label}: {value}");
        }
    };
    let (status, polled) = request(&app, "member-token-1", "GET", &format!("/api/playback/{id}"), Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{polled}");
    assert_admission("first poll", &polled);
    let ready = settled(&app, id).await;
    assert_eq!(ready["status"], "ready", "{ready}");
    assert_admission("settled poll", &ready);
    let (status, renewed) = request(&app, "member-token-1", "POST", &format!("/api/playback/{id}/heartbeat"), Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{renewed}");
    assert_admission("heartbeat", &renewed);
    let (status, promoted) = request(&app, "member-token-1", "POST", &format!("/api/playback/{id}/promote"), json!({})).await;
    assert!(status.is_success(), "{promoted}");
    assert_admission("promote", &promoted);
    let (status, replayed) = request(&app, "member-token-1", "POST", "/api/playback", cast_body(&source, "cast-poll", json!([{"codec":"h264","max_height":1080}]), json!(["aac"]))).await;
    assert!(status.is_success(), "{replayed}");
    assert_admission("replayed admission", &replayed);
    let phone_ready = settled(&app, phone_id).await;
    let (_, phone_renewed) = request(&app, "member-token-1", "POST", &format!("/api/playback/{phone_id}/heartbeat"), Value::Null).await;
    for value in [&phone, &phone_ready, &phone_renewed] {
        assert!(value.get("cast_token").is_none() && value.get("cast_artwork").is_none(), "{value}");
    }
    let (status, _) = request(&app, "member-token-1", "DELETE", &format!("/api/playback/{id}"), Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    let (_, released) = request(&app, "member-token-1", "GET", &format!("/api/playback/{id}"), Value::Null).await;
    assert_eq!(released["status"], "released", "{released}");
    assert!(released.get("cast_token").is_none() && released.get("cast_artwork").is_none(), "{released}");
}

#[tokio::test]
async fn cast_token_dies_with_the_phone_session() {
    let (app, _peer) = setup().await;
    gateway(&app, "first", 1);
    let source = source(&app);
    let cast = admit(&app, cast_body(&source, "cast-session", json!([{"codec":"h264","max_height":1080}]), json!(["aac"]))).await;
    let id = cast["id"].as_str().unwrap();
    settled(&app, id).await;
    app.db.lock().unwrap().execute("UPDATE auth_sessions SET refresh_expires=0 WHERE id='s1'", []).unwrap();
    let (status, _) = cast_call(&app, cast["cast_token"].as_str().unwrap(), "POST", &format!("/api/playback/{id}/heartbeat"), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn cast_artwork_is_signed_cookieless_and_ends_with_the_lease() {
    let (mut app, _peer) = setup().await;
    app.addons.allow_test_loopback = true;
    gateway(&app, "first", 1);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let logo = format!("http://{}/logo.png", listener.local_addr().unwrap());
    let server = crate::test_support::spawn(async move {
        axum::serve(listener, Router::new().route("/logo.png", axum::routing::get(|| async {
            ([(axum::http::header::CONTENT_TYPE, "image/png")], b"fixture-logo".to_vec())
        }))).await.unwrap();
    });
    let source = live_source_fixture(&app).await;
    app.db.lock().unwrap().execute("UPDATE provider_live SET logo=?1 WHERE id='iptv:1:7'", [&logo]).unwrap();
    let cast = admit(&app, cast_body(&source, "cast-art", json!([{"codec":"h264","max_height":1080}]), json!(["aac"]))).await;
    let id = cast["id"].as_str().unwrap();
    settled(&app, id).await;
    let link = cast["cast_artwork"]["logo"].as_str().unwrap();
    let (status, headers, bytes) = raw(&app, link).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "image/png");
    assert_eq!(bytes, b"fixture-logo");
    let tampered = format!("{}{}", &link[..link.len() - 1], if link.ends_with('0') { '1' } else { '0' });
    let swapped = link.replace("/logo?", "/poster?");
    let unsigned = link.split('?').next().unwrap().to_owned();
    for path in [tampered, swapped, unsigned, cast["cast_artwork"]["poster"].as_str().unwrap().to_owned()] {
        assert_eq!(raw(&app, &path).await.0, StatusCode::NOT_FOUND, "{path}");
    }
    request(&app, "member-token-1", "DELETE", &format!("/api/playback/{id}"), Value::Null).await;
    assert_eq!(raw(&app, link).await.0, StatusCode::NOT_FOUND);
    server.abort();
}

#[tokio::test]
async fn receiver_is_served_with_the_server_and_bootstrap_names_it() {
    let (app, _peer) = setup().await;
    let (status, headers, page) = raw(&app, "/cast/receiver/").await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers["content-type"].to_str().unwrap().starts_with("text/html"));
    let page = String::from_utf8(page).unwrap();
    assert!(page.contains("cast_receiver_framework.js") && page.contains("receiver.js") && page.contains("receiver.css"));
    let (status, _, script) = raw(&app, "/cast/receiver/receiver.js").await;
    assert_eq!(status, StatusCode::OK);
    assert!(String::from_utf8(script).unwrap().contains(playback::cast::NAMESPACE));
    assert_eq!(raw(&app, "/cast/receiver/receiver.css").await.0, StatusCode::OK);
    assert_eq!(raw(&app, "/cast/receiver/secret.env").await.0, StatusCode::NOT_FOUND);
    let (status, headers, _) = raw(&app, "/cast/receiver").await;
    assert_eq!(status, StatusCode::PERMANENT_REDIRECT);
    assert_eq!(headers["location"], "/cast/receiver/");
    let (status, bootstrap) = request(&app, "member-token-1", "GET", "/api/bootstrap", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{bootstrap}");
    assert_eq!(bootstrap["cast"]["receiver_path"], "/cast/receiver/");
    assert_eq!(bootstrap["cast"]["namespace"], playback::cast::NAMESPACE);
    assert!(bootstrap["cast"].as_object().unwrap().contains_key("app_id"));
}

#[tokio::test]
async fn unified_capabilities_forward_full_receiver_for_all_non_cast_platforms() {
    let (app, peer) = setup().await;
    gateway(&app, "first", 1);
    let source = source(&app);
    let video = json!([
        {"codec":"h264","max_width":1920,"max_height":1080,"max_level":41},
        {"codec":"hevc","max_width":3840,"max_height":2160,"max_level":153,"ten_bit":true,"hdr":["hdr10","hlg"]}
    ]);
    let expected_receiver = json!({
        "ten_bit": true,
        "hdr": true,
        "video": [
            {"codec":"h264","max_width":1920,"max_height":1080,"max_level":41,"ten_bit":false,"hdr":false},
            {"codec":"hevc","max_width":3840,"max_height":2160,"max_level":153,"ten_bit":true,"hdr":true,"hdr_formats":["hdr10","hlg"]}
        ]
    });
    for platform in ["roku", "webos", "tizen", "vizio", "android", "android_tv", "ios", "desktop", "web"] {
        let start = admit(
            &app,
            json!({
                "request_id": format!("unified-{platform}"),
                "stream_id": source,
                "force_gateway": true,
                "client": {
                    "platform": platform,
                    "can_play_direct": false,
                    "containers": ["hls_fmp4", "hls_ts"],
                    "video": video,
                    "audio_codecs": ["aac", "ac3", "eac3"],
                    "text_formats": ["webvtt"]
                },
                "position": 0
            }),
        )
        .await;
        assert!(start.get("cast_token").is_none(), "{platform}: {start}");
        let ready = settled(&app, start["id"].as_str().unwrap()).await;
        assert_eq!(ready["status"], "ready", "{platform}: {ready}");
        assert_eq!(ready["delivery"]["kind"], "gateway", "{platform}: {ready}");
        let output = peer.outputs.lock().unwrap().last().cloned().unwrap();
        assert_eq!(output["protocol"], "hls", "{platform}");
        assert_eq!(output["video_codecs"], json!(["h264", "hevc"]), "{platform}");
        assert_eq!(output["audio_codecs"], json!(["aac", "ac3", "eac3"]), "{platform}");
        assert_eq!(output["max_width"], 3840, "{platform}");
        assert_eq!(output["max_height"], 2160, "{platform}");
        let mut expected = expected_receiver.clone();
        if platform == "roku" {
            expected["demuxed_audio"] = json!(true);
        }
        assert_eq!(output["receiver"], expected, "{platform}");
    }

    // Legacy gateways that do not advertise demuxed_receiver_audio must not receive demuxed_audio.
    {
        let (legacy_app, legacy_peer) = setup().await;
        gateway(&legacy_app, "first", 1);
        legacy_peer.mode.store(11, Ordering::SeqCst);
        let legacy_source = super::source(&legacy_app);
        let start = admit(
            &legacy_app,
            json!({
                "request_id": "roku-legacy-gateway",
                "stream_id": legacy_source,
                "force_gateway": true,
                "client": {
                    "platform": "roku",
                    "can_play_direct": false,
                    "containers": ["hls_fmp4", "hls_ts"],
                    "video": video,
                    "audio_codecs": ["aac", "ac3", "eac3"]
                },
                "position": 0
            }),
        )
        .await;
        let ready = settled(&legacy_app, start["id"].as_str().unwrap()).await;
        assert_eq!(ready["status"], "ready", "{ready}");
        let output = legacy_peer.outputs.lock().unwrap().last().cloned().unwrap();
        assert_eq!(output["receiver"], expected_receiver);
    }

    // Without hls_fmp4 in containers, output.receiver is omitted even when video facts are present.
    let ts_only = admit(
        &app,
        json!({
            "request_id": "unified-ts-only",
            "stream_id": source,
            "force_gateway": true,
            "client": {
                "platform": "roku",
                "can_play_direct": false,
                "containers": ["hls_ts"],
                "video": [{"codec":"h264","max_height":1080}],
                "audio_codecs": ["aac"]
            },
            "position": 0
        }),
    )
    .await;
    let ready = settled(&app, ts_only["id"].as_str().unwrap()).await;
    assert_eq!(ready["status"], "ready", "{ready}");
    let output = peer.outputs.lock().unwrap().last().cloned().unwrap();
    assert!(output.get("receiver").is_none(), "{output}");
    assert_eq!(output["max_width"], 1920);
    assert_eq!(output["max_height"], 1080);

    // Legacy clients without structured capabilities remain unchanged and omit output.receiver.
    let legacy = admit(
        &app,
        json!({
            "request_id": "legacy-roku",
            "stream_id": source,
            "force_gateway": true,
            "client": {
                "platform": "roku",
                "can_play_direct": false,
                "max_width": 1920,
                "max_height": 1080,
                "video_codecs": ["h264"],
                "audio_codecs": ["aac"]
            },
            "position": 0
        }),
    )
    .await;
    let ready = settled(&app, legacy["id"].as_str().unwrap()).await;
    assert_eq!(ready["status"], "ready", "{ready}");
    assert!(peer.outputs.lock().unwrap().last().unwrap().get("receiver").is_none());
}

#[tokio::test]
async fn unified_capabilities_preserve_direct_playback_on_android_and_desktop() {
    let (app, peer) = setup().await;
    gateway(&app, "first", 1);
    let source = source(&app);
    for platform in ["android", "desktop"] {
        let start = admit(
            &app,
            json!({
                "request_id": format!("direct-{platform}"),
                "stream_id": source,
                "client": {
                    "platform": platform,
                    "can_play_direct": true,
                    "supports_required_audio_index": true,
                    "containers": ["hls_fmp4", "mp4"],
                    "video": [
                        {"codec":"h264","max_width":1920,"max_height":1080},
                        {"codec":"hevc","max_width":3840,"max_height":2160,"max_level":153,"ten_bit":true,"hdr":["hdr10","dolby_vision"]}
                    ],
                    "audio_codecs": ["aac", "ac3", "eac3"]
                },
                "position": 0
            }),
        )
        .await;
        assert!(start.get("cast_token").is_none(), "{platform}: {start}");
        let ready = settled(&app, start["id"].as_str().unwrap()).await;
        assert_eq!(ready["status"], "ready", "{platform}: {ready}");
        assert_eq!(ready["delivery"]["kind"], "direct", "{platform}: {ready}");
    }
    assert!(peer.outputs.lock().unwrap().is_empty());

    // With force_gateway + native_mp4 capability, protocol is native_mp4 and receiver is still forwarded.
    peer.mode.store(9, Ordering::SeqCst);
    let native_mp4 = admit(
        &app,
        json!({
            "request_id": "native-mp4-receiver",
            "stream_id": source,
            "force_gateway": true,
            "client": {
                "platform": "desktop",
                "can_play_direct": true,
                "max_width": 2560,
                "max_height": 1440,
                "video_codecs": ["h264"],
                "containers": ["hls_fmp4", "mp4"],
                "video": [
                    {"codec":"h264","max_width":1920,"max_height":1080,"max_level":41},
                    {"codec":"hevc","max_width":2560,"max_height":1440,"max_level":150,"ten_bit":true,"hdr":["hdr10"]}
                ],
                "audio_codecs": ["aac", "ac3"]
            },
            "position": 0
        }),
    )
    .await;
    let ready = settled(&app, native_mp4["id"].as_str().unwrap()).await;
    assert_eq!(ready["status"], "ready", "{ready}");
    let output = peer.outputs.lock().unwrap().last().cloned().unwrap();
    assert_eq!(output["protocol"], "native_mp4");
    assert_eq!(output["video_codecs"], json!(["h264", "hevc"]));
    assert_eq!(output["max_width"], 2560);
    assert_eq!(output["max_height"], 1440);
    assert_eq!(
        output["receiver"],
        json!({
            "ten_bit": true,
            "hdr": true,
            "video": [
                {"codec":"h264","max_width":1920,"max_height":1080,"max_level":41,"ten_bit":false,"hdr":false},
                {"codec":"hevc","max_width":2560,"max_height":1440,"max_level":150,"ten_bit":true,"hdr":true,"hdr_formats":["hdr10"]}
            ]
        })
    );
}

#[tokio::test]
async fn unified_capabilities_reject_invalid_video_and_hdr_facts() {
    let (app, _peer) = setup().await;
    gateway(&app, "first", 1);
    let source = source(&app);
    let invalid_cases = [
        (
            "hdr-without-ten-bit",
            json!({
                "platform": "roku",
                "containers": ["hls_fmp4"],
                "video": [{"codec":"hevc","max_height":2160,"ten_bit":false,"hdr":["hdr10"]}],
                "audio_codecs": ["aac"]
            }),
        ),
        (
            "cast-hdr-without-ten-bit",
            json!({
                "kind": "cast_receiver",
                "containers": ["hls_fmp4"],
                "video": [{"codec":"h264","max_height":1080},{"codec":"hevc","max_height":2160,"hdr":["hlg"]}],
                "audio_codecs": ["aac"]
            }),
        ),
        (
            "max-level-too-low",
            json!({
                "platform": "tizen",
                "containers": ["hls_fmp4"],
                "video": [{"codec":"h264","max_height":1080,"max_level":9}],
                "audio_codecs": ["aac"]
            }),
        ),
        (
            "max-level-too-high",
            json!({
                "platform": "webos",
                "containers": ["hls_fmp4"],
                "video": [{"codec":"hevc","max_height":2160,"max_level":256}],
                "audio_codecs": ["aac"]
            }),
        ),
        (
            "max-width-too-small",
            json!({
                "platform": "vizio",
                "containers": ["hls_fmp4"],
                "video": [{"codec":"h264","max_width":1,"max_height":1080}],
                "audio_codecs": ["aac"]
            }),
        ),
        (
            "max-height-out-of-range",
            json!({
                "platform": "web",
                "containers": ["hls_fmp4"],
                "video": [{"codec":"h264","max_height":143}],
                "audio_codecs": ["aac"]
            }),
        ),
        (
            "duplicate-video-codecs",
            json!({
                "platform": "android",
                "containers": ["hls_fmp4"],
                "video": [
                    {"codec":"h264","max_height":1080},
                    {"codec":"h264","max_height":2160}
                ],
                "audio_codecs": ["aac"]
            }),
        ),
        (
            "duplicate-hdr-formats",
            json!({
                "platform": "android_tv",
                "containers": ["hls_fmp4"],
                "video": [
                    {"codec":"hevc","max_height":2160,"ten_bit":true,"hdr":["hdr10","hdr10"]}
                ],
                "audio_codecs": ["aac"]
            }),
        ),
        (
            "unknown-hdr-format",
            json!({
                "platform": "desktop",
                "containers": ["hls_fmp4"],
                "video": [
                    {"codec":"hevc","max_height":2160,"ten_bit":true,"hdr":["hdr10plus"]}
                ],
                "audio_codecs": ["aac"]
            }),
        ),
        (
            "unknown-video-codec",
            json!({
                "platform": "ios",
                "containers": ["hls_fmp4"],
                "video": [{"codec":"mpeg2","max_height":1080}],
                "audio_codecs": ["aac"]
            }),
        ),
        (
            "text-formats-without-video",
            json!({
                "platform": "roku",
                "max_width": 1920,
                "max_height": 1080,
                "video_codecs": ["h264"],
                "audio_codecs": ["aac"],
                "text_formats": ["webvtt"]
            }),
        ),
    ];
    for (id, client) in invalid_cases {
        let (status, error) = request(
            &app,
            "member-token-1",
            "POST",
            "/api/playback",
            json!({"request_id": id, "stream_id": source, "client": client, "position": 0}),
        )
        .await;
        assert!(status.is_client_error(), "{id}: {error}");
        assert_eq!(error["error_code"], "invalid_playback_request", "{id}: {error}");
    }
}

fn register_fixture_source(app: &App, stream: Value) -> String {
    app.db
        .lock()
        .unwrap()
        .execute(
            "INSERT OR IGNORE INTO addons(id,name,manifest_url,enabled,manifest,account_id) VALUES(1,'Fixture','https://addon.fixture.invalid/manifest.json',1,'{}',1)",
            [],
        )
        .unwrap();
    crate::test_support::encrypt_fixture_sources(app);
    let scoped = app.clone().with_lease(lease());
    let (sources, error) = scoped.register("addon:1", vec![stream], "movie");
    assert!(error.is_none(), "{error:?}");
    sources[0]["id"].as_str().unwrap().into()
}

#[tokio::test]
async fn roku_direct_plays_clean_https_and_falls_back_to_gateway_with_receiver_otherwise() {
    let (mut app, peer) = setup().await;
    app.direct_probe = std::sync::Arc::new(
        crate::gateway::direct_probe::Probe::fixture_with_containers(
            std::collections::HashMap::from([(
                "https://source.fixture.invalid/clean-4k.mp4".to_owned(),
                crate::gateway::direct_probe::SniffedContainer::Mp4,
            )]),
        ),
    );
    gateway(&app, "first", 1);

    let video = json!([
        {"codec":"h264","max_width":1920,"max_height":1080,"max_level":41},
        {"codec":"hevc","max_width":3840,"max_height":2160,"max_level":153,"ten_bit":true,"hdr":["hdr10","hlg"]}
    ]);
    let expected_receiver = json!({
        "ten_bit": true,
        "hdr": true,
        "video": [
            {"codec":"h264","max_width":1920,"max_height":1080,"max_level":41,"ten_bit":false,"hdr":false},
            {"codec":"hevc","max_width":3840,"max_height":2160,"max_level":153,"ten_bit":true,"hdr":true,"hdr_formats":["hdr10","hlg"]}
        ]
    });
    let roku_client = || {
        json!({
            "platform": "roku",
            "can_play_direct": true,
            "containers": ["hls_fmp4", "mp4"],
            "video": video,
            "audio_codecs": ["aac", "ac3", "eac3"],
            "text_formats": ["webvtt"]
        })
    };

    // 1. Clean HTTPS source with no custom headers plays directly on Roku without invoking gateway.
    let https_source = register_fixture_source(
        &app,
        json!({"url":"https://source.fixture.invalid/clean-4k.mp4","name":"Clean HTTPS"}),
    );
    let direct_start = admit(
        &app,
        json!({
            "request_id": "roku-direct-https",
            "stream_id": https_source,
            "client": roku_client(),
            "position": 0
        }),
    )
    .await;
    assert!(direct_start.get("cast_token").is_none(), "{direct_start}");
    let direct_ready = settled(&app, direct_start["id"].as_str().unwrap()).await;
    assert_eq!(direct_ready["status"], "ready", "{direct_ready}");
    assert_eq!(direct_ready["delivery"]["kind"], "direct", "{direct_ready}");
    assert_eq!(
        direct_ready["delivery"]["url"],
        "https://source.fixture.invalid/clean-4k.mp4"
    );
    assert!(peer.outputs.lock().unwrap().is_empty());

    // 2. Vizio remains excluded from direct play even on the same clean HTTPS source.
    let mut vizio_client = roku_client();
    vizio_client["platform"] = json!("vizio");
    let vizio_start = admit(
        &app,
        json!({
            "request_id": "vizio-https-gateway",
            "stream_id": https_source,
            "client": vizio_client,
            "position": 0
        }),
    )
    .await;
    let vizio_ready = settled(&app, vizio_start["id"].as_str().unwrap()).await;
    assert_eq!(vizio_ready["status"], "ready", "{vizio_ready}");
    assert_eq!(vizio_ready["delivery"]["kind"], "gateway", "{vizio_ready}");
    let output = peer.outputs.lock().unwrap().last().cloned().unwrap();
    assert_eq!(output["receiver"], expected_receiver);

    // 3. Roku falls back to gateway with output.receiver on plain HTTP, custom headers, raw torrent, and force_gateway.
    let http_source = register_fixture_source(
        &app,
        json!({"url":"http://source.fixture.invalid/plain-http.mp4","name":"Plain HTTP"}),
    );
    let header_secret = "roku-gateway-header-secret";
    let headers_source = register_fixture_source(
        &app,
        json!({
            "url": "https://source.fixture.invalid/with-headers.mp4",
            "name": "HTTPS With Headers",
            "behaviorHints": {"proxyHeaders": {"request": {"Authorization": format!("Bearer {header_secret}")}}}
        }),
    );
    let torrent_source = register_fixture_source(
        &app,
        json!({"url":"magnet:?xt=urn:btih:1111111111111111111111111111111111111111","name":"Raw Torrent"}),
    );

    let mut expected_roku_receiver = expected_receiver.clone();
    expected_roku_receiver["demuxed_audio"] = json!(true);

    for (req_id, stream_id, force_gateway) in [
        ("roku-http-fallback", http_source.as_str(), false),
        ("roku-headers-fallback", headers_source.as_str(), false),
        ("roku-torrent-fallback", torrent_source.as_str(), false),
        ("roku-force-gateway", https_source.as_str(), true),
    ] {
        let before = peer.outputs.lock().unwrap().len();
        let start = admit(
            &app,
            json!({
                "request_id": req_id,
                "stream_id": stream_id,
                "force_gateway": force_gateway,
                "client": roku_client(),
                "position": 0
            }),
        )
        .await;
        let ready = settled(&app, start["id"].as_str().unwrap()).await;
        assert_eq!(ready["status"], "ready", "{req_id}: {ready}");
        assert_eq!(ready["delivery"]["kind"], "gateway", "{req_id}: {ready}");
        assert!(
            !ready.to_string().contains(header_secret),
            "{req_id}: secret header leaked in response"
        );
        let outputs = peer.outputs.lock().unwrap();
        assert_eq!(outputs.len(), before + 1, "{req_id}");
        let output = outputs.last().unwrap();
        assert_eq!(output["protocol"], "hls", "{req_id}");
        assert_eq!(output["receiver"], expected_roku_receiver, "{req_id}");
    }
}

#[tokio::test]
async fn roku_mkv_direct_play_exposes_sniffed_container_and_rejects_avi() {
    let (app, peer) = setup().await;
    gateway(&app, "first", 1);
    let mkv_source = register_fixture_source(
        &app,
        json!({"url":"https://source.fixture.invalid/stream/opaque-id","name":"Home Alone 4K HEVC EAC3"}),
    );
    let mut app = app;
    app.direct_probe = std::sync::Arc::new(
        crate::gateway::direct_probe::Probe::fixture_with_containers(
            std::collections::HashMap::from([
                (
                    "https://source.fixture.invalid/stream/opaque-id".to_owned(),
                    crate::gateway::direct_probe::SniffedContainer::Matroska,
                ),
                (
                    "https://source.fixture.invalid/stream/legacy.avi".to_owned(),
                    crate::gateway::direct_probe::SniffedContainer::Avi,
                ),
            ]),
        ),
    );
    let roku_mkv_client = json!({
        "platform": "roku",
        "can_play_direct": true,
        "containers": ["hls_fmp4", "hls_ts", "mp4", "mkv"],
        "video": [
            {"codec":"h264","max_width":1920,"max_height":1080,"max_level":41},
            {"codec":"hevc","max_width":3840,"max_height":2160,"max_level":153,"ten_bit":true,"hdr":["hdr10","hlg"]}
        ],
        "audio_codecs": ["aac", "ac3", "eac3"]
    });

    let start = admit(
        &app,
        json!({
            "request_id": "roku-direct-mkv",
            "stream_id": mkv_source,
            "client": roku_mkv_client,
            "position": 0
        }),
    )
    .await;
    let ready = settled(&app, start["id"].as_str().unwrap()).await;
    assert_eq!(ready["status"], "ready", "{ready}");
    assert_eq!(ready["delivery"]["kind"], "direct", "{ready}");
    assert_eq!(ready["delivery"]["container"], "mkv", "{ready}");
    assert!(peer.outputs.lock().unwrap().is_empty());

    // Sniffed AVI still falls back to gateway on Roku even when "mkv" is declared.
    let avi_source = register_fixture_source(
        &app,
        json!({"url":"https://source.fixture.invalid/stream/legacy.avi","name":"Legacy AVI"}),
    );
    let start = admit(
        &app,
        json!({
            "request_id": "roku-avi-gateway",
            "stream_id": avi_source,
            "client": roku_mkv_client,
            "position": 0
        }),
    )
    .await;
    let ready = settled(&app, start["id"].as_str().unwrap()).await;
    assert_eq!(ready["status"], "ready", "{ready}");
    assert_eq!(ready["delivery"]["kind"], "gateway", "{ready}");
    assert_eq!(peer.outputs.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn direct_https_delivery_keeps_the_original_url_only_for_ip_pinned_non_resolver_redirects() {
    let (mut app, peer) = setup().await;
    let ip_pinned_original = "https://source.fixture.invalid/play/locked-opaque";
    let ip_pinned_redirected = "https://cdn.fixture.invalid/signed/locked-opaque.mp4?ip=203.0.113.10&sig=abc";
    let plain_original = "https://source.fixture.invalid/play/plain-redirect";
    let plain_redirected = "https://cdn.fixture.invalid/media/plain-redirect.mp4";
    let resolver_original = "https://addon.fixture.invalid/resolve/realdebrid/SECRET_API_KEY/abc123/0/movie.mp4";
    let resolver_redirected = "https://cdn.fixture.invalid/d/token/movie.mp4?ip=203.0.113.10";
    let header_original = "http://source.fixture.invalid/play/locked-header";
    let header_redirected = "http://cdn.fixture.invalid/signed/locked-header.mp4?ip=203.0.113.10";
    app.direct_probe = std::sync::Arc::new(
        crate::gateway::direct_probe::Probe::fixture_with_mapping(
            std::collections::HashMap::from([
                (ip_pinned_original.to_owned(), crate::gateway::direct_probe::SniffedContainer::Mp4),
                (plain_original.to_owned(), crate::gateway::direct_probe::SniffedContainer::Mp4),
                (resolver_original.to_owned(), crate::gateway::direct_probe::SniffedContainer::Mp4),
                (header_original.to_owned(), crate::gateway::direct_probe::SniffedContainer::Mp4),
            ]),
            std::collections::HashMap::from([
                (ip_pinned_original.to_owned(), ip_pinned_redirected.to_owned()),
                (plain_original.to_owned(), plain_redirected.to_owned()),
                (resolver_original.to_owned(), resolver_redirected.to_owned()),
                (header_original.to_owned(), header_redirected.to_owned()),
            ]),
        ),
    );

    let roku_client = || {
        json!({
            "platform": "roku",
            "can_play_direct": true,
            "containers": ["hls_fmp4", "mp4"],
            "video": [{"codec": "h264", "max_height": 1080}],
            "audio_codecs": ["aac", "ac3", "eac3"]
        })
    };

    let ip_pinned_source = register_fixture_source(&app, json!({"url": ip_pinned_original, "name": "IP-locked CDN"}));
    let roku_start = admit(&app, json!({
        "request_id": "roku-ip-pinned-redirect",
        "stream_id": ip_pinned_source,
        "client": roku_client(),
        "position": 0
    })).await;
    let ready = settled(&app, roku_start["id"].as_str().unwrap()).await;
    assert_eq!(ready["status"], "ready", "{ready}");
    assert_eq!(ready["delivery"]["kind"], "direct", "{ready}");
    assert_eq!(ready["delivery"]["url"], ip_pinned_original, "{ready}");

    let plain_source = register_fixture_source(&app, json!({"url": plain_original, "name": "Plain redirect"}));
    let plain_start = admit(&app, json!({
        "request_id": "roku-plain-redirect",
        "stream_id": plain_source,
        "client": roku_client(),
        "position": 0
    })).await;
    let ready = settled(&app, plain_start["id"].as_str().unwrap()).await;
    assert_eq!(ready["status"], "ready", "{ready}");
    assert_eq!(ready["delivery"]["kind"], "direct", "{ready}");
    assert_eq!(ready["delivery"]["url"], plain_redirected, "{ready}");

    let resolver_source = register_fixture_source(&app, json!({"url": resolver_original, "name": "Debrid resolver"}));
    let resolver_start = admit(&app, json!({
        "request_id": "roku-resolver-redirect",
        "stream_id": resolver_source,
        "client": roku_client(),
        "position": 0
    })).await;
    let ready = settled(&app, resolver_start["id"].as_str().unwrap()).await;
    assert_eq!(ready["status"], "ready", "{ready}");
    assert_eq!(ready["delivery"]["kind"], "direct", "{ready}");
    assert_eq!(ready["delivery"]["url"], resolver_redirected, "{ready}");
    assert!(!ready.to_string().contains("SECRET_API_KEY"), "{ready}");

    let header_source = register_fixture_source(
        &app,
        json!({
            "url": header_original,
            "name": "Header-gated source",
            "behaviorHints": {"proxyHeaders": {"request": {"Authorization": "Bearer fixture-token"}}}
        }),
    );
    let desktop_start = admit(
        &app,
        json!({
            "request_id": "desktop-redirect-headers",
            "stream_id": header_source,
            "client": {
                "platform": "desktop",
                "can_play_direct": true,
                "max_width": 1920,
                "max_height": 1080,
                "video_codecs": ["h264"],
                "audio_codecs": ["aac"]
            },
            "position": 0
        }),
    )
    .await;
    let ready = settled(&app, desktop_start["id"].as_str().unwrap()).await;
    assert_eq!(ready["status"], "ready", "{ready}");
    assert_eq!(ready["delivery"]["kind"], "direct", "{ready}");
    assert_eq!(ready["delivery"]["url"], header_redirected, "{ready}");
    assert_eq!(
        ready["delivery"]["headers"]["authorization"],
        "Bearer fixture-token",
        "{ready}"
    );
    assert!(peer.outputs.lock().unwrap().is_empty());
}

#[tokio::test]
async fn unknown_sniffed_container_blocks_browser_and_roku_but_allows_desktop_and_android() {
    let (app, peer) = setup().await;
    gateway(&app, "first", 1);
    let source = register_fixture_source(
        &app,
        json!({"url": "https://source.fixture.invalid/opaque-no-extension", "name": "Opaque"}),
    );
    for platform in ["roku", "web"] {
        let start = admit(
            &app,
            json!({
                "request_id": format!("{platform}-unknown-container"),
                "stream_id": source,
                "client": {
                    "platform": platform,
                    "can_play_direct": true,
                    "containers": ["hls_fmp4", "mp4"],
                    "video": [{"codec": "h264", "max_height": 1080}],
                    "audio_codecs": ["aac"]
                },
                "position": 0
            }),
        )
        .await;
        let ready = settled(&app, start["id"].as_str().unwrap()).await;
        assert_eq!(ready["status"], "ready", "{platform}: {ready}");
        assert_eq!(ready["delivery"]["kind"], "gateway", "{platform}: {ready}");
    }
    assert_eq!(peer.outputs.lock().unwrap().len(), 2);

    for platform in ["desktop", "android", "android_tv"] {
        let start = admit(
            &app,
            json!({
                "request_id": format!("{platform}-unknown-container"),
                "stream_id": source,
                "client": {
                    "platform": platform,
                    "can_play_direct": true,
                    "containers": ["hls_fmp4", "mp4", "mkv"],
                    "video": [{"codec": "h264", "max_height": 1080}],
                    "audio_codecs": ["aac"]
                },
                "position": 0
            }),
        )
        .await;
        let ready = settled(&app, start["id"].as_str().unwrap()).await;
        assert_eq!(ready["status"], "ready", "{platform}: {ready}");
        assert_eq!(ready["delivery"]["kind"], "direct", "{platform}: {ready}");
    }
    assert_eq!(peer.outputs.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn cast_admission_emits_hls_segment_format_and_resumed_timeline_offset() {
    let (app, _peer) = setup().await;
    gateway(&app, "first", 1);
    let vod = source(&app);
    let h264 = json!([{"codec": "h264", "max_height": 1080}]);

    let mut fmp4_req = cast_body(&vod, "cast-fmp4-resumed", h264.clone(), json!(["aac"]));
    fmp4_req["position"] = json!(120.5);
    let start = admit(&app, fmp4_req).await;
    assert_eq!(start["hls_segment_format"], "fmp4", "{start}");
    assert_eq!(start["timeline_offset_seconds"], 120.5, "{start}");
    let id = start["id"].as_str().unwrap();
    let token = start["cast_token"].as_str().unwrap();
    let ready = settled(&app, id).await;
    assert_eq!(ready["status"], "ready", "{ready}");
    assert_eq!(ready["delivery"]["hls_segment_format"], "fmp4", "{ready}");
    let (status, frame) = cast_call(&app, token, "POST", &format!("/api/playback/{id}/first-frame"), Some("{}")).await;
    assert_eq!(status, StatusCode::OK, "{frame}");
    assert_eq!(frame["timeline_offset_seconds"], 120.5, "{frame}");

    let mut ts_req = cast_body(&vod, "cast-ts-only", h264.clone(), json!(["aac"]));
    ts_req["client"]["containers"] = json!(["hls_ts"]);
    let ts_start = admit(&app, ts_req).await;
    assert_eq!(ts_start["hls_segment_format"], "ts", "{ts_start}");
    assert!(ts_start.get("timeline_offset_seconds").is_none(), "{ts_start}");
    let ts_ready = settled(&app, ts_start["id"].as_str().unwrap()).await;
    assert_eq!(ts_ready["status"], "ready", "{ts_ready}");
    assert_eq!(ts_ready["delivery"]["hls_segment_format"], "ts", "{ts_ready}");

    let live = live_source_fixture(&app).await;
    let mut live_cc_req = cast_body(&live, "cast-live-subtitles", h264, json!(["aac"]));
    live_cc_req["subtitle_track"] = json!(1);
    let live_cc_start = admit(&app, live_cc_req).await;
    assert_eq!(live_cc_start["hls_segment_format"], "ts", "{live_cc_start}");
}

#[tokio::test]
async fn roku_receiver_forwards_eac3_channels_to_gateway() {
    let (app, peer) = setup().await;
    gateway(&app, "first", 1);
    let source = register_fixture_source(
        &app,
        json!({"url": "https://source.fixture.invalid/movie.mkv", "name": "Atmos Movie"}),
    );
    let start = admit(
        &app,
        json!({
            "request_id": "roku-eac3-8ch",
            "stream_id": source,
            "force_gateway": true,
            "client": {
                "platform": "roku",
                "can_play_direct": false,
                "containers": ["hls_fmp4", "mp4"],
                "video": [
                    {"codec": "h264", "max_height": 1080},
                    {"codec": "hevc", "max_height": 2160, "ten_bit": true, "hdr": ["hdr10"]}
                ],
                "audio_codecs": ["aac", "ac3", "eac3"],
                "eac3_channels": 8
            },
            "position": 0
        }),
    )
    .await;
    let ready = settled(&app, start["id"].as_str().unwrap()).await;
    assert_eq!(ready["status"], "ready", "{ready}");
    let outputs = peer.outputs.lock().unwrap();
    assert_eq!(outputs.len(), 1);
    assert_eq!(outputs[0]["receiver"]["eac3_channels"], 8);
}

#[tokio::test]
async fn cast_delivery_sends_translated_legacy_subtitle_values() {
    let (app, _peer) = setup().await;
    gateway(&app, "first", 1);
    let source = source(&app);
    let (_, defaults) = request(&app, "member-token-1", "GET", "/api/profiles/1/preferences", Value::Null).await;
    let mut legacy = defaults["preferences"].clone();
    legacy["subtitle_background_color"] = json!("#000000CC");
    legacy["subtitle_text_color"] = json!("#F5C542");
    legacy["subtitle_font_scale"] = json!(0.8);
    assert_eq!(
        request(&app, "member-token-1", "PUT", "/api/profiles/1/preferences", json!({"revision": 0, "preferences": legacy})).await.0,
        StatusCode::OK
    );
    let start = admit(&app, cast_body(&source, "cast-legacy-look", json!([{"codec":"h264","max_height":1080}]), json!(["aac"]))).await;
    let ready = settled(&app, start["id"].as_str().unwrap()).await;
    assert_eq!(ready["status"], "ready", "{ready}");
    assert_eq!(
        ready["delivery"]["subtitle_appearance"],
        json!({"font_scale": 0.75, "text_color": "#FFE16B", "background_color": "#BF000000", "edge_style": "auto", "lift": 0})
    );
}
