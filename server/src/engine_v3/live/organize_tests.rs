use crate::{auth_integration_tests::fixture, test_support::request, util};
use axum::http::StatusCode;
use serde_json::{json, Value};

#[path = "gap_tests.rs"]
mod gap_tests;

fn seed(app: &crate::App) {
    let now = util::now();
    app.db
        .lock()
        .unwrap()
        .execute_batch(&format!(
            "INSERT INTO providers(id,name,url,username,password,enabled,enable_live,enable_movies,enable_series)
               VALUES(10,'Provider A','https://a.example','u','p',1,1,0,0),
                     (20,'Provider B','https://b.example','u','p',1,1,0,0);
             INSERT INTO provider_ownership(provider_id,account_id) VALUES(10,1),(20,1);
             INSERT INTO provider_live(id,provider_id,stream_id,name,logo,category_id,category,epg_channel_id,ordinal)
               VALUES('iptv:10:1',10,'1','US| CNN FHD','https://logo.example/cnn.png','news','News','cnn.us',1),
                     ('iptv:10:2',10,'2','US| ESPN FHD',NULL,'sports','Sports',NULL,2),
                     ('iptv:20:1',20,'1','US| CNN 4K',NULL,'news','News',NULL,1),
                     ('iptv:20:2',20,'2','US| ESPN 4K',NULL,'sports','Sports',NULL,2),
                     ('iptv:20:3',20,'3','US| Local Weather',NULL,'weather','Weather',NULL,3);
             INSERT INTO provider_live_categories_v2(provider_id,id,name,ordinal)
               VALUES(10,'news','News',0),(10,'sports','Sports',1),(20,'news','News',0),(20,'sports','Sports',1),(20,'weather','Weather',2);
             INSERT INTO provider_schedule_v1(provider_id,epg_id,start,stop,title,description)
               VALUES(10,'cnn.us',{0},{1},'News Hour',NULL);
             INSERT INTO live_stream_health(source_id,raw_channel_id,status,width,height,fps,video_codec,audio_codec,bitrate_kbps,checked_at,last_alive_at)
               VALUES('iptv:20','iptv:20:1','alive',3840,2160,60,'hevc','eac3',12000,{2},{2}),
                     ('iptv:10','iptv:10:1','dead',NULL,NULL,NULL,NULL,NULL,NULL,{2},NULL);",
            now - 100,
            now + 3600,
            now
        ))
        .unwrap();
}

