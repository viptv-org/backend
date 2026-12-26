use super::*;

#[tokio::test]
async fn canonical_resume_is_opt_in_explicit_position_wins_and_retries_keep_admission_snapshot() {
    let app = fixture();
    let source = source(&app);
    {
        let mut streams = app.streams.lock().unwrap();
        let entry = streams.get_mut(&source).unwrap();
        entry.media_id = Some("opaque-original-episode".into());
        entry.kind = "series".into();
    }
    app.db.lock().unwrap().execute("INSERT INTO progress(profile_id,id,type,name,position,duration,updated_at) VALUES(1,'opaque-original-episode','series','Episode',12.5,100,1),(1,'mapped-imdb-episode','series','Other',80,100,1)",[]).unwrap();
    let mut resume = body(&source, "canonical_resume", "android");
    resume["resume"] = json!(true);
    let (status, started) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        resume.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{started}");
    let id = started["id"].as_str().unwrap();
    let first = settled(&app, id).await;
    assert_eq!(first["delivery"]["position"], 12.5);
    app.db
        .lock()
        .unwrap()
        .execute(
            "UPDATE progress SET position=20 WHERE id='opaque-original-episode'",
            [],
        )
        .unwrap();
    let (status, repeated) =
        request(&app, "member-token-1", "POST", "/api/playback", resume).await;
    assert_eq!(status, StatusCode::OK, "{repeated}");
    assert_eq!(repeated["id"], id);
    assert_eq!(repeated["delivery"]["position"], 12.5);
    for (attempt, resume, position, expected) in [
        ("legacy_zero", false, 0.0, 0.0),
        ("explicit_seek", true, 4.25, 4.25),
        ("fresh_resume", true, 0.0, 20.0),
    ] {
        let mut body = body(&source, attempt, "android");
        body["resume"] = json!(resume);
        body["position"] = json!(position);
        let (status, started) =
            request(&app, "member-token-1", "POST", "/api/playback", body).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{started}");
        assert_eq!(
            settled(&app, started["id"].as_str().unwrap()).await["delivery"]["position"],
            expected
        );
    }
    let mut forged = body(&source, "client_forged_identity", "android");
    forged["resume"] = json!(true);
    forged["media_id"] = json!("mapped-imdb-episode");
    assert_eq!(
        request(&app, "member-token-1", "POST", "/api/playback", forged)
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn unsafe_direct_probe_falls_back_to_registered_gateway_or_fails_without_raw_delivery() {
    let (mut app, peer) = setup().await;
    app.direct_probe = Arc::new(super::super::direct_probe::Probe::default());
    let source = source(&app);
    let (_, start) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        body(&source, "unsafe_without_gateway", "android"),
    )
    .await;
    let failed = settled(&app, start["id"].as_str().unwrap()).await;
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["error_code"], "gateway_required");
    assert!(failed["delivery"].is_null());
    assert!(peer.inputs.lock().unwrap().is_empty());
    gateway(&app, "first", 0);
    let (_, start) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        body(&source, "unsafe_with_gateway", "android"),
    )
    .await;
    let ready = settled(&app, start["id"].as_str().unwrap()).await;
    assert_eq!(ready["delivery"]["kind"], "gateway");
    assert_eq!(peer.inputs.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn gateway_resume_reports_applied_source_clock_and_renew_retains_delivery() {
    let (app, peer) = setup().await;
    gateway(&app, "first", 0);
    let source = source(&app);
    let mut body = body(&source, "gateway_source_clock", "android");
    body["position"] = json!(48.6);
    body["force_gateway"] = json!(true);
    let (status, created) = request(&app, "member-token-1", "POST", "/api/playback", body).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let id = created["id"].as_str().unwrap();
    let ready = settled(&app, id).await;
    assert_eq!(ready["delivery"]["kind"], "gateway");
    assert_eq!(ready["delivery"]["position"], 0.0);
    assert_eq!(ready["delivery"]["timeline_offset_seconds"], 48.6);
    assert_eq!(ready["delivery"]["duration"], 600.0);
    assert_eq!(peer.inputs.lock().unwrap().len(), 1);
    let (_, renewed) = request(
        &app,
        "member-token-1",
        "POST",
        &format!("/api/playback/{id}/heartbeat"),
        json!({}),
    )
    .await;
    assert_eq!(renewed["delivery"], ready["delivery"]);
}

#[tokio::test]
async fn negotiated_native_mp4_keeps_the_requested_client_position() {
    let (app, peer) = setup().await;
    gateway(&app, "first", 0);
    peer.mode.store(9, Ordering::SeqCst);
    let source = source(&app);
    let mp4 = &["hls_fmp4", "mp4"][..];
    for (index, (platform, containers, force_gateway, expected, stereo)) in [
        ("android", &[][..], true, "mp4", false),
        ("android_tv", &[][..], false, "hls", true),
        ("android_tv", mp4, false, "mp4", true),
        ("android_tv", &["hls_ts"][..], false, "hls", true),
        ("web", &[][..], true, "hls", false),
        ("roku", &[][..], false, "hls", true),
        ("roku", mp4, false, "mp4", true),
        ("tizen", mp4, true, "mp4", true),
        ("vizio", mp4, true, "hls", true),
    ].into_iter().enumerate() {
        let mut input = body(&source, &format!("native_mp4_{index}"), platform);
        input["force_gateway"] = json!(force_gateway);
        input["position"] = json!(48.6);
        if !containers.is_empty() {
            input["client"]["containers"] = json!(containers);
            input["client"]["video"] = json!([{"codec":"h264","max_height":1080,"max_level":41}]);
        }
        if platform == "tizen" || platform == "vizio" {
            input["client"]["can_play_direct"] = json!(false);
        }
        let (status, created) = request(&app, "member-token-1", "POST", "/api/playback", input).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{platform}: {created}");
        let id = created["id"].as_str().unwrap();
        let ready = settled(&app, id).await;
        assert_eq!(ready["delivery"]["format"], expected, "{platform}: {ready}");
        assert_eq!(ready["delivery"]["position"], if expected == "mp4" { 48.6 } else { 0.0 });
        assert_eq!(ready["delivery"]["timeline_offset_seconds"], if expected == "mp4" { 0.0 } else { 48.6 });
        let outputs = peer.outputs.lock().unwrap();
        assert_eq!(outputs[index]["protocol"], if expected == "mp4" { "native_mp4" } else { "hls" });
        assert_eq!(outputs[index]["audio_policy"], if stereo { json!("stereo_aac") } else { Value::Null });
    }
}

#[tokio::test]
async fn prepared_webos_playback_waits_until_promotion_for_media_inspection() {
    let (app, peer) = setup().await;
    gateway(&app, "first", 0);
    peer.mode.store(9, Ordering::SeqCst);
    let source = source(&app);
    app.streams.lock().unwrap().get_mut(&source).unwrap().media_facts.container = Some("mkv".into());
    let mut input = body(&source, "prepared-webos", "webos");
    input["prepare"] = json!(true);
    input["client"]["containers"] = json!(["hls_fmp4", "mp4"]);
    input["client"]["video"] = json!([{"codec":"h264","max_height":1080,"max_level":41}]);
    let (status, created) = request(&app, "member-token-1", "POST", "/api/playback", input).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["plan"]["kind"], "gateway");
    assert!(peer.outputs.lock().unwrap().is_empty());
    let id = created["id"].as_str().unwrap();
    assert_eq!(promote(&app, id, Value::Null).await.0, StatusCode::ACCEPTED);
    let ready = settled(&app, id).await;
    assert_eq!(ready["delivery"]["format"], "mp4", "{ready}");
    let outputs = peer.outputs.lock().unwrap();
    assert_eq!(outputs[0]["protocol"], "native_mp4");
    assert_eq!(outputs[0]["audio_policy"], "stereo_aac");
}

