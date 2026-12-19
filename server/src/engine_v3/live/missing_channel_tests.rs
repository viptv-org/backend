use super::*;
use crate::{auth_integration_tests::fixture, test_support::request};

fn legacy() -> App {
    let app = fixture();
    app.db.lock().unwrap().execute_batch("INSERT INTO providers(id,name,url,username,password,enabled,enable_live,enable_movies,enable_series)VALUES(10,'Owned live','https://provider.example','private-user','private-password',1,1,0,0),(20,'Foreign live','https://foreign.example','foreign-user','foreign-password',1,1,0,0);INSERT INTO provider_ownership VALUES(10,1),(20,2);INSERT INTO provider_live(id,provider_id,stream_id,name,category_id,category,ordinal)VALUES('opaque-live',10,'7','News','news','News',1),('foreign-live',20,'8','Foreign','news','News',1);").unwrap();
    crate::test_support::encrypt_fixture_sources(&app);
    app
}

async fn assert_error(app: &App, method: &str, path: &str, status: StatusCode, code: &str) {
    let (actual, body) = request(app, "member-token-1", method, path, Value::Null).await;
    assert_eq!(actual, status, "{method} {path}: {body}");
    assert_eq!(body["error_code"], code, "{method} {path}: {body}");
}

async fn assert_every_route(app: &App, channel: &str, status: StatusCode, code: &str) {
    assert_error(app, "GET", &format!("/api/profiles/1/live/{channel}/guide"), status, code).await;
    assert_error(app, "POST", &format!("/api/profiles/1/live/{channel}/sources"), status, code).await;
}

#[tokio::test]
async fn unknown_live_channels_are_not_found_on_guide_and_sources() {
    let app = legacy();
    for channel in ["unknown", "foreign-live", "live:missing", "lineup:missing", "combined:missing"] {
        assert_every_route(&app, channel, StatusCode::NOT_FOUND, "channel_not_found").await;
    }
    let (status, body) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/profiles/1/live/guides",
        json!({"channel_ids":["unknown","lineup:missing","combined:missing"],"from":0,"to":3600}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({"guides":[]}));
}

#[cfg(feature = "live-runtime")]
#[tokio::test]
async fn cold_native_cache_reports_warming_until_the_directory_loads() {
    let app = fixture();
    let (status, created) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/source-integrations",
        json!({"revision":0,"plugin_id":"m3u","configuration":{"playlist_url":"https://unreachable.invalid/list.m3u"}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let connection = created["configuration"]["assignments"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|assignment| {
            assignment["connection_id"]
                .as_str()
                .filter(|id| id.starts_with("m3u:"))
        })
        .unwrap()
        .to_owned();
    let channels = viptv_engine::live::parse_m3u(
        "#EXTM3U\n#EXTINF:-1,News\nhttps://media.invalid/news.m3u8\n",
        &url::Url::parse("https://unreachable.invalid/list.m3u").unwrap(),
        &connection,
    )
    .unwrap();
    let known = channels[0].channel.id.clone();
    assert_every_route(&app, &known, StatusCode::SERVICE_UNAVAILABLE, "live_channels_warming").await;
    let (status, body) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/profiles/1/live/guides",
        json!({"channel_ids":[known],"from":0,"to":3600}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["guides"][0]["availability"], "TemporarilyUnavailable", "{body}");
    app.live_cache.lock().await.insert(
        connection,
        Cache {
            revision: 1,
            expires: Instant::now() + Duration::from_secs(300),
            channels,
            groups: vec![],
            guides: Default::default(),
            xmltv: None,
        },
    );
    assert_every_route(&app, "live:missing", StatusCode::NOT_FOUND, "channel_not_found").await;
}
