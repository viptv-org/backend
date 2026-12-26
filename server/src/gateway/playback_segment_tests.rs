use super::*;

async fn admitted(app: &App, request_id: &str) -> String {
    let source = source(app);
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
        app,
        "member-token-1",
        "POST",
        "/api/playback",
        body(&source, request_id, "roku"),
    )
    .await;
    let ready = settled(
        app,
        admission["id"]
            .as_str()
            .unwrap_or_else(|| panic!("admission: {admission}")),
    )
    .await;
    ready["id"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn segments_answer_nothing_for_a_playback_with_no_anime_identity() {
    let (app, _peer) = setup().await;
    gateway(&app, "first", 0);
    let id = admitted(&app, "segments-none").await;
    let (status, value) = request(
        &app,
        "member-token-1",
        "GET",
        &format!("/api/playback/{id}/segments"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value, json!({"segments":[]}));
}

#[tokio::test]
async fn segments_require_an_active_authorized_playback() {
    let (app, _peer) = setup().await;
    gateway(&app, "first", 0);
    let id = admitted(&app, "segments-lease").await;
    let (status, value) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/playback/fixture-unknown/segments",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(value["error_code"], "playback_not_found");
    app.gateway_playbacks.lapse_lease(&id);
    let (status, value) = request(
        &app,
        "member-token-1",
        "GET",
        &format!("/api/playback/{id}/segments"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::GONE);
    assert_eq!(value["error_code"], "playback_expired");
}

async fn theintrodb(status: StatusCode, body: Value) -> (String, tokio::task::JoinHandle<()>) {
    let routes = Router::new()
        .route("/", axum::routing::get(|| async { Json(json!([])) }))
        .route(
            "/media",
            axum::routing::get(move || async move { (status, Json(body)) }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let task = crate::test_support::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    (base, task)
}

fn name_the_source(app: &App, source: &str) {
    let ids = json!([{"namespace":"imdb","value":"tt7000001"},{"namespace":"tvdb","value":"700001"}]);
    let card = serde_json::from_value(json!({
        "identity":{"id":"tt7000001:1:2","kind":"series","ids":[],"episode":{"order":"aired","season":1,"episode":2},"edition":null},
        "parent_identity":{"id":"tt7000001","kind":"series","ids":ids,"episode":null,"edition":null},
        "metadata_origin":{"provider_id":"simkl","connection_id":null,"incarnation":null},
        "provider_id":"simkl","title":"Fixture episode","badges":[]
    }))
    .unwrap();
    let scoped = app.clone().with_lease(lease());
    let proof = crate::engine_v3::origins::MetadataProof::capture(&scoped, card).unwrap_or_else(|error| panic!("{}", error.1));
    let mut streams = app.streams.lock().unwrap();
    let entry = streams.get_mut(source).unwrap();
    entry.kind = "series".into();
    entry.metadata_proof = Some(proof);
}

#[tokio::test]
async fn an_outro_without_an_end_lasts_to_the_end_of_the_file_when_its_length_is_known() {
    for (platform, delivery, start_ms, end_ms) in [
        ("roku", "gateway", 570_000, 600_000),
        ("roku", "gateway", 600_000, 1_200_000),
        ("android", "direct", 570_000, 1_170_000),
    ] {
        let (mut app, _peer) = setup().await;
        gateway(&app, "first", 0);
        let outro = json!({"credits":[{"start_ms":start_ms,"end_ms":null}]});
        let (base, task) = theintrodb(StatusCode::OK, outro).await;
        app.cross_ids = Arc::new(crate::engine_v3::cross_ids::Service::fixture(&base));
        app.segments = Arc::new(crate::engine_v3::segments::Service::fixture(None, None, Some(&base), None));
        let source = source(&app);
        name_the_source(&app, &source);
        let (_, admission) = request(
            &app,
            "member-token-1",
            "POST",
            "/api/playback",
            body(&source, "open-ended-outro", platform),
        )
        .await;
        let ready = settled(&app, admission["id"].as_str().unwrap_or_else(|| panic!("admission: {admission}"))).await;
        assert_eq!(ready["delivery"]["kind"], delivery, "{ready}");
        let (status, value) = request(
            &app,
            "member-token-1",
            "GET",
            &format!("/api/playback/{}/segments", ready["id"].as_str().unwrap()),
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{value}");
        assert_eq!(
            value,
            json!({"segments":[{"kind":"credits","start_ms":start_ms,"end_ms":end_ms,"open_ended":true}]}),
            "{platform}"
        );
        task.abort();
    }
}

#[tokio::test]
async fn a_playback_learns_whether_its_empty_answer_is_final() {
    for (upstream, status, answer) in [
        (StatusCode::NOT_FOUND, StatusCode::OK, json!({"segments":[]})),
        (StatusCode::BAD_GATEWAY, StatusCode::SERVICE_UNAVAILABLE, json!("segments_unfinished")),
    ] {
        let (mut app, _peer) = setup().await;
        gateway(&app, "first", 0);
        let (base, task) = theintrodb(upstream, Value::Null).await;
        app.cross_ids = Arc::new(crate::engine_v3::cross_ids::Service::fixture(&base));
        app.segments = Arc::new(crate::engine_v3::segments::Service::fixture(None, None, Some(&base), None));
        let source = source(&app);
        name_the_source(&app, &source);
        let (_, admission) = request(
            &app,
            "member-token-1",
            "POST",
            "/api/playback",
            body(&source, "unfinished-segments", "roku"),
        )
        .await;
        let ready = settled(&app, admission["id"].as_str().unwrap_or_else(|| panic!("admission: {admission}"))).await;
        let (answered, value) = request(
            &app,
            "member-token-1",
            "GET",
            &format!("/api/playback/{}/segments", ready["id"].as_str().unwrap()),
            Value::Null,
        )
        .await;
        let code = value["error_code"].clone();
        assert_eq!((answered, if code.is_null() { value } else { code }), (status, answer), "{upstream}");
        task.abort();
    }
}
