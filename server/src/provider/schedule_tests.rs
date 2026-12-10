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
        <programme channel="News.us" start="{}" stop="{}"><title>Late News</title></programme>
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
}

#[test]
fn event_slot_names_become_a_programme_or_nothing_scheduled() {
    let now = 1_800_000_000;
    let start = chrono::DateTime::from_timestamp(now + 3600, 0).unwrap();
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
                    _ => (StatusCode::INTERNAL_SERVER_ERROR, "private-password").into_response(),
                }
            }
        }))).await.unwrap();
    });
    let event = chrono::DateTime::from_timestamp(now + 3600, 0).unwrap();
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
    assert_eq!(hits.load(Ordering::Relaxed), 3);
    {
        let db = app.db.lock().unwrap();
        assert!(!due(&db, 1, now).unwrap());
        assert!(due(&db, 1, now + RETRY_SECONDS).unwrap());
    }

    let (status, guide) = request(&app, "member-token-1", "GET", "/api/iptv/guide/iptv:1:1", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{guide}");
    assert_eq!(guide["source"], "provider_guide");
    assert_eq!(guide["programs"][0]["title"], "Morning News");
    assert_eq!(guide["programs"][1]["title"], "Late News");
    let (_, event_guide) = request(&app, "member-token-1", "GET", "/api/iptv/guide/iptv:1:2", Value::Null).await;
    assert_eq!(event_guide["programs"][0]["title"], "NHL: A vs. B", "{event_guide}");
    assert_eq!(event_guide["programs"][0]["start"], now + 3600);
    let (_, empty) = request(&app, "member-token-1", "GET", "/api/iptv/guide/iptv:1:3", Value::Null).await;
    assert_eq!(empty["nothing_scheduled"], true, "{empty}");
    assert_eq!(hits.load(Ordering::Relaxed), 3);
}