#[tokio::test]
async fn subtitles_off_and_audio_language_allow_direct_play_and_web_mp4_unlocks_native_mp4_proxy() {
    let (app, peer) = setup().await;
    let http_src = source(&app);
    let scoped = app.clone().with_lease(lease());
    let (https_sources, _) = scoped.register(
        "addon:1",
        vec![json!({"url":"https://source.fixture.invalid/movie.mp4","name":"Fixture HTTPS"})],
        "movie",
    );
    let https_src = https_sources[0]["id"].as_str().unwrap().to_owned();

    // iOS with http:// requires gateway (same HTTPS gate as Web/WebOS/Roku).
    let ios_http = body(&http_src, "ios_http_requires_gw", "ios");
    let (status, denied) = request(&app, "member-token-1", "POST", "/api/playback", ios_http).await;
    assert_eq!(status, StatusCode::CONFLICT, "{denied}");
    assert_eq!(denied["error_code"], "gateway_required");

    // subtitles_off: true + audio_language: Some("fr") MUST allow Direct Play over HTTPS without a gateway.
    let mut direct_req = body(&https_src, "direct_subs_off_audio_lang", "web");
    direct_req["subtitles_off"] = json!(true);
    direct_req["audio_language"] = json!("fr");
    let (status, created) = request(&app, "member-token-1", "POST", "/api/playback", direct_req).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let ready = settled(&app, created["id"].as_str().unwrap()).await;
    assert_eq!(ready["status"], "ready", "{ready}");
    assert_eq!(ready["delivery"]["kind"], "direct");
    assert_eq!(ready["delivery"]["preferences"]["audio_language"], "fr");
    assert_eq!(ready["delivery"]["preferences"]["subtitles_enabled"], false);
    assert!(ready["delivery"]["preferences"]["subtitle_language"].is_null());

    // Web client declaring `containers: ["hls_fmp4", "mp4"]` unlocks native_mp4 Gateway Range Proxy
    // with `external_subtitles_supported: true` even when external_captions is empty.
    gateway(&app, "first", 0);
    peer.mode.store(9, Ordering::SeqCst);
    let mut web_mp4 = body(&https_src, "web_native_mp4_proxy", "web");
    web_mp4["force_gateway"] = json!(true);
    web_mp4["client"]["containers"] = json!(["hls_fmp4", "mp4"]);
    web_mp4["client"]["video"] = json!([{"codec": "h264", "max_height": 1080}]);
    let (status, created) = request(&app, "member-token-1", "POST", "/api/playback", web_mp4).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let ready = settled(&app, created["id"].as_str().unwrap()).await;
    assert_eq!(ready["status"], "ready", "{ready}");
    assert_eq!(ready["delivery"]["kind"], "gateway");
    assert_eq!(ready["delivery"]["format"], "mp4");
    assert_eq!(ready["delivery"]["mode"], "direct");
    assert_eq!(ready["delivery"]["external_subtitles_supported"], true);
    assert_eq!(peer.outputs.lock().unwrap()[0]["protocol"], "native_mp4");
}

