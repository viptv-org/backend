use super::*;
async fn subtitles(app: &App, media: &str) -> String {
    let (status, value) = request(
        app,
        "member-token-1",
        "GET",
        &format!("/api/subtitles/movie/{media}"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    value["candidates"][0]["id"].as_str().unwrap().into()
}
#[tokio::test]
async fn external_caption_attach_requires_exact_media_scope_and_an_advertised_gateway() {
    let (mut app, peer) = setup().await;
    gateway(&app, "first", 1);
    app.addons.allow_test_loopback = true;
    let source = source(&app);
    app.streams
        .lock()
        .unwrap()
        .get_mut(&source)
        .unwrap()
        .media_id = Some("tt1".into());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let reads = Arc::new(AtomicUsize::new(0));
    let fetched = reads.clone();
    let routes=Router::new().route("/subtitles/movie/:media",axum::routing::get(move||async move{Json(json!({"subtitles":[{"lang":"eng","url":format!("http://{address}/private-caption.srt")}]}))}))
        .route("/private-caption.srt",axum::routing::get(move|headers:axum::http::HeaderMap|{let fetched=fetched.clone();async move {
            assert!(!headers.contains_key("authorization"));assert!(!headers.contains_key("cookie"));fetched.fetch_add(1,Ordering::SeqCst);
            ([("content-type","application/x-subrip; charset=windows-1252")],b"1\n00:00:01,000 --> 00:00:03,000\nCaf\xe9\n".to_vec())
        }}));
    let addon = crate::test_support::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    app.db.lock().unwrap().execute("INSERT INTO addons(id,name,manifest_url,manifest,account_id) VALUES(2,'Caption addon',?1,?2,1)",crate::params![format!("http://{address}/manifest.json"),json!({"id":"caption","name":"Caption addon","version":"1","resources":["subtitles"],"types":["movie"]}).to_string()]).unwrap();
    crate::test_support::encrypt_fixture_sources(&app);
    peer.mode.store(10, Ordering::SeqCst);
    let (_, started) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        body(&source, "caption-owned", "roku"),
    )
    .await;
    let id = started["id"].as_str().unwrap();
    let ready = settled(&app, id).await;
    assert_eq!(ready["delivery"]["external_subtitles_supported"], true);
    assert_eq!(ready["delivery"]["provider_subtitles_version"], 1);
    assert_eq!(ready["delivery"]["subtitles_supported"], false);
    assert_eq!(ready["actions"]["tracks"], true);
    // Roku implements native captionStyle, so subtitle styling is advertised.
    assert_eq!(ready["actions"]["subtitle_style"], true);
    let endpoint = format!("/api/playback/{id}/subtitles");
    let wrong = subtitles(&app, "tt2").await;
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "POST",
            &endpoint,
            json!({"subtitle_id":wrong})
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(reads.load(Ordering::SeqCst), 0);
    let selected = subtitles(&app, "tt1").await;
    assert_eq!(
        request(
            &app,
            "member-token-2",
            "POST",
            &endpoint,
            json!({"subtitle_id":selected})
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    let (status, caption) = request(
        &app,
        "member-token-1",
        "POST",
        &endpoint,
        json!({"subtitle_id":selected}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{caption}");
    assert_eq!(caption["format"], "srt");
    assert_eq!(caption["language"], "eng");
    assert!(caption["canonical_vtt"].as_str().unwrap().contains("Café"));
    assert_eq!(caption["subtitle_hash"],format!("{:x}",Sha256::digest(caption["canonical_vtt"].as_str().unwrap().as_bytes())));
    let sync_endpoint=format!("/api/playback/{id}/subtitle-sync");
    let (status,sync)=request(&app,"member-token-1","POST",&sync_endpoint,json!({"subtitle_id":selected})).await;
    assert_eq!(status,StatusCode::OK,"{sync}");assert_eq!(sync["state"],"unavailable");assert_eq!(sync["subtitle_hash"],caption["subtitle_hash"]);
    assert_eq!(request(&app,"member-token-2","GET",&sync_endpoint,Value::Null).await.0,StatusCode::NOT_FOUND);
    let (status,manual)=request(&app,"member-token-1","PUT",&sync_endpoint,json!({"revision":1,"manual":true})).await;
    assert_eq!(status,StatusCode::OK,"{manual}");assert_eq!(manual["revision"],2);assert_eq!(manual["manual"],true);
    assert_ne!(request(&app,"member-token-1","PUT",&sync_endpoint,json!({"revision":1,"manual":false})).await.0,StatusCode::OK);
    {
        let mut records=peer.sync_records.lock().unwrap();
        for record in records.values_mut(){record["audio_identity"]=json!("different_dub");}
    }
    assert_ne!(request(&app,"member-token-1","GET",&sync_endpoint,Value::Null).await.0,StatusCode::OK);
    {
        let mut records=peer.sync_records.lock().unwrap();
        for record in records.values_mut(){record["audio_identity"]=json!("audio_fixture");}
    }
    assert_eq!(request(&app,"member-token-1","DELETE",&sync_endpoint,json!({"playback_generation":sync["playback_generation"]})).await.0,StatusCode::OK);
    assert_ne!(request(&app,"member-token-1","GET",&sync_endpoint,Value::Null).await.0,StatusCode::OK);
    assert!(caption["url"]
        .as_str()
        .unwrap()
        .starts_with("https://first.gateway.invalid/base/media/"));
    assert!(!caption.to_string().contains("private-caption"));
    assert!(!caption.to_string().contains("member-token"));
    let uploads = peer.captions.lock().unwrap();
    assert_eq!(uploads.len(), 1);
    assert!(uploads[0]["content_vtt"].as_str().unwrap().contains("Café"));
    drop(uploads);
    let _replacement_discovery = subtitles(&app, "tt2").await;
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "POST",
            &endpoint,
            json!({"subtitle_id":selected})
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        reads.load(Ordering::SeqCst),
        1,
        "retained normalized content avoids another provider request"
    );
    let (_, replacement) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        body(&source, "caption-replacement", "roku"),
    )
    .await;
    let replacement = replacement["id"].as_str().unwrap();
    assert_eq!(
        settled(&app, replacement).await["delivery"]["external_subtitles_supported"],
        true
    );
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "POST",
            &format!("/api/playback/{replacement}/subtitles"),
            json!({"subtitle_id":selected})
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        reads.load(Ordering::SeqCst),
        1,
        "new viewer reuses the same retained selection and text"
    );
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "POST",
            &endpoint,
            json!({"subtitle_id":selected,"url":"https://private.invalid"})
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    peer.mode.store(0, Ordering::SeqCst);
    let (_, old) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        body(&source, "caption-old-gateway", "roku"),
    )
    .await;
    let old = old["id"].as_str().unwrap();
    assert_eq!(
        settled(&app, old).await["delivery"]["external_subtitles_supported"],
        false
    );
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "POST",
            &format!("/api/playback/{old}/subtitles"),
            json!({"subtitle_id":selected})
        )
        .await
        .0,
        StatusCode::UNPROCESSABLE_ENTITY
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
            &endpoint,
            json!({"subtitle_id":selected})
        )
        .await
        .0,
        StatusCode::GONE
    );
    assert_eq!(peer.captions.lock().unwrap().len(), 3);
    assert_eq!(
        app.db
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM progress", [], |r| r.get::<_, u64>(0))
            .unwrap(),
        0
    );
    app.db.lock().unwrap().execute("INSERT INTO engine_profile_configuration(profile_id,account_id,value,revision) VALUES(1,1,'{}',1) ON CONFLICT(profile_id) DO UPDATE SET revision=revision+1",[]).unwrap();
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "POST",
            &format!("/api/playback/{replacement}/subtitles"),
            json!({"subtitle_id":selected})
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        reads.load(Ordering::SeqCst),
        1,
        "cached content cannot bypass configuration revocation"
    );
    addon.abort();
}

