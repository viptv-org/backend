use super::*;
use crate::{auth_integration_tests::fixture, test_support::request};
use axum::{
    extract::Query,
    http::{HeaderMap, Method, StatusCode},
    response::IntoResponse,
    routing::any,
    Router,
};
use std::sync::atomic::{AtomicUsize, Ordering};

fn stamp(seconds: i64) -> String {
    chrono::DateTime::from_timestamp(seconds, 0)
        .unwrap()
        .format("%Y%m%d%H%M%S +0000")
        .to_string()
}

fn xmltv(now: i64) -> String {
    format!(
        r#"<?xml version="1.0"?><!DOCTYPE tv SYSTEM "xmltv.dtd"><tv>
        <channel id="News.us"><display-name>News</display-name></channel>
        <programme channel="News.us" start="{}" stop="{}"><title>Morning News</title><desc>Headlines</desc></programme>
        <programme channel="News.us" start="{}" stop="{}"><title>Late News</title><new/></programme>
        <programme channel="News.us" start="{}" stop="{}"><title>Too Far</title></programme>
        <programme channel="Other.us" start="{}" stop="{}"><title>Not Ours</title></programme>
        <programme channel="NEWS.US" start="{}"><title>No Stop</title></programme>
        </tv>"#,
        stamp(now - 600),
        stamp(now + 3000),
        stamp(now + 20 * 3600),
        stamp(now + 21 * 3600),
        stamp(now + 40 * 3600),
        stamp(now + 41 * 3600),
        stamp(now),
        stamp(now + 3600),
        stamp(now + 7200),
    )
}

#[test]
fn parse_keeps_known_channels_inside_the_window() {
    let now = 1_800_000_000;
    let ids = HashSet::from(["news.us".to_owned()]);
    let rows = parse(xmltv(now).as_bytes(), &ids, now).unwrap();
    let titles: Vec<&str> = rows.iter().map(|r| r.title.as_str()).collect();
    assert_eq!(titles, ["Morning News", "Late News"]);
    assert_eq!(rows[0].epg_id, "news.us");
    assert_eq!((rows[0].start, rows[0].stop), (now - 600, now + 3000));
    assert_eq!(rows[0].description.as_deref(), Some("Headlines"));
    assert_eq!((rows[0].new, rows[1].new), (false, true));
}