#[tokio::test]
async fn tizen_release_codec_and_hdr_claims_require_inspection() {
    let (app, peer) = setup().await;
    let _ = source(&app);
    let scoped = app.clone().with_lease(lease());
    let (streams, err) = scoped.register(
        "addon:1",
        vec![
            json!({
                "url": "https://source.fixture.invalid/remux-dts.mkv",
                "name": "Tizen DTS",
                "title": "Movie.2024.1080p.BluRay.REMUX.H.264.DTS-HD.MA.5.1-GRP.mkv"
            }),
            json!({
                "url": "https://source.fixture.invalid/remux-truehd.mkv",
                "name": "Tizen TrueHD",
                "title": "Movie.2024.1080p.BluRay.REMUX.H.264.TrueHD.7.1-GRP.mkv"
            }),
            json!({
                "url": "https://source.fixture.invalid/mp4-ac3.mp4",
                "name": "MP4 AC3",
                "title": "Movie.2024.1080p.WEB-DL.H264.AC3-GRP.mp4"
            }),
            json!({
                "url": "https://source.fixture.invalid/hevc-aac.mp4",
                "name": "HEVC AAC",
                "title": "Movie.2024.2160p.WEB-DL.HEVC.AAC-GRP.mp4"
            }),
            json!({
                "url": "https://source.fixture.invalid/hi10p.mkv",
                "name": "Hi10P",
                "title": "Anime.01.1080p.x264.Hi10P.AAC-GRP.mkv"
            }),
            json!({
                "url": "https://source.fixture.invalid/dv-p5.mp4",
                "name": "DV P5",
                "title": "Show.S01E01.2160p.WEB-DL.DV.P5.HEVC.EAC3-GRP.mp4"
            }),
            json!({
                "url": "https://source.fixture.invalid/avc-eac3.mp4",
                "name": "AVC EAC3",
                "title": "Movie.2024.1080p.WEB-DL.H.264.DDP5.1-GRP.mp4"
            }),
        ],
        "movie",
    );
    assert!(err.is_none(), "{err:?}");
    let id_of = |idx: usize| streams[idx]["id"].as_str().unwrap().to_owned();

    let tizen_req = |stream_id: &str, req_id: &str| {
        json!({
            "request_id": req_id,
            "stream_id": stream_id,
            "client": {
                "platform": "tizen",
                "can_play_direct": true,
                "max_width": 3840,
                "max_height": 2160,
                "video_codecs": ["h264", "hevc"],
                "audio_codecs": ["aac", "ac3", "eac3"],
                "containers": ["hls_fmp4", "mp4", "mkv"],
                "video": [
                    {"codec": "h264", "max_height": 1080},
                    {"codec": "hevc", "max_height": 2160, "ten_bit": true, "hdr": ["hdr10"]}
                ]
            },
            "position": 0
        })
    };

    for (idx, req_id) in [
        (0, "tizen_dts"),
        (1, "tizen_truehd"),
        (4, "tizen_hi10p"),
        (5, "tizen_dv_p5"),
        (6, "tizen_avc_eac3"),
    ] {
        let (status, resp) = request(
            &app,
            "member-token-1",
            "POST",
            "/api/playback",
            tizen_req(&id_of(idx), req_id),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{req_id}: {resp}");
        assert_eq!(resp["error_code"], "gateway_required", "{req_id}: {resp}");
    }

    // AAC-only Web client MUST reject AC3 MP4 and HEVC MP4 for Direct Play.
    for (idx, req_id) in [(2, "web_ac3_mp4"), (3, "web_hevc_mp4")] {
        let (status, resp) = request(
            &app,
            "member-token-1",
            "POST",
            "/api/playback",
            body(&id_of(idx), req_id, "web"),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{req_id}: {resp}");
        assert_eq!(resp["error_code"], "gateway_required", "{req_id}: {resp}");
    }

    let mut dv_capable = tizen_req(&id_of(5), "tizen_dv_supported");
    dv_capable["client"]["video"][1]["hdr"] = json!(["hdr10", "dolby_vision"]);
    let (status, response) = request(&app, "member-token-1", "POST", "/api/playback", dv_capable).await;
    assert_eq!(status, StatusCode::CONFLICT, "{response}");
    assert_eq!(response["error_code"], "gateway_required", "{response}");

    gateway(&app, "first", 0);
    let (status, gw_dts) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        tizen_req(&id_of(0), "tizen_dts_gw"),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{gw_dts}");
    let ready = settled(&app, gw_dts["id"].as_str().unwrap()).await;
    assert_eq!(ready["delivery"]["kind"], "gateway", "{ready}");
    assert_eq!(peer.outputs.lock().unwrap()[0]["audio_policy"], "stereo_aac");
}

#[tokio::test]
async fn android_tv_without_flac_sends_debrid_flac_releases_with_unknown_media_facts_to_the_gateway() {
    let (app, peer) = setup().await;
    let _ = source(&app);
    gateway(&app, "first", 0);
    let scoped = app.clone().with_lease(lease());
    let releases = [
        json!({"name": "TorBox\n1080p", "title": "Movie.2019.1080p.BluRay.REMUX.AVC.FLAC.2.0-GRP\n💾 6.5 GB"}),
        json!({"name": "[TB+] Torrentio\n1080p", "title": "[GRP] Movie (2019) [BD Remux 1080p AVC FLAC Dual Audio]\n👤 12 💾 6.5 GB ⚙️ Tracker"}),
        json!({"name": "TorBox\n1080p", "description": "Movie 2019 BDRemux 1080p AVC 2xFLAC Dual Audio"}),
        json!({"name": "TorBox\n1080p", "title": "Movie (2019)", "behaviorHints": {"filename": "Movie.2019.1080p.BluRay.Remux.AVC.FLAC2.0x2-GRP.mkv"}}),
        json!({"name": "TorBox\n1080p", "title": "Movie.2019.1080p.BluRay.REMUX.AVC.TrueHD7.1.Atmos-GRP"}),
        json!({"name": "TorBox\n1080p", "title": "Movie.2019.1080p.WEB-DL.AVC.Opus5.1-GRP"}),
        json!({"name": "TorBox\n1080p", "description": "Movie (2019)\n🎞️ BluRay REMUX | 🎧 FLAC 2.0 | 💾 6.5 GB"}),
    ];
    let raw = releases
        .iter()
        .enumerate()
        .map(|(index, release)| {
            let mut release = release.clone();
            release["url"] = json!(format!("https://debrid.fixture.invalid/{index}/remux.mkv"));
            release
        })
        .collect();
    let (streams, err) = scoped.register("addon:1", raw, "movie");
    assert!(err.is_none(), "{err:?}");
    assert_eq!(streams.len(), releases.len());
    for (index, stream) in streams.iter().enumerate() {
        let mut start = body(stream["id"].as_str().unwrap(), &format!("android_tv_flac_{index}"), "android_tv");
        start["client"]["video_codecs"] = json!(["h264", "hevc"]);
        start["client"]["audio_codecs"] = json!(["aac", "ac3", "eac3"]);
        let (status, created) = request(&app, "member-token-1", "POST", "/api/playback", start).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{index}: {created}");
        let ready = settled(&app, created["id"].as_str().unwrap()).await;
        assert_eq!(ready["delivery"]["kind"], "gateway", "{index} {}: {ready}", releases[index]);
    }
    assert_eq!(peer.outputs.lock().unwrap().len(), releases.len());
}

#[tokio::test]
async fn direct_play_gates_primary_audio_resolution_ten_bit_and_hdr() {
    let (mut app, _peer) = setup().await;
    let _ = source(&app);
    let scoped = app.clone().with_lease(lease());
    let (streams, err) = scoped.register(
        "addon:1",
        vec![
            json!({
                "url": "https://source.fixture.invalid/primary-truehd.mp4",
                "name": "Primary TrueHD",
                "audio_codecs": ["truehd", "ac3"],
                "title": "Movie.2024.1080p.WEB-DL.H.264-GRP.mp4"
            }),
            json!({
                "url": "https://source.fixture.invalid/primary-ac3.mp4",
                "name": "Primary AC3",
                "audio_codecs": ["ac3", "truehd"],
                "title": "Movie.2024.1080p.WEB-DL.H.264-GRP.mp4"
            }),
            json!({
                "url": "https://source.fixture.invalid/uhd.mp4",
                "name": "UHD",
                "quality_height": 2160,
                "title": "Movie.2024.2160p.WEB-DL.H.264-GRP.mp4"
            }),
            json!({
                "url": "https://source.fixture.invalid/hevc10.mp4",
                "name": "HEVC 10-bit",
                "quality_height": 1080,
                "video_codec": "hevc",
                "video_ten_bit": true,
                "title": "Movie.2024.1080p.WEB-DL.HEVC-GRP.mp4"
            }),
            json!({
                "url": "https://source.fixture.invalid/hdr10.mp4",
                "name": "HDR10",
                "quality_height": 1080,
                "video_codec": "hevc",
                "video_ten_bit": true,
                "dynamic_range": ["hdr10"],
                "title": "Movie.2024.1080p.WEB-DL.HEVC.HDR10-GRP.mp4"
            }),
            json!({
                "url": "https://source.fixture.invalid/hlg.mp4",
                "name": "HLG",
                "quality_height": 1080,
                "video_codec": "hevc",
                "video_ten_bit": true,
                "dynamic_range": ["hlg"],
                "title": "Show.S01E01.1080p.WEB-DL.HEVC.HLG-GRP.mp4"
            }),
        ],
        "movie",
    );
    assert!(err.is_none(), "{err:?}");
    let id_of = |idx: usize| streams[idx]["id"].as_str().unwrap().to_owned();
    let probe_urls = [
        "https://source.fixture.invalid/primary-truehd.mp4",
        "https://source.fixture.invalid/primary-ac3.mp4",
        "https://source.fixture.invalid/uhd.mp4",
        "https://source.fixture.invalid/hevc10.mp4",
        "https://source.fixture.invalid/hdr10.mp4",
        "https://source.fixture.invalid/hlg.mp4",
    ]
    .into_iter()
    .map(|url| {
        (
            url.to_owned(),
            crate::gateway::direct_probe::SniffedContainer::Mp4,
        )
    })
    .collect();
    app.direct_probe = std::sync::Arc::new(
        crate::gateway::direct_probe::Probe::fixture_with_containers(probe_urls),
    );

    let client = |video: Value, hdr_mode: Option<&str>| {
        let mut client = json!({
            "platform": "web",
            "can_play_direct": true,
            "max_width": 3840,
            "max_height": 2160,
            "video_codecs": ["h264", "hevc"],
            "audio_codecs": ["aac", "ac3", "eac3"],
            "containers": ["hls_fmp4", "mp4"],
            "video": video
        });
        if let Some(mode) = hdr_mode {
            client["hdr_mode"] = json!(mode);
        }
        client
    };
    let hd_video = || {
        json!([
            {"codec": "h264", "max_height": 1080},
            {"codec": "hevc", "max_height": 2160, "ten_bit": true, "hdr": ["hdr10", "hlg"]}
        ])
    };

    let (status, rejected) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        json!({"request_id": "primary_truehd", "stream_id": id_of(0), "client": client(hd_video(), None), "position": 0}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{rejected}");
    assert_eq!(rejected["error_code"], "gateway_required", "{rejected}");

    let (status, accepted) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        json!({"request_id": "primary_ac3", "stream_id": id_of(1), "client": client(hd_video(), None), "position": 0}),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
    let ready = settled(&app, accepted["id"].as_str().unwrap()).await;
    assert_eq!(ready["delivery"]["kind"], "direct", "{ready}");

    let mut limited = client(hd_video(), None);
    limited["max_height"] = json!(1080);
    let (status, rejected) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        json!({"request_id": "too_tall", "stream_id": id_of(2), "client": limited, "position": 0}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{rejected}");
    assert_eq!(rejected["error_code"], "gateway_required", "{rejected}");

    let eight_bit = json!([
        {"codec": "h264", "max_height": 1080},
        {"codec": "hevc", "max_height": 2160, "ten_bit": false}
    ]);
    let (status, rejected) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        json!({"request_id": "ten_bit_reject", "stream_id": id_of(3), "client": client(eight_bit, None), "position": 0}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{rejected}");
    let (status, accepted) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        json!({"request_id": "ten_bit_ok", "stream_id": id_of(3), "client": client(hd_video(), None), "position": 0}),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");

    let sdr_video = json!([
        {"codec": "h264", "max_height": 1080},
        {"codec": "hevc", "max_height": 2160, "ten_bit": true, "hdr": []}
    ]);
    let (status, rejected) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        json!({"request_id": "hdr10_reject", "stream_id": id_of(4), "client": client(sdr_video, None), "position": 0}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{rejected}");
    let (status, accepted) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        json!({"request_id": "hdr10_ok", "stream_id": id_of(4), "client": client(hd_video(), None), "position": 0}),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
    let (status, rejected) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        json!({"request_id": "hdr_off", "stream_id": id_of(4), "client": client(hd_video(), Some("off")), "position": 0}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{rejected}");

    let hdr10_only = json!([
        {"codec": "h264", "max_height": 1080},
        {"codec": "hevc", "max_height": 2160, "ten_bit": true, "hdr": ["hdr10"]}
    ]);
    let (status, rejected) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        json!({"request_id": "hlg_reject", "stream_id": id_of(5), "client": client(hdr10_only, None), "position": 0}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{rejected}");
    let (status, accepted) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        json!({"request_id": "hlg_ok", "stream_id": id_of(5), "client": client(hd_video(), None), "position": 0}),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
}