#[tokio::test]
async fn direct_play_exposes_external_subtitles_and_survives_unrelated_addon_install() {
    let (mut app, _peer) = setup().await;
    app.addons.allow_test_loopback = true;
    let source = source(&app);
    {
        let mut streams = app.streams.lock().unwrap();
        let entry = streams.get_mut(&source).unwrap();
        entry.media_id = Some("tt1".into());
        entry.url = "https://cdn.example.com/movie.mp4".into();
        entry.headers.clear();
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let routes = Router::new()
        .route(
            "/subtitles/movie/:media",
            axum::routing::get(move || async move {
                Json(json!({"subtitles":[{"lang":"eng","url":format!("http://{address}/direct.srt")}]}))
            }),
        )
        .route(
            "/direct.srt",
            axum::routing::get(|| async {
                (
                    [("content-type", "application/x-subrip")],
                    b"1\n00:00:01,000 --> 00:00:04,000\nDirect Play caption\n".to_vec(),
                )
            }),
        );
    let addon = crate::test_support::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    app.db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO addons(id,name,manifest_url,manifest,account_id) VALUES(2,'OpenSubtitles',?1,?2,1)",
            crate::params![
                format!("http://{address}/manifest.json"),
                json!({"id":"opensubs","name":"OpenSubtitles","version":"1","resources":["subtitles"],"types":["movie"]}).to_string()
            ],
        )
        .unwrap();
    crate::test_support::encrypt_fixture_sources(&app);

    let req = body(&source, "direct-captions", "android");
    let (status, started) = request(&app, "member-token-1", "POST", "/api/playback", req).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{started}");
    let id = started["id"].as_str().unwrap();
    let ready = settled(&app, id).await;
    assert_eq!(ready["delivery"]["kind"], "direct", "{ready}");
    assert_eq!(ready["delivery"]["external_subtitles_supported"], true, "{ready}");
    assert_eq!(ready["delivery"]["provider_subtitles_version"], 1, "{ready}");
    assert_eq!(ready["actions"]["tracks"], true, "{ready}");

    let selected = subtitles(&app, "tt1").await;
    let (cap_status, caption) = request(
        &app,
        "member-token-1",
        "POST",
        &format!("/api/playback/{id}/subtitles"),
        json!({"subtitle_id": selected}),
    )
    .await;
    assert_eq!(cap_status, StatusCode::OK, "{caption}");
    assert!(caption["canonical_vtt"]
        .as_str()
        .unwrap()
        .contains("Direct Play caption"));
    assert_eq!(
        caption["subtitle_hash"],
        format!("{:x}", Sha256::digest(caption["canonical_vtt"].as_str().unwrap().as_bytes()))
    );

    // Installing another addon bumps engine_profile_configuration.revision while
    // keeping existing producers enabled: active playback heartbeat must succeed.
    app.db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO engine_profile_configuration(profile_id,account_id,value,revision) VALUES(1,1,?1,2) ON CONFLICT(profile_id) DO UPDATE SET value=excluded.value, revision=revision+1",
            crate::params![json!({
                "scope": {"profile_id": "1", "revision": 2},
                "assignments": [
                    {"connection_id": "stremio:1", "enabled": ["sources"]},
                    {"connection_id": "stremio:2", "enabled": ["subtitles"]}
                ],
                "priorities": {}
            }).to_string()],
        )
        .unwrap();
    let (hb_status, hb) = request(
        &app,
        "member-token-1",
        "POST",
        &format!("/api/playback/{id}/heartbeat"),
        json!({}),
    )
    .await;
    assert_eq!(hb_status, StatusCode::OK, "unrelated addon install should not kill active playback: {hb}");

    addon.abort();
}
