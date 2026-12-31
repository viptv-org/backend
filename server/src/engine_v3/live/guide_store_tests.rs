use super::guide_store::{TEST_REQUESTS, TEST_RESPONSES};
use crate::{auth_integration_tests::fixture, test_support::{eventually, request}, *};
use std::io::Write;

fn stamp(seconds: i64) -> String {
    chrono::DateTime::from_timestamp(seconds, 0)
        .unwrap()
        .format("%Y%m%d%H%M%S +0000")
        .to_string()
}

fn gzip(text: &str) -> Vec<u8> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(text.as_bytes()).unwrap();
    encoder.finish().unwrap()
}

async fn connect(app: &App, plugin: &str, configuration: Value) -> String {
    let (status, body) = request(app, "member-token-1", "PUT", "/api/profiles/1/source-integrations",
        json!({"revision":0,"plugin_id":plugin,"configuration":configuration})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["configuration"]["assignments"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|assignment| {
            assignment["connection_id"]
                .as_str()
                .filter(|id| id.starts_with(&format!("{plugin}:")))
        })
        .unwrap()
        .to_owned()
}

async fn seed(app: &App, connection: &str, channels: Vec<viptv_engine::live::PrivateChannel>) {
    let rows: Vec<crate::provider::public_guide::IndexedChannel> = channels
        .iter()
        .map(|c| (c.channel.id.clone(), c.channel.card.title.clone(), c.epg_id.clone(), c.channel.group_name.clone()))
        .collect();
    crate::provider::public_guide::index_source(&mut app.db.lock().unwrap(), connection, &rows).unwrap();
    app.live_cache.lock().await.insert(connection.into(), crate::engine_v3::live::Cache {
        revision: 1,
        expires: Instant::now() + Duration::from_secs(300),
        channels,
        groups: vec![],
        guides: Default::default(),
        xmltv: None,
    });
}

async fn guide(app: &App, channel: &str) -> Value {
    let (status, body) = request(app, "member-token-1", "GET", &format!("/api/profiles/1/live/{channel}/guide"), Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

async fn fetched(app: &App, connection: &str, checks: usize) {
    eventually("the guide refresh finishes", async || {
        let done: i64 = app.db.lock().unwrap()
            .query_row("SELECT COUNT(*) FROM live_source_fetch_v1 WHERE source=?1", [connection], |r| r.get(0))
            .unwrap();
        let requested = TEST_REQUESTS.with(|r| r.borrow().len()) >= checks;
        (done > 0 && requested && !super::guide_store::refresh_running(connection)).then_some(())
    })
    .await;
}

fn age(app: &App, connection: &str) {
    app.db.lock().unwrap()
        .execute("UPDATE live_source_fetch_v1 SET checked_at=checked_at-86400 WHERE source=?1", [connection])
        .unwrap();
}

#[tokio::test]
async fn native_xtream_uses_stored_schedule_public_matches_and_event_names() {
    let app = fixture();
    let connection = connect(&app, "xtream", json!({"server_url":"https://provider.example","username":"fixture-user","password":"fixture-password"})).await;
    let now = util::now();
    let event = chrono::DateTime::from_timestamp(now + 3600, 0).unwrap().with_timezone(&crate::provider::EVENT_ZONE);
    let streams = json!([
        {"stream_id": 1, "name": "US| News", "epg_channel_id": "News.us"},
        {"stream_id": 2, "name": "US| FOX 5 Atlanta", "epg_channel_id": "WAGA.us"},
        {"stream_id": 3, "name": format!("US (Sports+ 214) | NHL: A vs. B ({})", event.format("%Y-%m-%d %H:%M:%S"))},
        {"stream_id": 4, "name": "NBA 08:"},
    ]);
    let credentials = viptv_engine::live::XtreamConfiguration {
        server_url: "https://provider.example".into(),
        username: "fixture-user".into(),
        password: "fixture-password".into(),
    };
    let channels = viptv_engine::live::parse_xtream(&streams.to_string(), &connection, &credentials).unwrap();
    let ids: Vec<String> = channels.iter().map(|c| c.channel.id.clone()).collect();
    seed(&app, &connection, channels).await;
    {
        let db = app.db.lock().unwrap();
        db.execute("INSERT INTO public_guide_channel_v1 VALUES('test/a','WAGA.us','[\"FOX 5 Atlanta\"]',1)", []).unwrap();
        db.execute("INSERT INTO public_guide_programme_v1(feed,guide_id,start,stop,title,description) VALUES('test/a','WAGA.us',?1,?2,'Public Show',NULL)", [now - 60, now + 3600]).unwrap();
    }
    crate::provider::public_guide::rematch(&app.providers, Some(&connection)).unwrap();
    let xmltv = format!(
        r#"<tv><programme channel="News.us" start="{}" stop="{}"><title>Provider News</title><new/></programme>
        <programme channel="Other.us" start="{}" stop="{}"><title>Not Ours</title></programme></tv>"#,
        stamp(now - 600), stamp(now + 3000), stamp(now), stamp(now + 3600),
    );
    TEST_RESPONSES.with(|r| r.borrow_mut().insert(connection.clone(), (200, Some("\"v1\"".into()), gzip(&xmltv))));

    let public = guide(&app, &ids[1]).await;
    assert_eq!(public["programs"][0]["title"], "Public Show", "{public}");
    fetched(&app, &connection, 1).await;
    let stored = guide(&app, &ids[0]).await;
    assert_eq!(stored["programs"][0]["title"], "Provider News", "{stored}");
    assert_eq!(stored["availability"], "Available");
    assert_eq!(stored["programs"][0]["new"], true);
    assert_eq!(public["programs"][0]["new"], false);
    assert_eq!(guide(&app, &ids[2]).await["programs"][0]["title"], "NHL: A vs. B");
    let empty = guide(&app, &ids[3]).await;
    assert_eq!((empty["availability"].as_str(), empty["reason"].as_str()), (Some("Unsupported"), Some("Nothing scheduled")));

    let (status, batch) = request(&app, "member-token-1", "POST", "/api/profiles/1/live/guides",
        json!({"channel_ids": ids, "from": now, "to": now + 7200})).await;
    assert_eq!(status, StatusCode::OK, "{batch}");
    let titles: Vec<Value> = batch["guides"].as_array().unwrap().iter().map(|g| g["programs"][0]["title"].clone()).collect();
    assert_eq!(titles, [json!("Provider News"), json!("Public Show"), json!("NHL: A vs. B"), Value::Null]);
    for guide in batch["guides"].as_array().unwrap() {
        let view = &guide["view"];
        assert!(view["now_millis"].as_u64().is_some(), "{batch}");
        assert_eq!(view["window_start_millis"].as_u64().unwrap() % 1_800_000, 0);
        assert_eq!(
            view["window_end_millis"].as_u64().unwrap(),
            view["window_start_millis"].as_u64().unwrap() + 7_200_000
        );
        assert!(view.get("current_program_id").is_some(), "{batch}");
    }
    let first = &batch["guides"][0];
    assert!(first["view"]["current_program_id"].is_string(), "{batch}");

    age(&app, &connection);
    guide(&app, &ids[0]).await;
    fetched(&app, &connection, 2).await;
    assert_eq!(TEST_REQUESTS.with(|r| r.borrow()[1].1.clone()).as_deref(), Some("\"v1\""), "revalidates with the stored ETag");
    age(&app, &connection);
    TEST_RESPONSES.with(|r| r.borrow_mut().insert(connection.clone(), (500, None, b"fixture-password".to_vec())));
    guide(&app, &ids[0]).await;
    fetched(&app, &connection, 3).await;
    assert_eq!(failed(&app, &connection).await, "guide_unavailable");
    assert_eq!(guide(&app, &ids[0]).await["programs"][0]["title"], "Provider News", "last good schedule kept");
}

#[tokio::test]
async fn native_shared_ids_resolve_the_same_edition_on_backing_and_lineup_rows() {
    let app = fixture();
    let connection = connect(&app, "m3u", json!({"playlist_url":"https://fixture.example/list.m3u","epg_url":"https://fixture.example/guide.xml"})).await;
    let channels = viptv_engine::live::parse_m3u(
        "#EXTM3U\n#EXTINF:-1 tvg-id=\"examplemovies.us\" group-title=\"USA | Family\",USA Example Movies (E)\nhttps://fixture.example/1\n\
         #EXTINF:-1 tvg-id=\"examplemovies.us\" group-title=\"USA | Family\",USA Example Movies (W)\nhttps://fixture.example/2\n",
        &url::Url::parse("https://fixture.example/list.m3u").unwrap(),
        &connection,
    ).unwrap();
    let ids: Vec<_> = channels.iter().map(|c| c.channel.id.clone()).collect();
    seed(&app, &connection, channels).await;
    let now = util::now();
    {
        let db = app.db.lock().unwrap();
        db.execute_batch("INSERT INTO public_guide_channel_v1 VALUES('test/us','Example.Movies.(Pacific).us2','[\"Example Movies (Pacific)\"]',1);
            INSERT INTO live_view_settings(account_id,mode,active_lineup_id) VALUES(1,'lineup','US_Combined');
            INSERT INTO live_lineup_channels(id,account_id,lineup_id,category_name,channel_name,channel_number)
                VALUES(1,1,'US_Combined','Family','Example Movies West',1);").unwrap();
        db.execute("INSERT INTO live_lineup_channel_streams(channel_id,source_id,raw_channel_id,stream_name,match_method,match_score,quality_rank)
                    VALUES(1,?1,?2,'Example Movies West','manual',100,1)", params![connection, ids[1]]).unwrap();
        db.execute("INSERT INTO public_guide_programme_v1(feed,guide_id,start,stop,title)
                    VALUES('test/us','Example.Movies.(Pacific).us2',?1,?2,'Pacific Now')", [now - 120, now + 3600]).unwrap();
        db.execute("INSERT INTO live_source_schedule_v1(source,epg_id,start,stop,title)
                    VALUES(?1,'examplemovies.us',?2,?3,'Private East')", params![connection, now - 60, now + 3600]).unwrap();
        db.execute("INSERT INTO live_source_fetch_v1(source,checked_at,fetched_at) VALUES(?1,?2,?2)", params![connection, now]).unwrap();
    }
    crate::provider::public_guide::rematch(&app.providers, Some(&connection)).unwrap();
    let (status, batch) = request(&app, "member-token-1", "POST", "/api/profiles/1/live/guides",
        json!({"channel_ids":[ids[0],ids[1],"lineup:1"],"from":now,"to":now + 3600})).await;
    assert_eq!(status, StatusCode::OK, "{batch}");
    assert_eq!(batch["guides"][0]["programs"][0]["title"], "Private East");
    for (index, id) in [(1, ids[1].as_str()), (2, "lineup:1")] {
        let selected = guide(&app, id).await;
        assert_eq!(selected["programs"][0]["title"], "Pacific Now", "{selected}");
        assert_eq!(selected["programs"][0]["start_millis"], (now - 120) * 1000);
        assert_eq!(batch["guides"][index]["programs"], selected["programs"]);
    }
    assert!(TEST_REQUESTS.with(|r| r.borrow().is_empty()));
}

#[tokio::test]
async fn native_m3u_stores_its_epg_url_once_instead_of_downloading_per_guide() {
    let app = fixture();
    let (connection, ids) = m3u(&app).await;
    let now = util::now();
    let xmltv = format!(r#"<tv><programme channel="one" start="{}" stop="{}"><title>First program</title></programme></tv>"#, stamp(now - 60), stamp(now + 3600));
    TEST_RESPONSES.with(|r| r.borrow_mut().insert(connection.clone(), (200, None, xmltv.into_bytes())));
    guide(&app, &ids[0]).await;
    fetched(&app, &connection, 1).await;
    assert_eq!(guide(&app, &ids[0]).await["programs"][0]["title"], "First program");
    let missing = guide(&app, &ids[1]).await;
    assert_eq!(missing["reason"], "No programme guide for this channel", "{missing}");
    assert_eq!(TEST_REQUESTS.with(|r| r.borrow().len()), 1);
    assert!(app.live_cache.lock().await.get(&connection).unwrap().xmltv.is_none(), "no per-guide download once stored");
}

async fn failed(app: &App, connection: &str) -> String {
    eventually("the guide refresh records a failure", async || {
        app.db.lock().unwrap()
            .query_row("SELECT failure FROM live_source_fetch_v1 WHERE source=?1", [connection], |r| r.get(0))
            .unwrap_or(None)
    })
    .await
}

async fn m3u(app: &App) -> (String, Vec<String>) {
    let connection = connect(app, "m3u", json!({"playlist_url":"https://fixture.example/list.m3u","epg_url":"https://fixture.example/guide.xml.gz"})).await;
    let channels = viptv_engine::live::parse_m3u(
        "#EXTM3U\n#EXTINF:-1 tvg-id=\"one\",One\nhttps://media.example/one.m3u8\n#EXTINF:-1 tvg-id=\"missing\",Two\nhttps://media.example/two.m3u8\n",
        &url::Url::parse("https://fixture.example/list.m3u").unwrap(),
        &connection,
    )
    .unwrap();
    let ids = channels.iter().map(|c| c.channel.id.clone()).collect();
    seed(app, &connection, channels).await;
    (connection, ids)
}

#[tokio::test]
async fn an_authorized_playlist_keeps_an_exact_public_repair_on_upgrade() {
    let app = fixture();
    let connection = connect(&app, "m3u", json!({"playlist_url":"https://fixture.example/list.m3u"})).await;
    let channels = viptv_engine::live::parse_m3u(
        "#EXTM3U\n#EXTINF:-1 group-title=\"US | Movies\",USA TCM HD\nhttps://media.example/one.m3u8\n",
        &url::Url::parse("https://fixture.example/list.m3u").unwrap(), &connection,
    ).unwrap();
    let raw = channels[0].channel.id.clone();
    seed(&app, &connection, channels).await;
    let now = util::now();
    {
        let db = app.db.lock().unwrap();
        db.execute_batch("INSERT INTO live_view_settings(account_id,mode,active_lineup_id) VALUES(1,'lineup','US_Combined');
            INSERT INTO live_lineup_channels(id,account_id,lineup_id,category_name,channel_name,channel_number,epg_id)
                VALUES(1,1,'US_Combined','Movies','TCM',1,'exact.us2');
            INSERT INTO public_guide_channel_v1 VALUES('test/linear','exact.us2','[\"TCM HD\"]',1);
            INSERT INTO public_guide_match_v2(live_id,source,feed,guide_id,shift_seconds)
                VALUES('lineup:1','epg_janitor','test/linear','exact.us2',0);").unwrap();
        db.execute("INSERT INTO live_lineup_channel_streams(channel_id,source_id,raw_channel_id,stream_name,match_method,match_score,quality_rank)
                    VALUES(1,?1,?2,'USA TCM HD','manual',100,1)", params![connection,raw]).unwrap();
        db.execute("INSERT INTO public_guide_programme_v1(feed,guide_id,start,stop,title)
                    VALUES('test/linear','exact.us2',?1,?2,'Classic')", [now-60,now+3600]).unwrap();
        super::epg_janitor::restore_public_repairs(&db).unwrap();
    }
    assert_eq!(guide(&app, "lineup:1").await["programs"][0]["title"], "Classic");
    {
        let db = app.db.lock().unwrap();
        db.execute("UPDATE live_source_channel_v1 SET name='USA Other' WHERE source=?1", [&connection]).unwrap();
        super::epg_janitor::restore_public_repairs(&db).unwrap();
    }
    assert_eq!(guide(&app, "lineup:1").await["programs"], json!([]));
}

#[tokio::test]
async fn a_busy_xtream_directory_does_not_block_an_authorized_m3u_guide() {
    let app = fixture();
    let (m3u, ids) = m3u(&app).await;
    let now = util::now();
    let config = json!({"server_url":"https://fixture.example","username":"u","password":"p"});
    let (status, body) = request(&app, "member-token-1", "PUT", "/api/profiles/1/source-integrations",
        json!({"revision":1,"plugin_id":"xtream","configuration":config})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let xtream = body["configuration"]["assignments"].as_array().unwrap().iter()
        .filter_map(|a| a["connection_id"].as_str()).find(|id| id.starts_with("xtream:")).unwrap();
    let rows: Vec<_> = (1..=4).map(|n| json!({"stream_id":n,"name":format!("Blocked {n}")})).collect();
    let channels = viptv_engine::live::parse_xtream(
        &json!(rows).to_string(), xtream, &serde_json::from_value(config).unwrap(),
    ).unwrap();
    let mut requested: Vec<_> = channels.iter().map(|c| c.channel.id.clone()).collect();
    requested.push(ids[0].clone());
    seed(&app, xtream, channels).await;
    for cache in app.live_cache.lock().await.values_mut() {
        cache.revision = 2;
    }
    {
        let db = app.db.lock().unwrap();
        db.execute("INSERT INTO live_source_schedule_v1(source,epg_id,start,stop,title)
                    VALUES(?1,'one',?2,?3,'Independent Show')", params![m3u,now - 60,now + 3600]).unwrap();
        db.execute("INSERT INTO live_source_fetch_v1(source,checked_at,fetched_at) VALUES(?1,?2,?2)", params![m3u, now]).unwrap();
    }
    let gate = app.live_fetch_gates.connection(xtream).unwrap();
    let _held = gate.lock().await;
    let (status, batch) = request(&app, "member-token-1", "POST", "/api/profiles/1/live/guides",
        json!({"channel_ids":requested,"from":now,"to":now + 3600})).await;
    assert_eq!(status, StatusCode::OK, "{batch}");
    assert_eq!(batch["guides"][4]["programs"][0]["title"], "Independent Show", "{batch}");
}

#[tokio::test]
async fn native_empty_feed_keeps_the_last_guide_and_retries() {
    let app = fixture();
    let (connection, ids) = m3u(&app).await;
    let now = util::now();
    let xmltv = format!(r#"<tv><programme channel="one" start="{}" stop="{}"><title>First program</title></programme></tv>"#, stamp(now - 60), stamp(now + 3600));
    TEST_RESPONSES.with(|r| r.borrow_mut().insert(connection.clone(), (200, None, xmltv.into_bytes())));
    guide(&app, &ids[0]).await;
    fetched(&app, &connection, 1).await;

    age(&app, &connection);
    let other = format!(r#"<tv><programme channel="elsewhere" start="{}" stop="{}"><title>Not ours</title></programme></tv>"#, stamp(now - 60), stamp(now + 3600));
    TEST_RESPONSES.with(|r| r.borrow_mut().insert(connection.clone(), (200, None, other.into_bytes())));
    guide(&app, &ids[0]).await;
    fetched(&app, &connection, 2).await;
    assert_eq!(failed(&app, &connection).await, "guide_empty");
    assert_eq!(guide(&app, &ids[0]).await["programs"][0]["title"], "First program", "last good schedule kept");
    let checked: i64 = app.db.lock().unwrap()
        .query_row("SELECT checked_at FROM live_source_fetch_v1 WHERE source=?1", [&connection], |r| r.get(0))
        .unwrap();
    let db = app.db.lock().unwrap();
    assert!(!super::guide_store::due(&db, &connection, checked + super::guide_store::RETRY_SECONDS - 1));
    assert!(super::guide_store::due(&db, &connection, checked + super::guide_store::RETRY_SECONDS));
}

#[tokio::test]
async fn native_first_empty_feed_does_not_download_per_guide() {
    let app = fixture();
    let (connection, ids) = m3u(&app).await;
    TEST_RESPONSES.with(|r| r.borrow_mut().insert(connection.clone(), (200, None, b"<tv></tv>".to_vec())));
    guide(&app, &ids[0]).await;
    fetched(&app, &connection, 1).await;
    assert_eq!(failed(&app, &connection).await, "guide_empty");
    for id in &ids {
        let missing = guide(&app, id).await;
        assert_eq!(missing["reason"], "No programme guide for this channel", "{missing}");
    }
    assert_eq!(TEST_REQUESTS.with(|r| r.borrow().len()), 1);
    assert!(app.live_cache.lock().await.get(&connection).unwrap().xmltv.is_none(), "no per-guide download after an empty feed");
}

#[tokio::test]
async fn legacy_provider_guides_are_unchanged_by_native_sources() {
    let app = fixture();
    let connection = connect(&app, "xtream", json!({"server_url":"https://provider.example","username":"fixture-user","password":"fixture-password"})).await;
    let now = util::now();
    {
        let db = app.db.lock().unwrap();
        db.execute_batch("INSERT INTO providers(id,name,url,username,password,enabled,enable_live,enable_movies,enable_series) VALUES(10,'Owned','https://provider.invalid','u','p',1,1,0,0);
            INSERT INTO provider_ownership VALUES(10,1);
            INSERT INTO provider_live(id,provider_id,stream_id,name,epg_channel_id) VALUES('iptv:10:1',10,'1','US| News','News.us');").unwrap();
        db.execute("INSERT INTO provider_schedule_fetch_v1(provider_id,checked_at,fetched_at) VALUES(10,?1,?1)", [now]).unwrap();
        db.execute("INSERT INTO provider_schedule_v1(provider_id,epg_id,start,stop,title,description) VALUES(10,'news.us',?1,?2,'Legacy News','Desk')", [now - 60, now + 3600]).unwrap();
        db.execute("INSERT INTO live_source_schedule_v1(source,epg_id,start,stop,title,description) VALUES(?1,'news.us',?2,?3,'Native News',NULL)", params![connection, now - 60, now + 3600]).unwrap();
        db.execute("INSERT INTO live_source_fetch_v1(source,checked_at,fetched_at) VALUES(?1,?2,?2)", params![connection, now]).unwrap();
    }
    crate::test_support::encrypt_fixture_sources(&app);
    crate::provider::public_guide::rematch(&app.providers, None).unwrap();
    assert_eq!(
        app.providers.guide("iptv:10:1".into()).await.unwrap(),
        json!({"programs":[{"id":format!("News.us:{}", now - 60),"title":"Legacy News","description":"Desk","start":now - 60,"end":now + 3600,"new":false}],"source":"provider_guide"})
    );
}
