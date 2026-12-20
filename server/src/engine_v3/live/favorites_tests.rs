use super::*;
use crate::{auth_integration_tests::fixture, test_support::request};

fn legacy() -> App {
    let app = fixture();
    app.db.lock().unwrap().execute_batch("INSERT INTO providers(id,name,url,username,password,enabled,enable_live,enable_movies,enable_series)VALUES(10,'Owned live','https://provider.example','private-user','private-password',1,1,0,0),(20,'Foreign live','https://foreign.example','foreign-user','foreign-password',1,1,0,0);INSERT INTO provider_ownership VALUES(10,1),(20,2);INSERT INTO provider_live(id,provider_id,stream_id,name,category_id,category,ordinal)VALUES('opaque-live',10,'7','News','news','News',1),('foreign-live',20,'8','Foreign','news','News',1);").unwrap();
    crate::test_support::encrypt_fixture_sources(&app);
    app
}
const COLLECTION: &str = "/api/profiles/1/live/favorites";
const OWN: &str = "/api/profiles/1/live/opaque-live/favorite";

fn assert_not_found((status, body): (StatusCode, Value)) {
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error_code"], "channel_not_found", "{body}");
}

#[tokio::test]
async fn live_favorites_are_idempotent_profile_owned_and_separate_from_vod_library() {
    let app = legacy();
    let before: i64 = app
        .db
        .lock()
        .unwrap()
        .query_row("SELECT count(*) FROM favorites", [], |row| row.get(0))
        .unwrap();
    for _ in 0..2 {
        let (status, value) = request(&app, "member-token-1", "PUT", OWN, json!({})).await;
        assert_eq!(status, StatusCode::OK, "{value}");
        assert_eq!(value, json!({"channel_ids":["opaque-live"]}));
    }
    assert_eq!(
        app.db
            .lock()
            .unwrap()
            .query_row("SELECT count(*) FROM engine_live_favorites", [], |row| row
                .get::<_, i64>(
                0
            ))
            .unwrap(),
        1
    );
    assert_eq!(
        app.db
            .lock()
            .unwrap()
            .query_row("SELECT count(*) FROM favorites", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        before
    );
    assert_eq!(
        request(&app, "member-token-2", "GET", COLLECTION, json!({}))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    for channel in ["foreign-live", "unknown"] {
        assert_not_found(
            request(
                &app,
                "member-token-1",
                "PUT",
                &format!("/api/profiles/1/live/{channel}/favorite"),
                json!({}),
            )
            .await,
        );
    }
    app.db.lock().unwrap().execute_batch("INSERT INTO profiles(id,name,avatar_seed,presentation_complete)VALUES(3,'Other account','fixture-other',1);INSERT INTO profile_owners(profile_id,account_id,created_at)VALUES(3,2,0);UPDATE auth_sessions SET profile_id=3 WHERE id='s2';").unwrap();
    let (status, other) = request(
        &app,
        "member-token-2",
        "GET",
        "/api/profiles/3/live/favorites",
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(other, json!({"channel_ids":[]}));
    assert_not_found(
        request(
            &app,
            "member-token-2",
            "PUT",
            "/api/profiles/3/live/opaque-live/favorite",
            json!({}),
        )
        .await,
    );
    let (status, value) = request(&app, "member-token-1", "DELETE", OWN, json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value, json!({"channel_ids":[]}));
    assert_eq!(
        request(&app, "member-token-1", "DELETE", OWN, json!({}))
            .await
            .0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn disabled_unassigned_or_removed_channels_are_hidden_but_saved_rows_can_be_removed() {
    let app = legacy();
    assert_eq!(
        request(&app, "member-token-1", "PUT", OWN, json!({}))
            .await
            .0,
        StatusCode::OK
    );
    app.db
        .lock()
        .unwrap()
        .execute("UPDATE providers SET enabled=0 WHERE id=10", [])
        .unwrap();
    assert_eq!(
        request(&app, "member-token-1", "GET", COLLECTION, json!({}))
            .await
            .1,
        json!({"channel_ids":[]})
    );
    assert_not_found(request(&app, "member-token-1", "PUT", OWN, json!({})).await);
    assert_eq!(
        request(&app, "member-token-1", "DELETE", OWN, json!({}))
            .await
            .0,
        StatusCode::OK
    );
    app.db
        .lock()
        .unwrap()
        .execute("UPDATE providers SET enabled=1 WHERE id=10", [])
        .unwrap();
    assert_eq!(
        request(&app, "member-token-1", "PUT", OWN, json!({}))
            .await
            .0,
        StatusCode::OK
    );
    app.db
        .lock()
        .unwrap()
        .execute("DELETE FROM provider_live WHERE id='opaque-live'", [])
        .unwrap();
    assert_eq!(
        request(&app, "member-token-1", "GET", COLLECTION, json!({}))
            .await
            .1,
        json!({"channel_ids":[]})
    );
    assert_eq!(
        request(&app, "member-token-1", "DELETE", OWN, json!({}))
            .await
            .0,
        StatusCode::OK
    );
    app.db.lock().unwrap().execute("INSERT INTO provider_live(id,provider_id,stream_id,name,ordinal)VALUES('opaque-live',10,'7','News',1)",[]).unwrap();
    assert_eq!(
        request(&app, "member-token-1", "PUT", OWN, json!({}))
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "PUT",
            "/api/profiles/1/integrations",
            json!({"revision":0,"browsing_plugin":"stremio","assignments":[]})
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        request(&app, "member-token-1", "GET", COLLECTION, json!({}))
            .await
            .1,
        json!({"channel_ids":[]})
    );
    assert_not_found(request(&app, "member-token-1", "PUT", OWN, json!({})).await);
    assert_eq!(
        request(&app, "member-token-1", "DELETE", OWN, json!({}))
            .await
            .0,
        StatusCode::OK
    );
}

#[cfg(feature = "live-runtime")]
#[tokio::test]
async fn native_live_favorites_survive_stale_and_cold_caches_but_follow_the_playlist() {
    let app = fixture();
    let credentials = json!({"playlist_url":"https://provider.example/list.m3u?private"});
    let (status, created) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/source-integrations",
        json!({"revision":0,"plugin_id":"m3u","configuration":credentials}),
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
        "#EXTM3U\n#EXTINF:-1,Private news\nhttps://media.example/private-channel.m3u8\n",
        &url::Url::parse("https://provider.example/list.m3u").unwrap(),
        &connection,
    )
    .unwrap();
    let id = channels[0].channel.id.clone();
    app.live_cache.lock().await.insert(
        connection.clone(),
        Cache {
            revision: 1,
            expires: Instant::now() - Duration::from_secs(1),
            channels,
            groups: vec![],
            guides: Default::default(),
            xmltv: None,
        },
    );
    let path = format!("/api/profiles/1/live/{id}/favorite");
    let (status, saved) = request(&app, "member-token-1", "PUT", &path, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["channel_ids"], json!([id]));
    assert!(!saved.to_string().contains("media.example"));
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "PUT",
            "/api/profiles/1/source-integrations",
            json!({"revision":1,"plugin_id":"m3u","configuration":credentials})
        )
        .await
        .0,
        StatusCode::OK
    );
    let (status, saved) = request(&app, "member-token-1", "PUT", &path, json!({})).await;
    assert_eq!(status, StatusCode::OK, "stale cache revision: {saved}");
    assert_eq!(saved["channel_ids"], json!([id]));
    let cached = app.live_cache.lock().await.remove(&connection).unwrap();
    assert_eq!(
        request(&app, "member-token-1", "GET", COLLECTION, json!({}))
            .await
            .1,
        json!({"channel_ids":[id]}),
        "cold cache keeps saved favorites of a current connection"
    );
    assert_not_found(
        request(
            &app,
            "member-token-1",
            "PUT",
            "/api/profiles/1/live/live:unknown/favorite",
            json!({}),
        )
        .await,
    );
    app.live_cache.lock().await.insert(connection.clone(), Cache { channels: vec![], ..cached });
    assert_eq!(
        request(&app, "member-token-1", "GET", COLLECTION, json!({}))
            .await
            .1,
        json!({"channel_ids":[]})
    );
    assert_eq!(
        request(&app, "member-token-1", "DELETE", &path, json!({}))
            .await
            .0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn favorites_cookie_mutations_require_csrf_and_restricted_profiles_require_parent() {
    use axum::{
        body::{to_bytes, Body},
        http::Request,
    };
    use tower::ServiceExt;
    let app = legacy();
    let response = crate::router(app.clone())
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(OWN)
                .header(header::HOST, "tv.example")
                .header(header::ORIGIN, "https://tv.example")
                .header(header::COOKIE, "viptv_session=member-token-1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let response = crate::router(app.clone())
        .oneshot(
            Request::builder()
                .uri("/api/auth/status")
                .header(header::HOST, "tv.example")
                .header(header::COOKIE, "viptv_session=member-token-1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
    let csrf = status["csrf_token"].as_str().unwrap();
    let response = crate::router(app.clone())
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(OWN)
                .header(header::HOST, "tv.example")
                .header(header::ORIGIN, "https://tv.example")
                .header(header::COOKIE, "viptv_session=member-token-1")
                .header("x-csrf-token", csrf)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    app.db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO kids_profiles(profile_id,enabled,max_age,revision)VALUES(1,1,12,1)",
            [],
        )
        .unwrap();
    assert_eq!(
        request(&app, "member-token-1", "GET", COLLECTION, json!({}))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let (status, body) = request(&app, "member-token-1", "DELETE", OWN, json!({})).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error_code"], "parent_required", "{body}");
    let (status, body) = request(&app, "member-token-1", "PUT", OWN, json!({})).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error_code"], "parent_required", "{body}");
}

#[tokio::test]
async fn favorites_are_bounded_without_deleting_existing_preferences() {
    let app = legacy();
    {
        let mut db = app.db.lock().unwrap();
        let tx = db.transaction().unwrap();
        for index in 0..MAX_FAVORITES {
            tx.execute("INSERT INTO engine_live_favorites(profile_id,channel_id,connection_id,connection_revision)VALUES(1,?1,'iptv:10',0)",[format!("retained-{index}")]).unwrap();
        }
        tx.commit().unwrap();
    }
    assert_eq!(
        request(&app, "member-token-1", "PUT", OWN, json!({}))
            .await
            .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        app.db
            .lock()
            .unwrap()
            .query_row("SELECT count(*) FROM engine_live_favorites", [], |row| {
                row.get::<_, usize>(0)
            })
            .unwrap(),
        MAX_FAVORITES
    );
}

fn set_mode(app: &App, mode: &str, lineup: Option<&str>) {
    app.db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO live_view_settings(account_id,mode,active_lineup_id)VALUES(1,?1,?2) ON CONFLICT(account_id) DO UPDATE SET mode=excluded.mode,active_lineup_id=excluded.active_lineup_id",
            params![mode, lineup],
        )
        .unwrap();
}

async fn first_visible(app: &App) -> String {
    let (status, page) = request(app, "member-token-1", "GET", "/api/profiles/1/live/channels", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    page["channels"][0]["id"].as_str().unwrap().to_owned()
}

async fn favorite_round_trip(app: &App, id: &str) {
    let path = format!("/api/profiles/1/live/{id}/favorite");
    for _ in 0..2 {
        let (status, value) = request(app, "member-token-1", "PUT", &path, json!({})).await;
        assert_eq!(status, StatusCode::OK, "{value}");
        assert_eq!(value, json!({"channel_ids":[id]}));
    }
    assert_eq!(
        request(app, "member-token-1", "GET", COLLECTION, json!({})).await.1,
        json!({"channel_ids":[id]})
    );
    for _ in 0..2 {
        let (status, value) = request(app, "member-token-1", "DELETE", &path, json!({})).await;
        assert_eq!(status, StatusCode::OK, "{value}");
        assert_eq!(value, json!({"channel_ids":[]}));
    }
}

#[tokio::test]
async fn live_channel_pages_flag_and_filter_favorites() {
    let app = legacy();
    app.db.lock().unwrap().execute(
        "INSERT INTO provider_live(id,provider_id,stream_id,name,category_id,category,ordinal)VALUES('opaque-sports',10,'8','Sports','sports','Sports',2)",
        [],
    ).unwrap();
    let (status, page) = request(&app, "member-token-1", "GET", "/api/profiles/1/live/channels", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["channels"].as_array().unwrap().len(), 2);
    assert!(page["channels"].as_array().unwrap().iter().all(|channel| channel["favorite"] == false), "{page}");
    assert_eq!(
        request(&app, "member-token-1", "PUT", "/api/profiles/1/live/opaque-sports/favorite", json!({})).await.0,
        StatusCode::OK
    );
    let (_, page) = request(&app, "member-token-1", "GET", "/api/profiles/1/live/channels", Value::Null).await;
    let flags: Vec<(&str, bool)> = page["channels"].as_array().unwrap().iter()
        .map(|channel| (channel["id"].as_str().unwrap(), channel["favorite"].as_bool().unwrap()))
        .collect();
    assert_eq!(flags, [("opaque-live", false), ("opaque-sports", true)]);
    let (status, filtered) = request(&app, "member-token-1", "GET", "/api/profiles/1/live/channels?favorites=true", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{filtered}");
    let ids: Vec<&str> = filtered["channels"].as_array().unwrap().iter().map(|channel| channel["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["opaque-sports"]);
    assert_eq!(filtered["channels"][0]["favorite"], true);
    assert_ne!(filtered["snapshot_id"], page["snapshot_id"]);

    set_mode(&app, "combined", None);
    let id = first_visible(&app).await;
    assert_eq!(
        request(&app, "member-token-1", "PUT", &format!("/api/profiles/1/live/{id}/favorite"), json!({})).await.0,
        StatusCode::OK
    );
    let (status, filtered) = request(&app, "member-token-1", "GET", "/api/profiles/1/live/channels?favorites=true", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{filtered}");
    let ids: Vec<&str> = filtered["channels"].as_array().unwrap().iter().map(|channel| channel["id"].as_str().unwrap()).collect();
    assert_eq!(ids, [id.as_str()]);
    assert_eq!(filtered["channels"][0]["favorite"], true);
}

#[tokio::test]
async fn combined_channels_can_be_favorited_and_unknown_ones_are_not_found() {
    let app = legacy();
    set_mode(&app, "combined", None);
    let id = first_visible(&app).await;
    assert!(id.starts_with("combined:"), "{id}");
    favorite_round_trip(&app, &id).await;
    assert_not_found(
        request(&app, "member-token-1", "PUT", "/api/profiles/1/live/combined:0000000000000000/favorite", json!({})).await,
    );
}

#[tokio::test]
async fn lineup_channels_can_be_favorited_and_follow_their_backing_sources() {
    let app = legacy();
    app.db.lock().unwrap().execute_batch("INSERT INTO live_lineup_channels(id,account_id,lineup_id,category_name,channel_name,channel_number)VALUES(5,1,'us','News','News',1),(6,2,'us','News','Foreign',1);INSERT INTO live_lineup_channel_streams(channel_id,source_id,raw_channel_id,stream_name,match_method,match_score,quality_rank)VALUES(5,'iptv:10','opaque-live','News','exact',100,0),(6,'iptv:20','foreign-live','Foreign','exact',100,0);").unwrap();
    set_mode(&app, "lineup", Some("us"));
    let id = first_visible(&app).await;
    assert_eq!(id, "lineup:5");
    favorite_round_trip(&app, &id).await;
    for missing in ["lineup:6", "lineup:404"] {
        assert_not_found(
            request(&app, "member-token-1", "PUT", &format!("/api/profiles/1/live/{missing}/favorite"), json!({})).await,
        );
    }
    let path = format!("/api/profiles/1/live/{id}/favorite");
    assert_eq!(request(&app, "member-token-1", "PUT", &path, json!({})).await.0, StatusCode::OK);
    app.db.lock().unwrap().execute("UPDATE providers SET enabled=0 WHERE id=10", []).unwrap();
    assert_eq!(
        request(&app, "member-token-1", "GET", COLLECTION, json!({})).await.1,
        json!({"channel_ids":[]})
    );
}

#[tokio::test]
async fn raw_channels_stay_favoritable_after_the_configuration_revision_changes() {
    let app = legacy();
    let (_, snapshot) = request(&app, "member-token-1", "GET", "/api/profiles/1/integrations", Value::Null).await;
    let current = &snapshot["configuration"];
    let body = json!({"revision":current["scope"]["revision"].as_u64().unwrap_or(0),"browsing_plugin":current["browsing_plugin"],"assignments":current["assignments"]});
    let (status, updated) = request(&app, "member-token-1", "PUT", "/api/profiles/1/integrations", body).await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert!(
        app.db
            .lock()
            .unwrap()
            .query_row("SELECT revision FROM engine_profile_configuration WHERE profile_id=1", [], |row| row.get::<_, i64>(0))
            .unwrap()
            > 0
    );
    let (status, value) = request(&app, "member-token-1", "PUT", OWN, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value, json!({"channel_ids":["opaque-live"]}));
}
