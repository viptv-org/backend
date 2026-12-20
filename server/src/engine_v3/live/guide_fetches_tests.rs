use crate::{auth_integration_tests::fixture, test_support::request};
use axum::{
    extract::Query,
    http::{Method, StatusCode},
    response::IntoResponse,
    routing::any,
    Router,
};
use rusqlite::params;
use serde_json::json;
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

#[tokio::test]
async fn slow_provider_guides_answer_within_the_budget_and_fill_in_the_background() {
    let mut app = fixture();
    app.providers.allow_test_loopback = true;
    let now = crate::util::now() / 1800 * 1800;
    let hits = Arc::new(AtomicUsize::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let served_hits = hits.clone();
    let upstream = Arc::new(tokio::sync::Semaphore::new(0));
    let gate = upstream.clone();
    let _task = crate::test_support::spawn(async move {
        axum::serve(listener, Router::new().route("/player_api.php", any(move |method: Method, Query(q): Query<HashMap<String, String>>| {
            let hits = served_hits.clone();
            let held = gate.clone();
            async move {
                if method != Method::GET || q.get("action").map(String::as_str) != Some("get_short_epg") {
                    return StatusCode::OK.into_response();
                }
                hits.fetch_add(1, Ordering::SeqCst);
                let _ = held.acquire().await;
                axum::Json(json!({"epg_listings": [{
                    "id": "slow-1", "title": "U2xvdyBTaG93", "description": "",
                    "start_timestamp": (now - 600).to_string(), "stop_timestamp": (now + 3000).to_string()
                }]})).into_response()
            }
        }))).await.unwrap();
    });
    {
        let db = app.db.lock().unwrap();
        db.execute("INSERT INTO providers(id,name,url,username,password,enabled,enable_live,enable_movies,enable_series) VALUES(1,'Slow',?1,'user','secret',1,1,0,0)", [&base]).unwrap();
        db.execute_batch("INSERT INTO providers(id,name,url,username,password,enabled,enable_live,enable_movies,enable_series) VALUES(3,'Fast','https://fast.invalid','user','secret',1,1,0,0);
            INSERT INTO provider_ownership VALUES(1,1);
            INSERT INTO provider_ownership VALUES(3,1);
            INSERT INTO provider_live(id,provider_id,stream_id,name) VALUES('iptv:1:1',1,'1','Slow One');
            INSERT INTO provider_live(id,provider_id,stream_id,name,epg_channel_id) VALUES('iptv:3:1',3,'1','Fast One','Fast.us');").unwrap();
        for provider in [1, 3] {
            db.execute("INSERT INTO provider_schedule_fetch_v1(provider_id,checked_at,fetched_at) VALUES(?1,?2,?2)", params![provider, now]).unwrap();
        }
        db.execute("INSERT INTO provider_schedule_v1(provider_id,epg_id,start,stop,title,description) VALUES(3,'fast.us',?1,?2,'Fast Show',NULL)", params![now - 600, now + 3000]).unwrap();
    }
    crate::test_support::encrypt_fixture_sources(&app);
    let ask = || request(&app, "member-token-1", "POST", "/api/profiles/1/live/guides",
        json!({"channel_ids": ["iptv:1:1", "iptv:3:1"], "from": now, "to": now + 5400}));

    let started = Instant::now();
    let (status, body) = ask().await;
    let first = started.elapsed();
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(first < super::GUIDE_BUDGET + Duration::from_millis(800), "answered after {first:?}");
    assert_eq!(body["guides"][0]["channel_id"], "iptv:1:1");
    assert_eq!(body["guides"][0]["availability"], "TemporarilyUnavailable", "{body}");
    assert_eq!(body["guides"][1]["availability"], "Available", "{body}");
    assert_eq!(body["guides"][1]["programs"][0]["title"], "Fast Show");

    let (_, joined) = ask().await;
    assert_eq!(joined["guides"][1]["availability"], "Available");
    assert_eq!(hits.load(Ordering::SeqCst), 1, "a repeat request joins the running fetch");

    upstream.close();
    let body = crate::test_support::eventually("the slow guide fills in the background", async || {
        let (status, body) = ask().await;
        assert_eq!(status, StatusCode::OK, "{body}");
        (body["guides"][0]["availability"] == "Available").then_some(body)
    })
    .await;
    assert_eq!(body["guides"][0]["programs"][0]["title"], "Slow Show");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}