#[tokio::test]
async fn gap_review_is_advertised_only_for_the_active_us_lineup() {
    let app = fixture();
    for (mode, preset, available) in [
        ("lineup", "UK_Combined", false),
        ("lineup", "US_Combined", true),
        ("combined", "US_Combined", false),
        ("raw", "US_Combined", false),
    ] {
        let (status, _) = request(
            &app,
            "member-token-1",
            "PUT",
            "/api/iptv/live/settings",
            json!({"mode":mode,"active_lineup_id":preset}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, lineups) =
            request(&app, "member-token-1", "GET", "/api/iptv/live/lineups", Value::Null).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(lineups["gap_review"].as_bool().unwrap_or(false), available);
    }
}

#[tokio::test]
async fn settings_categories_and_lineups_routes_roundtrip() {
    let app = fixture();
    let (status, settings) =
        request(&app, "member-token-1", "GET", "/api/iptv/live/settings", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{settings}");
    assert_eq!(settings["mode"], "raw");
    assert_eq!(settings["active_lineup_id"], Value::Null);
    assert_eq!(settings["combine_sources"], true);
    assert_eq!(settings["auto_epg_heal"], true);

    let (status, updated) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/iptv/live/settings",
        json!({"mode":"lineup","active_lineup_id":"US_Combined","combine_sources":false,"auto_epg_heal":false}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["mode"], "lineup");
    assert_eq!(updated["active_lineup_id"], "US_Combined");
    assert_eq!(updated["combine_sources"], false);

    assert_eq!(
        request(
            &app,
            "member-token-1",
            "PUT",
            "/api/iptv/live/settings",
            json!({"mode":"nonsense"})
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );

    let (_, lineups) =
        request(&app, "member-token-1", "GET", "/api/iptv/live/lineups", Value::Null).await;
    assert_eq!(lineups["presets"].as_array().unwrap().len(), 9);
    assert!(lineups["presets"]
        .as_array()
        .unwrap()
        .iter()
        .any(|preset| preset["id"] == "US_Combined" && preset["country"] == "US"));

    let (_, empty) =
        request(&app, "member-token-1", "GET", "/api/iptv/live/categories", Value::Null).await;
    assert_eq!(empty["items"], json!([]));

    seed(&app);
    let (status, categories) =
        request(&app, "member-token-1", "GET", "/api/iptv/live/categories", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{categories}");
    let items = categories["items"].as_array().unwrap();
    assert!(items.iter().any(|item| {
        item["source_id"] == "iptv:10" && item["category_id"] == "news" && item["source_name"] == "Provider A"
    }));
    assert!(items.iter().any(|item| item["category_id"] == "sports" && item["channel_count"] == 1));

    let (status, rules) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/iptv/live/categories",
        json!({"rules":[
            {"source_id":"iptv:10","category_id":"sports","hidden":true,"custom_name":null,"sort_order":null},
            {"source_id":"iptv:10","category_id":"news","hidden":false,"custom_name":"Headlines","sort_order":0}
        ]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{rules}");
    let items = rules["items"].as_array().unwrap();
    let sports = items
        .iter()
        .find(|item| item["source_id"] == "iptv:10" && item["category_id"] == "sports")
        .unwrap();
    assert_eq!(sports["hidden"], true);
    let news = items
        .iter()
        .find(|item| item["source_id"] == "iptv:10" && item["category_id"] == "news")
        .unwrap();
    assert_eq!(news["custom_name"], "Headlines");

    let (status, page) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/profiles/1/live/channels?connection_id=iptv:10",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let titles: Vec<&str> = page["channels"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|channel| channel["card"]["title"].as_str())
        .collect();
    assert!(titles.contains(&"US| CNN FHD"));
    assert!(!titles.contains(&"US| ESPN FHD"));
    assert!(page["groups"]
        .as_array()
        .unwrap()
        .iter()
        .any(|group| group["label"] == "Headlines"));
}

#[tokio::test]
async fn raw_combine_combined_and_lineup_serving_enrich_and_fail_over() {
    let app = fixture();
    seed(&app);
    crate::test_support::encrypt_fixture_sources(&app);

    let (status, page) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/profiles/1/live/channels",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["mode"], "raw");
    assert_eq!(page["channels"].as_array().unwrap().len(), 5);
    assert!(page["channels"]
        .as_array()
        .unwrap()
        .iter()
        .all(|channel| channel["source_count"] == 1));

    assert_eq!(
        request(
            &app,
            "member-token-1",
            "PUT",
            "/api/iptv/live/settings",
            json!({"mode":"combined"})
        )
        .await
        .0,
        StatusCode::OK
    );
    let (status, page) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/profiles/1/live/channels",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["mode"], "combined");
    let cnn = page["channels"]
        .as_array()
        .unwrap()
        .iter()
        .find(|channel| channel["card"]["title"].as_str() == Some("US| CNN FHD"))
        .expect("combined CNN");
    assert!(cnn["id"].as_str().unwrap().starts_with("combined:"));
    assert_eq!(cnn["source_count"], 2);
    assert_eq!(cnn["quality_label"], "4K");
    assert_eq!(cnn["health"], "alive");

    let (status, preview) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/iptv/live/lineups/preview",
        json!({"lineup_id":"US_Combined","sensitivity":"relaxed","preserve_existing":false}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert!(preview["matched_channels"].as_u64().unwrap() >= 2);
    assert!(preview["matched_streams"].as_u64().unwrap() >= 4);
    assert!(!preview["categories"].as_array().unwrap().is_empty());

    let (status, applied) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/iptv/live/lineups/apply",
        json!({"lineup_id":"US_Combined","sensitivity":"relaxed","preserve_existing":true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    assert_eq!(applied["matched_channels"], preview["matched_channels"]);

    let (status, page) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/profiles/1/live/channels",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["mode"], "lineup");
    assert_eq!(page["lineup_id"], "US_Combined");
    let channel = page["channels"]
        .as_array()
        .unwrap()
        .iter()
        .find(|channel| channel["card"]["title"] == "CNN")
        .expect("lineup CNN");
    let channel_id = channel["id"].as_str().unwrap();
    assert!(channel_id.starts_with("lineup:"));
    assert_eq!(channel["source_count"], 2);
    assert_eq!(channel["quality_label"], "4K");

    let (status, sources) = request(
        &app,
        "member-token-1",
        "POST",
        &format!("/api/profiles/1/live/{channel_id}/sources"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{sources}");
    let streams = sources["streams"].as_array().unwrap();
    assert_eq!(streams.len(), 2);
    assert_eq!(streams[0]["source_id"], "iptv:20");
    assert_eq!(streams[0]["quality"], "4K");
    assert_eq!(streams[0]["health"], "alive");
    assert_eq!(streams[1]["source_id"], "iptv:10");

    assert_eq!(
        request(
            &app,
            "member-token-1",
            "PUT",
            "/api/iptv/live/epg-pin",
            json!({"channel_id":channel_id,"epg_id":"cnn.us"})
        )
        .await
        .0,
        StatusCode::OK
    );
    let (status, guide) = request(
        &app,
        "member-token-1",
        "GET",
        &format!("/api/profiles/1/live/{channel_id}/guide"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{guide}");
    assert_eq!(guide["availability"], "Available");
    assert_eq!(guide["programs"][0]["title"], "News Hour");
}

#[tokio::test]
async fn custom_category_routes_track_manual_channels() {
    let app = fixture();
    seed(&app);
    let (status, created) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/iptv/live/custom-categories",
        json!({"name":"Favourites","sort_order":1}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let id = created["id"].as_i64().unwrap();
    assert_eq!(created["name"], "Favourites");
    assert_eq!(created["channel_count"], 0);

    let (status, updated) = request(
        &app,
        "member-token-1",
        "PUT",
        &format!("/api/iptv/live/custom-categories/{id}/channels"),
        json!({"channels":[{"source_id":"iptv:10","raw_channel_id":"iptv:10:1","channel_name":"CNN","channel_number":1}]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["channel_count"], 1);

    let (_, lineups) =
        request(&app, "member-token-1", "GET", "/api/iptv/live/lineups", Value::Null).await;
    let custom = lineups["custom_categories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == id)
        .unwrap();
    assert_eq!(custom["name"], "Favourites");
    assert_eq!(custom["channel_count"], 1);

    let (status, patched) = request(
        &app,
        "member-token-1",
        "PATCH",
        &format!("/api/iptv/live/custom-categories/{id}"),
        json!({"name":"Pinned","sort_order":0}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    assert_eq!(patched["name"], "Pinned");
    assert_eq!(patched["channel_count"], 1);

    assert_eq!(
        request(
            &app,
            "member-token-1",
            "DELETE",
            &format!("/api/iptv/live/custom-categories/{id}"),
            Value::Null
        )
        .await
        .0,
        StatusCode::OK
    );
    let (_, lineups) =
        request(&app, "member-token-1", "GET", "/api/iptv/live/lineups", Value::Null).await;
    assert!(lineups["custom_categories"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn health_check_and_epg_heal_routes_report_safe_states() {
    let app = fixture();
    let (_, idle) =
        request(&app, "member-token-1", "GET", "/api/iptv/live/health-check", Value::Null).await;
    assert_eq!(idle["state"], "idle");

    let (status, empty) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/iptv/live/health-check",
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{empty}");
    assert_eq!(empty["state"], "completed");
    assert_eq!(empty["total"], 0);
    assert_eq!(empty["checked"], 0);

    assert_eq!(
        request(
            &app,
            "member-token-1",
            "POST",
            "/api/iptv/live/health-check",
            json!({"limit":0})
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );

    seed(&app);
    let now = util::now();
    app.db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO provider_schedule_v1(provider_id,epg_id,start,stop,title,description)
             VALUES(20,'local.weather',?1,?2,'Weather Now',NULL)",
            rusqlite::params![now - 100, now + 3600],
        )
        .unwrap();
    app.db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO provider_live(id,provider_id,stream_id,name,epg_channel_id)
             VALUES('iptv:20:9',20,'9','US| Local Weather HD',NULL)",
            [],
        )
        .unwrap();

    let (status, preview) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/iptv/live/epg-heal",
        json!({"apply":false}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert!(preview["scanned"].as_u64().unwrap() >= 1);
    assert!(preview["healed"].as_u64().unwrap() >= 1);
    assert!(preview["samples"].as_array().unwrap().iter().any(|sample| {
        sample["channel_name"] == "US| Local Weather HD" && sample["new_epg_id"] == "local.weather"
    }));

    let (status, applied) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/iptv/live/epg-heal",
        json!({"apply":true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    let epg: Option<String> = app
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT epg_channel_id FROM provider_live WHERE id='iptv:20:9'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(epg.as_deref(), Some("local.weather"));

    let (status, pin) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/iptv/live/epg-pin",
        json!({"channel_id":"iptv:20:9","epg_id":"local.weather"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{pin}");
    assert_eq!(pin["pinned"], true);
}
