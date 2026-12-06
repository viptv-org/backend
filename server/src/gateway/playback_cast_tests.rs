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
            json!({"ten_bit":false,"hdr":false}),
        ),
        (
            json!([{"codec":"h264","max_height":1080},{"codec":"hevc","max_height":1080}]),
            json!(["aac","mp3"]),
            json!(["h264","hevc"]),
            json!(["aac"]),
            1080,
            json!({"ten_bit":false,"hdr":false}),
        ),
        (
            json!([{"codec":"h264","max_height":1080},{"codec":"hevc","max_height":2160,"ten_bit":true,"hdr":["hdr10"]}]),
            json!(["eac3","aac","ac3"]),
            json!(["h264","hevc"]),
            json!(["aac","ac3","eac3"]),
            2160,
            json!({"ten_bit":true,"hdr":true}),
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
