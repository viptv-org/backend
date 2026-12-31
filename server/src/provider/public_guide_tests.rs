use super::*;
use crate::{auth_integration_tests::fixture, test_support::request};
use axum::{
    extract::Path,
    http::{HeaderMap, Method, StatusCode},
    response::IntoResponse,
    routing::any,
    Router,
};
use std::io::Write;
use std::sync::atomic::{AtomicUsize, Ordering};

fn stamp(seconds: i64) -> String {
    chrono::DateTime::from_timestamp(seconds, 0)
        .unwrap()
        .format("%Y%m%d%H%M%S +0000")
        .to_string()
}

fn feed(now: i64, channels: &[(&str, &str)]) -> String {
    let mut out = String::from(r#"<?xml version="1.0"?><!DOCTYPE tv SYSTEM "xmltv.dtd"><tv>"#);
    for (id, name) in channels {
        out += &format!(r#"<channel id="{id}"><display-name>{name}</display-name></channel>"#);
    }
    for (id, name) in channels {
        if *id == "Quiet.us" {
            continue;
        }
        out += &format!(
            r#"<programme channel="{id}" start="{}" stop="{}"><title>{name} Now</title><desc>On {name}</desc></programme>
            <programme channel="{id}" start="{}" stop="{}"><title>{name} Later</title><new/></programme>
            <programme channel="{id}" start="{}" stop="{}"><title>Too Far</title></programme>"#,
            stamp(now - 600),
            stamp(now + 3000),
            stamp(now + 3000),
            stamp(now + 6600),
            stamp(now + 40 * 3600),
            stamp(now + 41 * 3600),
        );
    }
    out + "</tv>"
}

fn gzip(text: &str) -> Vec<u8> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(text.as_bytes()).unwrap();
    encoder.finish().unwrap()
}

#[test]
fn parse_reads_gzip_channels_and_marks_scheduled_ones() {
    let now = 1_800_000_000;
    let parsed = parse(&gzip(&feed(now, &[("Alpha.us", "Alpha"), ("Quiet.us", "Quiet")])), now).unwrap();
    let channels: Vec<(&str, bool)> = parsed.channels.iter().map(|(c, s)| (c.id.as_str(), *s)).collect();
    assert_eq!(channels, [("Alpha.us", true), ("Quiet.us", false)]);
    let titles: Vec<&str> = parsed.rows.iter().map(|r| r.title.as_str()).collect();
    assert_eq!(titles, ["Alpha Now", "Alpha Later"]);
}

#[tokio::test]
async fn a_bare_usa_west_stream_uses_the_native_pacific_programme_times() {
    let app = fixture();
    let now = crate::util::now();
    {
        let db = app.db.lock().unwrap();
        db.execute("INSERT INTO public_guide_channel_v1 VALUES('test/empty','Example.Movies.(Pacific).us2','[\"Example Movies (Pacific)\"]',0)", []).unwrap();
        db.execute_batch("INSERT INTO providers(id,name,url,username,password,enabled,enable_live,enable_movies,enable_series)
                VALUES(1,'Fixture','https://provider.invalid','u','p',1,1,0,0);
            INSERT INTO provider_ownership VALUES(1,1);
            INSERT INTO provider_live(id,provider_id,stream_id,name,category,epg_channel_id)
                VALUES('iptv:1:1',1,'1','USA Example Movies West','USA | Family','examplemovieswest.us');").unwrap();
        db.execute("INSERT INTO provider_schedule_fetch_v1(provider_id,checked_at,fetched_at) VALUES(1,?1,?1)", [now]).unwrap();
        db.execute("INSERT INTO provider_cache VALUES(1,'get_short_epg:1',?1,?2)", params![now + 600, json!({"epg_listings":[]}).to_string()]).unwrap();
    }
    crate::test_support::encrypt_fixture_sources(&app);
    let xml = feed(now, &[("Example.Movies.(Pacific).us2", "Example Movies (Pacific)")]);
    app.providers.store_feed("test/us", parse(xml.as_bytes(), now).unwrap(), now, Validators::default()).await.unwrap();
    let (status, guide) = request(&app, "member-token-1", "GET", "/api/profiles/1/live/iptv:1:1/guide", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{guide}");
    assert_eq!(guide["programs"][0]["title"], "Example Movies (Pacific) Now", "{guide}");
    assert_eq!(guide["programs"][0]["start_millis"], (now - 600) * 1000);
}

#[tokio::test]
async fn shared_provider_ids_keep_east_and_west_separate_in_raw_and_merged_guides() {
    let app = fixture();
    let now = crate::util::now();
    {
        let db = app.db.lock().unwrap();
        db.execute_batch("INSERT INTO providers(id,name,url,username,password,enabled,enable_live,enable_movies,enable_series)
                VALUES(1,'Fixture','https://provider.invalid','u','p',1,1,0,0),
                      (2,'Second','https://second.invalid','u','p',1,1,0,0);
            INSERT INTO provider_ownership VALUES(1,1),(2,1);
            INSERT INTO provider_live(id,provider_id,stream_id,name,category,epg_channel_id)
                VALUES('iptv:1:1',1,'1','US | Example Movies (E)','USA | Family','ExampleMovies.us'),
                      ('iptv:1:2',1,'2','USA Example Movies (W)','USA | Family','examplemovies.us'),
                      ('iptv:2:1',2,'1','USA Example Movies West','USA | Family','examplemovies.us');
            INSERT INTO live_lineup_channels(id,account_id,lineup_id,category_name,channel_name,channel_number,epg_id)
                VALUES(11,1,'custom:1','Family','Example Movies East',11,'examplemovies.us'),
                      (12,1,'custom:1','Family','Example Movies West',12,'examplemovies.us'),
                      (13,1,'custom:1','Family','Example Movies West',13,'examplemovies.us');
            INSERT INTO live_lineup_channel_streams(channel_id,source_id,raw_channel_id,stream_name,match_method,match_score,quality_rank)
                VALUES(11,'iptv:1','iptv:1:1','US | Example Movies (E)','manual',100,1),
                      (12,'iptv:1','iptv:1:2','USA Example Movies (W)','manual',100,1),
                      (13,'iptv:2','iptv:2:1','USA Example Movies West','manual',100,1);").unwrap();
        db.execute("INSERT INTO provider_schedule_fetch_v1(provider_id,checked_at,fetched_at) VALUES(1,?1,?1),(2,?1,?1)", [now]).unwrap();
        db.execute("INSERT INTO provider_schedule_v1(provider_id,epg_id,start,stop,title)
            VALUES(1,'examplemovies.us',?1,?2,'Provider East'),(1,'manual.us',?1,?2,'Manual Choice'),
                  (2,'examplemovies.us',?1,?2,'Provider West')", [now - 60, now + 3600]).unwrap();
    }
    crate::test_support::encrypt_fixture_sources(&app);
    let xml = feed(now, &[("Example.Movies.(Pacific).us2", "Example Movies (Pacific)"), ("examplemovies.us", "Example Movies East")]);
    app.providers.store_feed("test/us", parse(xml.as_bytes(), now).unwrap(), now, Validators::default()).await.unwrap();

    let ids = ["iptv:1:1", "iptv:1:2", "iptv:2:1", "lineup:11", "lineup:12", "lineup:13"];
    let titles = ["Provider East", "Example Movies (Pacific) Now", "Provider West"];
    let (status, batch) = request(&app, "member-token-1", "POST", "/api/profiles/1/live/guides",
        json!({"channel_ids": ids, "from": now, "to": now + 3600})).await;
    assert_eq!(status, StatusCode::OK, "{batch}");
    for (index, id) in ids.iter().enumerate() {
        let (status, guide) = request(&app, "member-token-1", "GET", &format!("/api/profiles/1/live/{id}/guide"), Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{guide}");
        assert_eq!(guide["programs"][0]["title"], titles[index % 3], "{id}");
        assert_eq!(batch["guides"][index]["programs"], guide["programs"], "{id}");
        if index % 3 == 1 {
            assert_eq!(guide["programs"][0]["start_millis"], (now - 600) * 1000);
        }
    }
    for id in ["iptv:1:2", "lineup:12"] {
        let (status, pin) = request(&app, "member-token-1", "PUT", "/api/iptv/live/epg-pin",
            json!({"channel_id": id, "epg_id": "manual.us"})).await;
        assert_eq!(status, StatusCode::OK, "{pin}");
        let (_, guide) = request(&app, "member-token-1", "GET", &format!("/api/profiles/1/live/{id}/guide"), Value::Null).await;
        assert_eq!(guide["programs"][0]["title"], "Manual Choice", "{guide}");
    }
    app.db.lock().unwrap().execute("UPDATE provider_live SET name='USA Example Movies East' WHERE id='iptv:1:2'", []).unwrap();
    let (status, pinned) = request(&app, "member-token-1", "POST", "/api/profiles/1/live/guides",
        json!({"channel_ids": ids, "from": now, "to": now + 3600})).await;
    assert_eq!(status, StatusCode::OK, "{pinned}");
    for index in [1, 4] {
        assert_eq!(pinned["guides"][index]["programs"][0]["title"], "Manual Choice", "{}", ids[index]);
    }
    app.db.lock().unwrap().execute("UPDATE providers SET enabled=0 WHERE id=1", []).unwrap();
    let (status, visible) = request(&app, "member-token-1", "POST", "/api/profiles/1/live/guides",
        json!({"channel_ids": ids, "from": now, "to": now + 3600})).await;
    assert_eq!(status, StatusCode::OK, "{visible}");
    let visible: Vec<_> = visible["guides"].as_array().unwrap().iter()
        .map(|g| g["channel_id"].as_str().unwrap()).collect();
    assert_eq!(visible, ["iptv:2:1", "lineup:13"]);
}

#[tokio::test]
async fn an_unassigned_schedule_cannot_supply_a_bare_id_or_a_manual_pin() {
    let app = fixture();
    let now = crate::util::now();
    {
        let db = app.db.lock().unwrap();
        db.execute_batch("INSERT INTO providers(id,name,url,username,password,enabled,enable_live,enable_movies,enable_series)
                VALUES(1,'Unassigned','https://first.invalid','u','p',1,1,0,0),
                      (2,'Assigned','https://second.invalid','u','p',1,1,0,0);
            INSERT INTO provider_ownership VALUES(1,1),(2,1);
            INSERT INTO provider_live(id,provider_id,stream_id,name,category,epg_channel_id)
                VALUES('iptv:1:1',1,'1','USA Example Movies (E)','USA | Family','examplemovies.us'),
                      ('iptv:2:1',2,'1','USA Example Movies (W)','USA | Family','examplemovies.us');
            INSERT INTO live_lineup_channels(id,account_id,lineup_id,category_name,channel_name,channel_number,epg_id)
                VALUES(1,1,'custom:1','Family','Example Movies West',12,'examplemovies.us');
            INSERT INTO live_lineup_channel_streams(channel_id,source_id,raw_channel_id,stream_name,match_method,match_score,quality_rank)
                VALUES(1,'iptv:1','iptv:1:1','USA Example Movies (E)','manual',100,1),
                      (1,'iptv:2','iptv:2:1','USA Example Movies (W)','manual',100,1),
                      (1,'iptv:2','iptv:1:1','Stale mapping','manual',100,1);").unwrap();
        db.execute("INSERT INTO provider_schedule_fetch_v1(provider_id,checked_at,fetched_at) VALUES(2,?1,?1)", [now]).unwrap();
        db.execute("INSERT INTO provider_schedule_v1(provider_id,epg_id,start,stop,title)
            VALUES(1,'examplemovies.us',?1,?2,'Unassigned East'),(1,'manual.us',?1,?2,'Unassigned Choice'),
                  (2,'manual.us',?1,?2,'Assigned Choice')", [now - 60, now + 3600]).unwrap();
        db.execute("INSERT INTO provider_cache VALUES(2,'get_short_epg:1',?1,?2)", params![now + 600, json!({"epg_listings":[]}).to_string()]).unwrap();
    }
    crate::test_support::encrypt_fixture_sources(&app);
    let (status, saved) = request(&app, "member-token-1", "PUT", "/api/profiles/1/integrations",
        json!({"revision":0,"browsing_plugin":"stremio","assignments":[{"connection_id":"iptv:2","enabled":["LiveTv"]}]})).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let (status, unassigned) = request(&app, "member-token-1", "GET", "/api/profiles/1/live/iptv:1:1/guide", Value::Null).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{unassigned}");
    let xml = feed(now, &[("Example.Movies.(Pacific).us2", "Example Movies (Pacific)"),
                          ("another.us2", "Example Movies (W)")]);
    app.providers.store_feed("test/us", parse(xml.as_bytes(), now).unwrap(), now, Validators::default()).await.unwrap();
    for id in ["iptv:2:1", "lineup:1"] {
        let path = format!("/api/profiles/1/live/{id}/guide");
        let (status, guide) = request(&app, "member-token-1", "GET", &path, Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{guide}");
        assert_eq!(guide["programs"], json!([]), "{id}");
        let (status, pin) = request(&app, "member-token-1", "PUT", "/api/iptv/live/epg-pin",
            json!({"channel_id":id,"epg_id":"manual.us"})).await;
        assert_eq!(status, StatusCode::OK, "{pin}");
        let (_, guide) = request(&app, "member-token-1", "GET", &path, Value::Null).await;
        assert_eq!(guide["programs"][0]["title"], "Assigned Choice", "{id}");
    }
}

#[tokio::test]
async fn repair_keeps_scheduled_backings_and_prior_repairs_without_guessing_the_edition() {
    let app = fixture();
    let now = crate::util::now();
    {
        let db = app.db.lock().unwrap();
        db.execute_batch("INSERT INTO providers(id,name,url,username,password,enabled,enable_live,enable_movies,enable_series)
                VALUES(1,'Fixture','https://provider.invalid','u','p',1,1,0,0),
                      (2,'Offline','https://disabled.invalid','u','p',0,1,0,0);
            INSERT INTO provider_ownership VALUES(1,1),(2,1);
            INSERT INTO live_view_settings(account_id,mode,active_lineup_id) VALUES(1,'lineup','US_Combined');
            INSERT INTO provider_live(id,provider_id,stream_id,name,category,epg_channel_id)
                VALUES('iptv:1:1',1,'1','USA Example Movies West','USA | Family','examplemovieswest.us'),
                      ('iptv:1:2',1,'2','Example Movies','Family',NULL),
                      ('iptv:1:3',1,'3','US | Weather Desk HD','News',NULL),
                      ('iptv:1:4',1,'4','Evening Arts','Arts',NULL),
                      ('iptv:1:5',1,'5','Other Station','Arts','reused.us'),
                      ('iptv:2:1',2,'1','US | Example Movies','Family','examplemovies.us');
            INSERT INTO live_lineup_channels(id,account_id,lineup_id,category_name,channel_name,channel_number,epg_id)
                VALUES(11,1,'US_Combined','Family','Example Movies West',11,'examplemovieswest.us'),
                      (12,1,'US_Combined','Family','Example Movies',12,'reused.us'),
                      (13,1,'US_Combined','News','Weather Desk',13,'weather.desk'),
                      (14,1,'US_Combined','Arts','Evening Arts',14,'Arts.us');
            INSERT INTO live_lineup_channel_streams(channel_id,source_id,raw_channel_id,stream_name,match_method,match_score,quality_rank)
                VALUES(11,'iptv:1','iptv:1:1','Example Movies West','manual',100,1),
                      (12,'iptv:1','iptv:1:2','Example Movies','manual',100,1),
                      (12,'iptv:2','iptv:2:1','Disabled','manual',100,1),
                      (12,'iptv:1','missing','Stale stream','manual',100,1),
                      (13,'iptv:1','iptv:1:3','Weather Desk','manual',100,1),
                      (14,'iptv:1','iptv:1:4','Evening Arts','manual',100,1);
            INSERT INTO public_guide_match_v2(live_id,source,feed,guide_id,shift_seconds)
                VALUES('lineup:14','epg_janitor','test/us','Arts.us',0);").unwrap();
        db.execute("INSERT INTO provider_schedule_fetch_v1(provider_id,checked_at,fetched_at) VALUES(1,?1,?1)", [now]).unwrap();
        db.execute("INSERT INTO provider_schedule_v1(provider_id,epg_id,start,stop,title)
            VALUES(1,'weather.desk',?1,?2,'Local Forecast'),(1,'reused.us',?1,?2,'Wrong Station')", [now - 60, now + 3600]).unwrap();
        for n in 1..=4 {
            db.execute("INSERT INTO provider_cache VALUES(1,?1,?2,?3)", params![format!("get_short_epg:{n}"), now + 600, json!({"epg_listings":[]}).to_string()]).unwrap();
        }
    }
    crate::test_support::encrypt_fixture_sources(&app);
    let xml = feed(now, &[("Example.Movies.(Pacific).us2", "Example Movies (Pacific)"), ("Arts.us", "Evening Arts")]);
    app.providers.store_feed("test/us", parse(xml.as_bytes(), now).unwrap(), now, Validators::default()).await.unwrap();
    app.db.lock().unwrap().execute_batch(
        "INSERT INTO public_guide_match_v2(live_id,source,feed,guide_id,shift_seconds) VALUES
             ('missing','provider:1','test/us','Example.Movies.(Pacific).us2',0),
             ('iptv:2:1','provider:2','test/us','Example.Movies.(Pacific).us2',0);").unwrap();
    for apply in [false, true] {
        let (status, report) = request(&app, "member-token-1", "POST", "/api/iptv/live/epg-heal", json!({"apply":apply})).await;
        assert_eq!(status, StatusCode::OK, "{report}");
        assert_eq!(report["scanned"], 4);
        assert_eq!(report["missing_before"], 1, "{report}");
        assert_eq!(report["healed"], 0, "{report}");
    }
    rematch(&app.providers, None).unwrap();
    let (status, batch) = request(&app, "member-token-1", "POST", "/api/profiles/1/live/guides",
        json!({"channel_ids":["lineup:11","lineup:12","lineup:13","lineup:14"], "from": now, "to": now + 3600})).await;
    assert_eq!(status, StatusCode::OK, "{batch}");
    let guides = &batch["guides"];
    assert_eq!(guides[0]["programs"][0]["title"], "Example Movies (Pacific) Now");
    assert_eq!(guides[1]["programs"], json!([]));
    assert_eq!(guides[2]["programs"][0]["title"], "Local Forecast");
    assert_eq!(guides[3]["programs"][0]["title"], "Evening Arts Now");
    app.db.lock().unwrap().execute("UPDATE live_lineup_channels SET channel_name='Different Station' WHERE id=14", []).unwrap();
    rematch(&app.providers, None).unwrap();
    let (_, guide) = request(&app, "member-token-1", "GET", "/api/profiles/1/live/lineup:14/guide", Value::Null).await;
    assert_eq!(guide["programs"], json!([]), "{guide}");
}

#[tokio::test]
async fn a_new_public_match_refetches_the_body_and_respects_failure_backoff() {
    let mut app = fixture();
    app.providers.allow_test_loopback = true;
    let now = crate::util::now();
    let hits = Arc::new(AtomicUsize::new(0));
    let served = hits.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/test.xml", listener.local_addr().unwrap());
    let _task = crate::test_support::spawn(async move {
        axum::serve(listener, Router::new().route("/test.xml", any(move |method: Method, headers: HeaderMap| {
            let served = served.clone();
            async move {
                if method != Method::GET {
                    return StatusCode::OK.into_response();
                }
                if served.fetch_add(1, Ordering::Relaxed) == 1 {
                    return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                }
                if headers.contains_key("if-none-match") {
                    return StatusCode::NOT_MODIFIED.into_response();
                }
                ([("etag", "\"v1\"")], feed(now, &[("Example.Movies.(Pacific).us2", "Example Movies (Pacific)")])).into_response()
            }
        }))).await.unwrap();
    });
    let service = &app.providers;
    assert_eq!(service.refresh_feed("test/us", &url).await, Ok(true));
    assert_eq!(rematch(service, None), Ok(0));
    assert_eq!(service.refresh_feed("test/us", &url).await, Ok(false));
    {
        let db = app.db.lock().unwrap();
        db.execute_batch("INSERT INTO providers(id,name,url,username,password,enabled,enable_live,enable_movies,enable_series)
                VALUES(1,'Fixture','https://provider.invalid','u','p',1,1,0,0);
            INSERT INTO provider_ownership VALUES(1,1);
            INSERT INTO provider_live(id,provider_id,stream_id,name,category,epg_channel_id)
                VALUES('iptv:1:1',1,'1','USA Example Movies West','USA | Family','examplemovieswest.us');").unwrap();
        db.execute("INSERT INTO provider_schedule_fetch_v1(provider_id,checked_at,fetched_at) VALUES(1,?1,?1)", [now]).unwrap();
    }
    crate::test_support::encrypt_fixture_sources(&app);
    assert_eq!(rematch(service, Some("provider:1")), Ok(1));
    assert_eq!(service.refresh_feed("test/us", &url).await, Err("provider_unavailable".into()));
    assert_eq!(rematch(service, None), Ok(1));
    assert_eq!(service.refresh_feed("test/us", &url).await, Ok(false));
    assert_eq!(hits.load(Ordering::Relaxed), 2);
    app.db.lock().unwrap().execute(
        "UPDATE public_guide_feed_v1 SET checked_at=checked_at-?1 WHERE feed='test/us'", [RETRY_SECONDS]).unwrap();
    assert_eq!(service.refresh_feed("test/us", &url).await, Ok(true));
    assert_eq!(rematch(service, None), Ok(1));
    assert_eq!(service.refresh_feed("test/us", &url).await, Ok(false));
    assert_eq!(hits.load(Ordering::Relaxed), 3);
    let guide = service.guide("iptv:1:1".into()).await.unwrap();
    assert_eq!(guide["programs"][0]["title"], "Example Movies (Pacific) Now");
    assert_eq!(guide["programs"][0]["start"], now - 600);
}

#[tokio::test]
async fn a_combined_guide_batch_reads_each_provider_directory_once() {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
    let app = fixture();
    let now = crate::util::now();
    {
        let db = app.db.lock().unwrap();
        db.execute_batch("INSERT INTO providers(id,name,url,username,password,enabled,enable_live,enable_movies,enable_series)
                VALUES(1,'Fixture','https://provider.invalid','u','p',1,1,0,0);
            INSERT INTO provider_ownership VALUES(1,1);
            INSERT INTO live_view_settings(account_id,mode) VALUES(1,'combined');
            INSERT INTO provider_live(id,provider_id,stream_id,name,category,epg_channel_id,ordinal)
                VALUES('iptv:1:1',1,'1','US:* Example Channel East FHD','US | Family','examplechannel.us',1),
                      ('iptv:1:2',1,'2','US:* Example Channel West HD','US | Family','examplechannel.us',2);").unwrap();
        db.execute("INSERT INTO provider_schedule_v1(provider_id,epg_id,start,stop,title)
            VALUES(1,'examplechannel.us',?1,?2,'Provider East')", [now - 60, now + 3600]).unwrap();
    }
    crate::test_support::encrypt_fixture_sources(&app);
    let xml = feed(now, &[("Example.Channel.HD.us2", "Example Channel HD"),
                          ("The.Example.Channel.HD.(Pacific).us2", "The Example Channel HD (Pacific)")]);
    app.providers.store_feed("test/us", parse(xml.as_bytes(), now).unwrap(), now, Validators::default()).await.unwrap();
    let (status, page) = request(&app, "member-token-1", "GET", "/api/profiles/1/live/channels", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let ids: Vec<_> = page["channels"].as_array().unwrap().iter().map(|c| c["id"].clone()).collect();
    assert_eq!(ids.len(), 2);
    let reads = Arc::new(AtomicUsize::new(0));
    let counted = reads.clone();
    app.db.lock().unwrap().authorizer(Some(move |ctx: AuthContext<'_>| {
        if let AuthAction::Read { table_name: "provider_live", column_name: "logo", .. } = ctx.action {
            counted.fetch_add(1, Ordering::Relaxed);
        }
        Authorization::Allow
    }));
    let (status, batch) = request(&app, "member-token-1", "POST", "/api/profiles/1/live/guides",
        json!({"channel_ids": ids, "from": now, "to": now + 3600})).await;
    app.db.lock().unwrap().authorizer(None::<fn(AuthContext<'_>) -> Authorization>);
    assert_eq!(status, StatusCode::OK, "{batch}");
    assert_eq!(batch["guides"][0]["programs"][0]["title"], "Provider East");
    assert_eq!(batch["guides"][1]["programs"][0]["title"], "The Example Channel HD (Pacific) Now");
    assert_eq!(batch["guides"][1]["programs"][0]["start_millis"], (now - 600) * 1000);
    assert_eq!(reads.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn a_raw_public_repair_survives_rematching_only_while_the_station_is_current() {
    let app = fixture();
    let now = crate::util::now();
    {
        let db = app.db.lock().unwrap();
        db.execute_batch("INSERT INTO providers(id,name,url,username,password,enabled,enable_live,enable_movies,enable_series)
                VALUES(1,'Fixture','https://provider.invalid','u','p',1,1,0,0);
            INSERT INTO provider_ownership VALUES(1,1);
            INSERT INTO provider_live(id,provider_id,stream_id,name) VALUES('opaque',1,'1','Cedar Movies');
            INSERT INTO public_guide_channel_v1 VALUES('test/us','cedar.us','[\"Cedar Movies\"]',1);").unwrap();
        db.execute("INSERT INTO public_guide_programme_v1(feed,guide_id,start,stop,title)
                    VALUES('test/us','cedar.us',?1,?2,'Cedar Show')", [now - 60, now + 3600]).unwrap();
        db.execute("INSERT INTO provider_cache VALUES(1,'get_short_epg:1',?1,?2)", params![now + 600, json!({"epg_listings":[]}).to_string()]).unwrap();
    }
    crate::test_support::encrypt_fixture_sources(&app);
    let scan = |apply| request(&app, "member-token-1", "POST", "/api/iptv/live/epg-heal", json!({"apply":apply}));
    let (_, applied) = scan(true).await;
    assert_eq!(applied["healed"], 1, "{applied}");
    app.db.lock().unwrap().execute_batch(
        "DELETE FROM provider_live WHERE id='opaque';
         INSERT INTO provider_live(id,provider_id,stream_id,name) VALUES('opaque',1,'1','Cedar Movies');
         INSERT INTO provider_live_generations VALUES(1,1);").unwrap();
    assert_eq!(app.providers.guide("opaque".into()).await.unwrap()["programs"][0]["title"], "Cedar Show");
    rematch(&app.providers, None).unwrap();
    assert_eq!(app.providers.guide("opaque".into()).await.unwrap()["programs"][0]["title"], "Cedar Show");
    app.db.lock().unwrap().execute("UPDATE provider_live SET name='Another Station' WHERE id='opaque'", []).unwrap();
    assert_eq!(app.providers.guide("opaque".into()).await.unwrap()["programs"], json!([]));
    rematch(&app.providers, None).unwrap();
    assert_eq!(app.providers.guide("opaque".into()).await.unwrap()["programs"], json!([]));
    let (_, preview) = scan(false).await;
    assert_eq!(preview["missing_before"], 1);
    assert_eq!(preview["healed"], 0);
}

#[tokio::test]
async fn a_raw_batch_refreshes_when_the_provider_reuses_a_channel_id() {
    let app = fixture();
    let now = crate::util::now();
    {
        let db = app.db.lock().unwrap();
        db.execute_batch("INSERT INTO providers(id,name,url,username,password,enabled,enable_live,enable_movies,enable_series)
                VALUES(1,'Fixture','https://provider.invalid','u','p',1,1,0,0);
            INSERT INTO provider_ownership VALUES(1,1);
            INSERT INTO provider_live_generations VALUES(1,1);
            INSERT INTO provider_live(id,provider_id,stream_id,name,epg_channel_id)
                VALUES('opaque',1,'1','First','first.us');").unwrap();
        db.execute("INSERT INTO provider_schedule_fetch_v1(provider_id,checked_at,fetched_at) VALUES(1,?1,?1)", [now]).unwrap();
        db.execute("INSERT INTO provider_schedule_v1(provider_id,epg_id,start,stop,title)
                    VALUES(1,'first.us',?1,?2,'First Show'),(1,'second.us',?1,?2,'Second Show')", [now - 60, now + 3600]).unwrap();
    }
    crate::test_support::encrypt_fixture_sources(&app);
    let ask = || request(&app, "member-token-1", "POST", "/api/profiles/1/live/guides",
        json!({"channel_ids":["opaque"], "from":now, "to":now + 3600}));
    assert_eq!(ask().await.1["guides"][0]["programs"][0]["title"], "First Show");
    app.db.lock().unwrap().execute_batch(
        "UPDATE provider_live SET name='Second',epg_channel_id='second.us' WHERE id='opaque';
         UPDATE provider_live_generations SET generation=2 WHERE provider_id=1;").unwrap();
    assert_eq!(ask().await.1["guides"][0]["programs"][0]["title"], "Second Show");
}

#[tokio::test]
async fn replacing_a_station_with_the_same_id_hides_old_guides_before_and_after_rematching() {
    let app = fixture();
    let now = crate::util::now();
    {
        let db = app.db.lock().unwrap();
        db.execute_batch("INSERT INTO providers(id,name,url,username,password,enabled,enable_live,enable_movies,enable_series)
                VALUES(1,'Fixture','https://provider.invalid','u','p',1,1,0,0);
            INSERT INTO provider_ownership VALUES(1,1);
            INSERT INTO provider_live_generations VALUES(1,1);
            INSERT INTO provider_live(id,provider_id,stream_id,name,category,epg_channel_id)
                VALUES('iptv:1:1',1,'1','USA Example Movies West','USA | Family','examplemovieswest.us');
            INSERT INTO live_lineup_channels(id,account_id,lineup_id,category_name,channel_name,channel_number)
                VALUES(1,1,'custom:1','Family','Channel One',1);
            INSERT INTO live_lineup_channel_streams(channel_id,source_id,raw_channel_id,stream_name,match_method,match_score,quality_rank)
                VALUES(1,'iptv:1','iptv:1:1','Channel One','manual',100,1);").unwrap();
        db.execute("INSERT INTO provider_schedule_fetch_v1(provider_id,checked_at,fetched_at) VALUES(1,?1,?1)", [now]).unwrap();
        db.execute("INSERT INTO provider_cache VALUES(1,'get_short_epg:1',?1,?2)", params![now+600,json!({"epg_listings":[]}).to_string()]).unwrap();
    }
    crate::test_support::encrypt_fixture_sources(&app);
    let xml = feed(now, &[("Example.Movies.(Pacific).us2", "Example Movies (Pacific)"), ("local.us", "Local Desk")]);
    app.providers.store_feed("test/us", parse(xml.as_bytes(), now).unwrap(), now, Validators::default()).await.unwrap();
    let ask = || request(&app, "member-token-1", "POST", "/api/profiles/1/live/guides",
        json!({"channel_ids":["iptv:1:1","lineup:1"],"from":now,"to":now+3600}));
    let (_, original) = ask().await;
    for i in 0..2 {
        assert_eq!(original["guides"][i]["programs"][0]["title"], "Example Movies (Pacific) Now");
    }
    app.db.lock().unwrap().execute_batch(
        "DELETE FROM provider_live WHERE id='iptv:1:1';
         INSERT INTO provider_live(id,provider_id,stream_id,name,category,epg_channel_id,ordinal)
            VALUES('iptv:1:1',1,'1','USA Example Movies West','USA | Family','examplemovieswest.us',2);
         UPDATE provider_live_generations SET generation=2;").unwrap();
    assert_eq!(ask().await.1["guides"][0]["programs"], original["guides"][0]["programs"]);
    app.db.lock().unwrap().execute_batch(
        "DELETE FROM provider_live WHERE id='iptv:1:1';
         INSERT INTO provider_live(id,provider_id,stream_id,name,category,epg_channel_id)
            VALUES('iptv:1:1',1,'1','US | Local Desk','US | News',NULL);
         UPDATE provider_live_generations SET generation=3;").unwrap();
    let (_, pending) = ask().await;
    for i in 0..2 {
        assert_eq!(pending["guides"][i]["programs"], json!([]), "{pending}");
    }
    rematch(&app.providers, Some("provider:1")).unwrap();
    app.providers.store_feed("test/us", parse(xml.as_bytes(), now).unwrap(), now, Validators::default()).await.unwrap();
    let (_, current) = ask().await;
    for i in 0..2 {
        assert_eq!(current["guides"][i]["programs"][0]["title"], "Local Desk Now", "{current}");
    }
    {
        let db = app.db.lock().unwrap();
        db.execute("DELETE FROM public_guide_match_v2 WHERE live_id='iptv:1:1'", []).unwrap();
        db.execute("UPDATE provider_live SET epg_channel_id='own.us'", []).unwrap();
        db.execute("INSERT INTO provider_schedule_v1(provider_id,epg_id,start,stop,title)
            VALUES(1,'own.us',?1,?2,'Provider Desk')", [now-60,now+3600]).unwrap();
    }
    let (_, replaced) = ask().await;
    for i in 0..2 {
        assert_eq!(replaced["guides"][i]["programs"][0]["title"], "Provider Desk", "{replaced}");
    }
}

#[tokio::test]
async fn saved_us_rows_retain_unique_repair_candidates_without_assigning_them() {
    let app = fixture();
    let now = crate::util::now();
    let xml = feed(now, &[
        ("cinema.us2", "Turner Classic Movies HD"),
        ("indie.us2", "IndiePlex HD"),
        ("extra.us2", "Unrelated Station"),
        ("wrong.ca2", "Turner Classic Movies"),
        ("other.us2", "The Word Network"),
    ]);
    let store = || app.providers.store_feed("test/linear", parse(xml.as_bytes(), now).unwrap(), now, Validators::default());
    store().await.unwrap();
    {
        let db = app.db.lock().unwrap();
        db.execute_batch("INSERT INTO providers(id,name,url,username,password,enabled,enable_live,enable_movies,enable_series)
                VALUES(1,'Fixture','https://provider.invalid','u','p',1,1,0,0);
            INSERT INTO provider_ownership VALUES(1,1);
            INSERT INTO provider_live(id,provider_id,stream_id,name,category,epg_channel_id)
                VALUES('test-a',1,'1','USA TCM HD','USA | Movies','TurnerClassicMovies.us'),
                      ('test-b',1,'2','USA IndiePlex HD','USA | Movies',NULL),
                      ('test-c',1,'3','USA Other','USA | Family',NULL);
            INSERT INTO live_lineup_channels(id,account_id,lineup_id,category_name,channel_name,channel_number,epg_id)
                VALUES(1,1,'US_Combined','Movies','TCM',1,'TurnerClassicMovies.us'),
                      (2,1,'US_Combined','Movies','IndiePlex',2,NULL),
                      (3,1,'US_Combined','Family','The Word',3,NULL);
            INSERT INTO live_lineup_channel_streams(channel_id,source_id,raw_channel_id,stream_name,match_method,match_score,quality_rank)
                VALUES(1,'iptv:1','test-a','USA TCM HD','manual',100,1),
                      (2,'iptv:1','test-b','USA IndiePlex HD','manual',100,1),
                      (3,'iptv:1','test-c','USA Other','manual',100,1);").unwrap();
    }
    let (status, _) = request(&app, "member-token-1", "PUT", "/api/iptv/live/settings",
        json!({"mode":"lineup","active_lineup_id":"US_Combined"})).await;
    assert_eq!(status, StatusCode::OK);
    crate::test_support::eventually("activation requests the missing public rows", async || {
        due(&app.db.lock().unwrap(), "test/linear", now).unwrap().then_some(())
    }).await;
    store().await.unwrap();
    assert_eq!(rematch(&app.providers, None), Ok(0));
    {
        let db = app.db.lock().unwrap();
        assert!(!due(&db, "test/linear", now).unwrap());
        let retained = db.prepare("SELECT DISTINCT guide_id FROM public_guide_programme_v1 ORDER BY guide_id").unwrap()
            .query_map([], |r| r.get::<_, String>(0)).unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap();
        assert_eq!(retained, ["cinema.us2", "indie.us2"]);
        assert_eq!(db.query_row("SELECT count(*) FROM public_guide_match_v2", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
    }
    let (_, preview) = request(&app, "member-token-1", "POST", "/api/iptv/live/epg-heal", json!({"apply":false})).await;
    assert_eq!(preview["healed"], 2, "{preview}");
    app.db.lock().unwrap().execute("UPDATE provider_live SET name='USA Unrelated HD' WHERE id='test-b'", []).unwrap();
    let (_, changed) = request(&app, "member-token-1", "POST", "/api/iptv/live/epg-heal", json!({"apply":false})).await;
    assert_eq!(changed["healed"], 1, "{changed}");
    store().await.unwrap();
    let db = app.db.lock().unwrap();
    assert_eq!(db.query_row("SELECT count(*) FROM public_guide_programme_v1 WHERE guide_id='indie.us2'", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
}

#[tokio::test]
async fn an_exact_custom_station_keeps_its_guide_without_public_alias_evidence() {
    let app = fixture();
    let now = crate::util::now();
    {
        let db = app.db.lock().unwrap();
        db.execute_batch("INSERT INTO providers(id,name,url,username,password,enabled,enable_live,enable_movies,enable_series)
                VALUES(1,'Fixture','https://provider.invalid','u','p',1,1,0,0);
            INSERT INTO provider_ownership VALUES(1,1);
            INSERT INTO live_view_settings(account_id,mode,active_lineup_id) VALUES(1,'lineup','US_Combined');
            INSERT INTO provider_live(id,provider_id,stream_id,name) VALUES('test',1,'1','USA TCM HD');
            INSERT INTO live_lineup_channels(id,account_id,lineup_id,category_name,channel_name,channel_number)
                VALUES(1,1,'custom:1','Movies','TCM',1);
            INSERT INTO live_lineup_channel_streams(channel_id,source_id,raw_channel_id,stream_name,match_method,match_score,quality_rank)
                VALUES(1,'iptv:1','test','USA TCM HD','manual',100,1);
            INSERT INTO public_guide_channel_v1 VALUES('test/linear','film.us','[\"TCM\"]',1);").unwrap();
        db.execute("INSERT INTO public_guide_programme_v1(feed,guide_id,start,stop,title)
                    VALUES('test/linear','film.us',?1,?2,'Classic')", [now - 60, now + 3600]).unwrap();
        db.execute("INSERT INTO provider_cache VALUES(1,'get_short_epg:1',?1,?2)", params![now+600,json!({"epg_listings":[]}).to_string()]).unwrap();
    }
    crate::test_support::encrypt_fixture_sources(&app);
    let (_, report) = request(&app, "member-token-1", "POST", "/api/iptv/live/epg-heal", json!({"apply":true})).await;
    assert_eq!(report["healed"], 1, "{report}");
    let (_, guide) = request(&app, "member-token-1", "GET", "/api/profiles/1/live/lineup:1/guide", Value::Null).await;
    assert_eq!(guide["programs"][0]["title"], "Classic");
    let (_, batch) = request(&app, "member-token-1", "POST", "/api/profiles/1/live/guides",
        json!({"channel_ids":["lineup:1"],"from":now,"to":now + 3600})).await;
    assert_eq!(batch["guides"][0]["programs"], guide["programs"]);
}

#[tokio::test]
async fn public_feeds_guide_matched_channels_after_the_provider_schedule() {
    let mut app = fixture();
    app.providers.allow_test_loopback = true;
    let now = crate::util::now();
    let mode = Arc::new(AtomicUsize::new(0));
    let hits = Arc::new(AtomicUsize::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (served_mode, served_hits) = (mode.clone(), hits.clone());
    let _task = crate::test_support::spawn(async move {
        axum::serve(listener, Router::new().route("/:file", any(move |method: Method, headers: HeaderMap, Path(file): Path<String>| {
            let (mode, hits) = (served_mode.clone(), served_hits.clone());
            async move {
                if method != Method::GET {
                    return StatusCode::OK.into_response();
                }
                hits.fetch_add(1, Ordering::Relaxed);
                match mode.load(Ordering::Relaxed) {
                    0 if headers.get("if-none-match").is_some_and(|v| v == "\"v1\"") => StatusCode::NOT_MODIFIED.into_response(),
                    0 if file == "a.xml.gz" => ([("etag", "\"v1\"")], gzip(&feed(now, &[
                        ("WAGA.us", "FOX 5 Atlanta"),
                        ("News.us", "Public News"),
                        ("DiscoveryChannel.us", "Discovery Channel"),
                        ("Quiet.us", "Quiet"),
                    ]))).into_response(),
                    0 => ([("etag", "\"v1\"")], feed(now, &[("Later.us", "Later Channel")])).into_response(),
                    _ => (StatusCode::INTERNAL_SERVER_ERROR, "down").into_response(),
                }
            }
        }))).await.unwrap();
    });
    let event = chrono::DateTime::from_timestamp(now + 3600, 0).unwrap().with_timezone(&crate::provider::EVENT_ZONE);
    {
        let db = app.db.lock().unwrap();
        db.execute_batch("INSERT INTO providers(id,name,url,username,password,enabled,enable_live,enable_movies,enable_series) VALUES(1,'Fixture','https://provider.invalid','private-user','private-password',1,1,0,0);
            INSERT INTO provider_ownership VALUES(1,1);").unwrap();
        for (id, name, epg) in [
            ("iptv:1:1", "US| FOX 5 Atlanta".to_owned(), Some("WAGA.us")),
            ("iptv:1:2", "US| News".to_owned(), Some("News.us")),
            ("iptv:1:3", format!("US (Sports+ 214) | NHL: A vs. B ({})", event.format("%Y-%m-%d %H:%M:%S")), None),
            ("iptv:1:4", "US| Discovery Channel HD".to_owned(), None),
            ("iptv:1:5", "Unknown thing".to_owned(), None),
        ] {
            db.execute("INSERT INTO provider_live(id,provider_id,stream_id,name,epg_channel_id) VALUES(?1,1,?2,?3,?4)", params![id, &id[7..], name, epg]).unwrap();
        }
        db.execute("INSERT INTO provider_schedule_fetch_v1(provider_id,checked_at,fetched_at) VALUES(1,?1,?1)", [now]).unwrap();
        db.execute("INSERT INTO provider_schedule_v1(provider_id,epg_id,start,stop,title,description) VALUES(1,'news.us',?1,?2,'Provider News',NULL)", [now - 60, now + 3600]).unwrap();
        db.execute("INSERT INTO provider_cache VALUES(1,'get_short_epg:5',?1,?2)", params![now + 600, json!({"epg_listings":[]}).to_string()]).unwrap();
    }
    crate::test_support::encrypt_fixture_sources(&app);
    let feeds = vec![("test/a".to_owned(), format!("{base}/a.xml.gz")), ("test/b".to_owned(), format!("{base}/b.xml"))];
    TEST_FEEDS.with(|f| *f.borrow_mut() = feeds.clone());
    let service = app.providers.clone();
    for (feed, url) in &feeds {
        assert_eq!(service.refresh_feed(feed, url).await, Ok(true));
    }
    assert_eq!(service.refresh_feed(&feeds[0].0, &feeds[0].1).await, Ok(false), "not due again");
    assert_eq!(hits.load(Ordering::Relaxed), 2);

    let matched = |live: &str| {
        let db = app.db.lock().unwrap();
        rusqlite::OptionalExtension::optional(db.query_row("SELECT guide_id FROM public_guide_match_v2 WHERE live_id=?1", [live], |r| r.get::<_, String>(0))).unwrap()
    };
    assert_eq!(matched("iptv:1:1").as_deref(), Some("WAGA.us"));
    assert_eq!(matched("iptv:1:4").as_deref(), Some("DiscoveryChannel.us"));
    assert_eq!(matched("iptv:1:3"), None, "event slots are not matched");
    assert_eq!(matched("iptv:1:5"), None);
    {
        let db = app.db.lock().unwrap();
        let stored: i64 = db.query_row("SELECT COUNT(*) FROM public_guide_programme_v1", [], |r| r.get(0)).unwrap();
        assert_eq!(stored, 6, "only matched channels keep programmes, inside the window");
    }

    let guide = service.guide("iptv:1:1".into()).await.unwrap();
    assert_eq!(guide["source"], "public_guide");
    assert_eq!(guide["programs"][0]["title"], "FOX 5 Atlanta Now");
    assert_eq!(guide["programs"][0]["description"], "On FOX 5 Atlanta");
    let provider = service.guide("iptv:1:2".into()).await.unwrap();
    assert_eq!((provider["source"].as_str(), provider["programs"][0]["title"].as_str()), (Some("provider_guide"), Some("Provider News")));
    assert_eq!(service.guide("iptv:1:3".into()).await.unwrap()["source"], "event_name");
    assert_eq!(service.guide("iptv:1:5".into()).await.unwrap()["programs"], json!([]));

    let (status, body) = request(&app, "member-token-1", "POST", "/api/profiles/1/live/guides",
        json!({"channel_ids": ["iptv:1:4", "iptv:1:1"], "from": now, "to": now + 3600})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["guides"][0]["programs"][0]["title"], "Discovery Channel Now");
    assert_eq!(body["guides"][1]["programs"][1]["title"], "FOX 5 Atlanta Later");
    assert_eq!((body["guides"][1]["programs"][0]["new"].as_bool(), body["guides"][1]["programs"][1]["new"].as_bool()), (Some(false), Some(true)));

    let age = |feed: &str| {
        let db = app.db.lock().unwrap();
        db.execute("UPDATE public_guide_feed_v1 SET checked_at=checked_at-?2 WHERE feed=?1", params![feed, REFRESH_SECONDS]).unwrap();
    };
    age("test/a");
    assert_eq!(service.refresh_feed("test/a", &feeds[0].1).await, Ok(false), "304 keeps the stored guide");
    age("test/a");
    mode.store(1, Ordering::Relaxed);
    assert_eq!(service.refresh_feed("test/a", &feeds[0].1).await, Err("provider_unavailable".into()));
    assert_eq!(service.guide("iptv:1:1".into()).await.unwrap()["source"], "public_guide", "last good feed kept");
    assert_eq!(hits.load(Ordering::Relaxed), 4);

    {
        let db = app.db.lock().unwrap();
        db.execute("UPDATE public_guide_feed_v1 SET failure=NULL,checked_at=?1 WHERE feed='test/a'", [now]).unwrap();
        db.execute("INSERT INTO provider_live(id,provider_id,stream_id,name) VALUES('iptv:1:6',1,'6','US| Quiet')", []).unwrap();
        db.execute("INSERT INTO provider_live(id,provider_id,stream_id,name,epg_channel_id) VALUES('iptv:1:7',1,'7','US| Later Channel','Later.us')", []).unwrap();
    }
    assert_eq!(rematch(&service, Some("provider:1")), Ok(5));
    let db = app.db.lock().unwrap();
    assert!(!due(&db, "test/a", now).unwrap(), "a matched channel without programmes needs no refetch");
    assert!(due(&db, "test/b", now).unwrap(), "a new match with programmes refetches its feed");
}

#[tokio::test]
async fn public_feeds_follow_up_to_three_redirects_to_public_hosts_only() {
    let mut app = fixture();
    app.providers.allow_test_loopback = true;
    let now = crate::util::now();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let _task = crate::test_support::spawn(async move {
        axum::serve(listener, Router::new().route("/:hop", any(move |Path(hop): Path<String>| async move {
            match hop.as_str() {
                "0" => feed(now, &[("Alpha.us", "Alpha")]).into_response(),
                "private" => (StatusCode::FOUND, [("location", "http://169.254.169.254/feed.xml")]).into_response(),
                n => {
                    let next = n.parse::<usize>().unwrap() - 1;
                    (StatusCode::FOUND, [("location", format!("/{next}"))]).into_response()
                }
            }
        }))).await.unwrap();
    });
    let service = app.providers.clone();
    assert_eq!(service.refresh_feed("test/three", &format!("{base}/3")).await, Ok(true));
    assert_eq!(service.refresh_feed("test/four", &format!("{base}/4")).await, Err("provider_redirect_rejected".into()));
    assert_eq!(service.refresh_feed("test/private", &format!("{base}/private")).await, Err("provider_private_destination".into()));
}

#[tokio::test]
async fn fast_feed_names_match_us_relays_but_not_the_providers_own_loops() {
    let app = fixture();
    {
        let db = app.db.lock().unwrap();
        db.execute_batch("INSERT INTO providers(id,name,url,username,password,enabled,enable_live,enable_movies,enable_series) VALUES(1,'Fixture','https://provider.invalid','private-user','private-password',1,1,0,0);
            INSERT INTO provider_ownership VALUES(1,1);
            INSERT INTO provider_live(id,provider_id,stream_id,name) VALUES('iptv:1:1',1,'1','US | Music Hits'),('iptv:1:2',1,'2','Music Hits'),('iptv:1:3',1,'3','24/7 | Music Hits');
            INSERT INTO public_guide_channel_v1(feed,guide_id,names,scheduled) VALUES('imjh/Fast/us','fast-1','[\"Music Hits\"]',1);").unwrap();
    }
    assert_eq!(rematch(&app.providers, None), Ok(1));
    let db = app.db.lock().unwrap();
    let matched: Vec<(String, String)> = db.prepare("SELECT live_id,guide_id FROM public_guide_match_v2").unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().collect::<rusqlite::Result<_>>().unwrap();
    assert_eq!(matched, [("iptv:1:1".to_owned(), "fast-1".to_owned())]);
}