fn guide_with_many_channels(now: i64) -> (String, HashSet<String>) {
    let mut channels = String::new();
    let mut programmes = String::new();
    let mut ids = HashSet::new();
    for c in 0..1100 {
        let id = format!("Canal.Show{c}.Pais.cl");
        channels.push_str(&format!(r#"<channel id="{id}"><display-name>Show {c}</display-name><icon src="https://img.invalid/{c}.png"/></channel>"#));
        if c % 2 == 0 {
            ids.insert(id.to_lowercase());
        }
        for slot in -4..60 {
            let start = now + slot * 3600;
            programmes.push_str(&format!(
                r#"<programme start="{}" stop="{}" start_timestamp="{start}" stop_timestamp="{}" channel="{id}" ><title>Show &amp; Tell {slot}</title><desc>Episode</desc></programme>"#,
                stamp(start),
                stamp(start + 3600),
                start + 3600,
            ));
        }
    }
    (format!(r#"<?xml version="1.0" encoding="utf-8" ?><!DOCTYPE tv SYSTEM "xmltv.dtd"><tv generator-info-name="panel">{channels}{programmes}</tv>"#), ids)
}

#[test]
fn parse_keeps_every_tagged_channel_of_a_large_multi_day_feed() {
    let now = 1_800_000_000;
    let (feed, ids) = guide_with_many_channels(now);
    let rows = parse(feed.as_bytes(), &ids, now).unwrap();
    let channels: HashSet<&str> = rows.iter().map(|r| r.epg_id.as_str()).collect();
    assert_eq!(channels.len(), 550);
    assert!(channels.iter().all(|id| ids.contains(*id)));
    assert!(rows.iter().all(|r| r.stop >= now - PAST_SECONDS && r.start < now + AHEAD_SECONDS));
    assert_eq!(rows[0].title, "Show & Tell -3");

    let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    std::io::Write::write_all(&mut gzip, feed.as_bytes()).unwrap();
    assert_eq!(parse(&gzip.finish().unwrap(), &ids, now).unwrap(), rows);
}

#[test]
fn event_slot_names_become_a_programme_or_nothing_scheduled() {
    let now = 1_800_000_000;
    let start = chrono::DateTime::from_timestamp(now + 3600, 0).unwrap().with_timezone(&crate::provider::EVENT_ZONE);
    let name = format!("US (Sports+ 214) | NHL: A vs. B ({})", start.format("%Y-%m-%d %H:%M:%S"));
    let guide = super::super::live::event_guide("iptv:1:2", &name, now).unwrap();
    assert_eq!(guide["programs"][0]["title"], "NHL: A vs. B");
    assert_eq!(guide["programs"][0]["start"], now + 3600);
    assert_eq!(guide["programs"][0]["end"], now + 3600 + 3 * 3600);
    assert_eq!(super::super::live::event_guide("iptv:1:3", "NBA 08:", now).unwrap()["nothing_scheduled"], true);
    assert!(super::super::live::event_guide("iptv:1:1", "UK | News HD", now).is_none());
}

#[tokio::test]
async fn provider_xmltv_feeds_the_guide_with_revalidation_and_last_good_fallback() {
    let mut app = fixture();
    app.providers.allow_test_loopback = true;
    let now = crate::util::now();
    let mode = Arc::new(AtomicUsize::new(0));
    let hits = Arc::new(AtomicUsize::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (served_mode, served_hits) = (mode.clone(), hits.clone());
    let _task = crate::test_support::spawn(async move {
        axum::serve(listener, Router::new().route("/xmltv.php", any(move |method: Method, headers: HeaderMap, Query(q): Query<HashMap<String, String>>| {
            let (mode, hits) = (served_mode.clone(), served_hits.clone());
            async move {
                if method != Method::GET {
                    return StatusCode::OK.into_response();
                }
                hits.fetch_add(1, Ordering::Relaxed);
                assert_eq!((q["username"].as_str(), q["password"].as_str()), ("private-user", "private-password"));
                match mode.load(Ordering::Relaxed) {
                    0 if headers.get("if-none-match").is_some_and(|v| v == "\"v1\"") => StatusCode::NOT_MODIFIED.into_response(),
                    0 => ([("etag", "\"v1\"")], xmltv(now)).into_response(),
                    2 => ([("etag", "\"v2\"")], "<?xml version=\"1.0\"?><tv></tv>".to_owned()).into_response(),
                    _ => (StatusCode::INTERNAL_SERVER_ERROR, "private-password").into_response(),
                }
            }
        }))).await.unwrap();
    });
    let event = chrono::DateTime::from_timestamp(now + 3600, 0).unwrap().with_timezone(&crate::provider::EVENT_ZONE);
    {
        let db = app.db.lock().unwrap();
        db.execute("INSERT INTO providers(id,name,url,username,password,enabled,enable_live,enable_movies,enable_series) VALUES(1,'Fixture',?1,'private-user','private-password',1,1,0,0)", [&base]).unwrap();
        db.execute_batch("INSERT INTO provider_ownership VALUES(1,1);").unwrap();
        for (id, name, epg) in [
            ("iptv:1:1", "UK | News HD".to_owned(), Some("News.us")),
            ("iptv:1:2", format!("US (Sports+ 214) | NHL: A vs. B ({})", event.format("%Y-%m-%d %H:%M:%S")), None),
            ("iptv:1:3", "NBA 08:".to_owned(), None),
        ] {
            db.execute("INSERT INTO provider_live(id,provider_id,stream_id,name,epg_channel_id) VALUES(?1,1,?2,?3,?4)", params![id, &id[7..], name, epg]).unwrap();
        }
    }
    crate::test_support::encrypt_fixture_sources(&app);
    let service = app.providers.for_account(1);
    let provider = service.provider_for_kind(1, "live").unwrap();
    let stored = || {
        let db = app.db.lock().unwrap();
        db.query_row("SELECT COUNT(*) FROM provider_schedule_v1 WHERE provider_id=1", [], |r| r.get::<_, i64>(0)).unwrap()
    };

    assert_eq!(service.refresh_schedule(&provider).await, Ok(2));
    assert_eq!(stored(), 2);
    assert_eq!(service.refresh_schedule(&provider).await, Ok(0));
    assert_eq!(stored(), 2);
    mode.store(1, Ordering::Relaxed);
    let error = service.refresh_schedule(&provider).await.unwrap_err();
    assert_eq!(error, "provider_unavailable");
    assert!(!error.contains("private") && !error.contains(&base));
    assert_eq!(stored(), 2);
    mode.store(2, Ordering::Relaxed);
    let (empty, window) = crate::test_support::stamped(service.refresh_schedule(&provider)).await;
    assert_eq!(empty, Err("provider_guide_empty".into()));
    assert_eq!(stored(), 2, "an empty feed keeps the last good guide");
    assert_eq!(hits.load(Ordering::Relaxed), 4);
    {
        let db = app.db.lock().unwrap();
        let checked: i64 = db.query_row("SELECT checked_at FROM provider_schedule_fetch_v1 WHERE provider_id=1", [], |r| r.get(0)).unwrap();
        assert!(window.contains(&checked), "{checked} outside {window:?}");
        assert!(!due(&db, 1, checked + RETRY_SECONDS - 1).unwrap());
        assert!(due(&db, 1, checked + RETRY_SECONDS).unwrap());
    }

    let (status, guide) = request(&app, "member-token-1", "GET", "/api/iptv/guide/iptv:1:1", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{guide}");
    assert_eq!(guide["source"], "provider_guide");
    assert_eq!(guide["programs"][0]["title"], "Morning News");
    assert_eq!(guide["programs"][1]["title"], "Late News");
    assert_eq!((guide["programs"][0]["new"].as_bool(), guide["programs"][1]["new"].as_bool()), (Some(false), Some(true)));
    let (_, event_guide) = request(&app, "member-token-1", "GET", "/api/iptv/guide/iptv:1:2", Value::Null).await;
    assert_eq!(event_guide["programs"][0]["title"], "NHL: A vs. B", "{event_guide}");
    assert_eq!(event_guide["programs"][0]["start"], now + 3600);
    let (_, empty) = request(&app, "member-token-1", "GET", "/api/iptv/guide/iptv:1:3", Value::Null).await;
    assert_eq!(empty["nothing_scheduled"], true, "{empty}");
    assert_eq!(hits.load(Ordering::Relaxed), 4);
}

#[tokio::test]
async fn batched_guides_answer_each_visible_row_in_one_request() {
    let mut app = fixture();
    app.providers.allow_test_loopback = true;
    let now = crate::util::now() / 1800 * 1800;
    let event = chrono::DateTime::from_timestamp(now + 3600, 0).unwrap().with_timezone(&crate::provider::EVENT_ZONE);
    {
        let db = app.db.lock().unwrap();
        db.execute_batch("INSERT INTO providers(id,name,url,username,password,enabled,enable_live,enable_movies,enable_series) VALUES(1,'Fixture','https://provider.invalid','private-user','private-password',1,1,0,0);
            INSERT INTO provider_ownership VALUES(1,1);
            INSERT INTO providers(id,name,url,username,password,enabled,enable_live,enable_movies,enable_series) VALUES(2,'Other','https://other.invalid','u','p',1,1,0,0);
            INSERT INTO provider_ownership VALUES(2,2);").unwrap();
        for i in 0..20 {
            let epg = (i < 18).then(|| format!("Ch{i}.us"));
            let name = if i == 18 { format!("US (Sports+ 214) | NHL: A vs. B ({})", event.format("%Y-%m-%d %H:%M:%S")) } else { format!("Channel {i}") };
            db.execute("INSERT INTO provider_live(id,provider_id,stream_id,name,epg_channel_id) VALUES(?1,1,?2,?3,?4)", params![format!("iptv:1:{i}"), i.to_string(), name, epg]).unwrap();
        }
        db.execute("INSERT INTO provider_live(id,provider_id,stream_id,name) VALUES('iptv:2:1',2,'1','Hidden')", []).unwrap();
        db.execute("INSERT INTO provider_schedule_fetch_v1(provider_id,checked_at,fetched_at) VALUES(1,?1,?1)", [now]).unwrap();
        for i in 1..18 {
            for (start, stop, title) in [(now - 1800, now + 1800, "Before"), (now + 3600, now + 7200, "Inside"), (now + 9000, now + 10800, "After")] {
                db.execute("INSERT INTO provider_schedule_v1(provider_id,epg_id,start,stop,title,description) VALUES(1,?1,?2,?3,?4,NULL)", params![format!("ch{i}.us"), start, stop, title]).unwrap();
            }
        }
        db.execute("INSERT INTO provider_cache VALUES(1,'get_short_epg:19',?1,?2)", params![now + 600, json!({"epg_listings":[]}).to_string()]).unwrap();
    }
    crate::test_support::encrypt_fixture_sources(&app);
    let mut ids: Vec<String> = (0..20).map(|i| format!("iptv:1:{i}")).collect();
    ids.push("iptv:2:1".into());
    ids.push("iptv:1:1".into());
    let (status, body) = request(&app, "member-token-1", "POST", "/api/profiles/1/live/guides",
        json!({"channel_ids": ids, "from": now, "to": now + 5400})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let guides = body["guides"].as_array().unwrap();
    assert_eq!(guides.len(), 20, "hidden and repeated ids are dropped");
    assert_eq!(guides[0]["channel_id"], "iptv:1:0");
    assert_eq!(guides[0]["programs"], json!([]));
    assert_eq!(guides[0]["availability"], "TemporarilyUnavailable", "unstored ids fall back to an unreachable short EPG");
    let titles: Vec<&str> = guides[1]["programs"].as_array().unwrap().iter().map(|p| p["title"].as_str().unwrap()).collect();
    assert_eq!(titles, ["Before", "Inside"]);
    assert_eq!(guides[1]["programs"][0]["start_millis"], (now - 1800) * 1000);
    assert_eq!(guides[1]["availability"], "Available");
    assert_eq!(guides[18]["programs"][0]["title"], "NHL: A vs. B");
    assert_eq!(guides[19]["programs"], json!([]));

    let (_, later) = request(&app, "member-token-1", "POST", "/api/profiles/1/live/guides",
        json!({"channel_ids": ["iptv:1:18"], "from": now + 20 * 3600, "to": now + 22 * 3600})).await;
    assert_eq!(later["guides"][0]["programs"], json!([]));
    assert_eq!(later["guides"][0]["reason"], "No programme guide for this channel", "Nothing scheduled is only for empty event slots");

    for bad in [json!({"channel_ids": [], "from": now, "to": now + 60}),
        json!({"channel_ids": ["iptv:1:1"], "from": now, "to": now}),
        json!({"channel_ids": ["iptv:1:1"], "from": now, "to": now + 49 * 3600}),
        json!({"channel_ids": (0..61).map(|i| format!("iptv:1:{i}")).collect::<Vec<_>>(), "from": now, "to": now + 60}),
        json!({"channel_ids": "iptv:1:1"})] {
        let (status, body) = request(&app, "member-token-1", "POST", "/api/profiles/1/live/guides", bad).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }
}

#[test]
fn existing_schedule_tables_gain_the_new_flag_once() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("CREATE TABLE provider_schedule_v1(provider_id INTEGER, epg_id TEXT, start INTEGER, stop INTEGER, title TEXT, description TEXT);
        INSERT INTO provider_schedule_v1 VALUES(1,'a',1,2,'Old',NULL);").unwrap();
    ensure_new_column(&db, "provider_schedule_v1").unwrap();
    ensure_new_column(&db, "provider_schedule_v1").unwrap();
    assert!(!db.query_row("SELECT is_new FROM provider_schedule_v1", [], |r| r.get::<_, bool>(0)).unwrap());
}

#[test]
fn event_slot_clocks_are_us_eastern_wall_time() {
    let winter = chrono::DateTime::parse_from_rfc3339("2026-12-10T12:00:00Z").unwrap().timestamp();
    let guide = super::super::live::event_guide("iptv:1:2", "US (ESPN+ 1) | Hockey: A vs. B (2026-12-10 19:00:00)", winter).unwrap();
    assert_eq!(guide["programs"][0]["start"], chrono::DateTime::parse_from_rfc3339("2026-12-11T00:00:00Z").unwrap().timestamp());
    let summer = chrono::DateTime::parse_from_rfc3339("2026-07-10T12:00:00Z").unwrap().timestamp();
    let guide = super::super::live::event_guide("iptv:1:2", "US (ESPN+ 1) | Hockey: A vs. B (2026-07-10 19:00:00)", summer).unwrap();
    assert_eq!(guide["programs"][0]["start"], chrono::DateTime::parse_from_rfc3339("2026-07-10T23:00:00Z").unwrap().timestamp());
}
