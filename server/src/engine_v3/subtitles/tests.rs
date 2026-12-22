use crate::{auth_integration_tests::fixture, test_support::request, *};
use axum::{
    body::{to_bytes, Body},
    http::Request,
};
use std::sync::atomic::{AtomicUsize, Ordering};
use tower::ServiceExt;

#[tokio::test]
async fn subtitle_discovery_hides_urls_content_is_session_scoped_and_configuration_revokes_it() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let subtitle_url = format!("http://{address}/private-subtitle-secret.srt");
    let mock = Router::new()
        .route(
            "/a/subtitles/movie/tt1.json",
            get(move || {
                let url = subtitle_url.clone();
                async move { axum::Json(json!({"subtitles":[{"lang":"eng","url":url}]})) }
            }),
        )
        .route(
            "/b/subtitles/movie/tt1.json",
            get(|| async { StatusCode::BAD_GATEWAY }),
        )
        .route(
            "/private-subtitle-secret.srt",
            get(|| async {
                (
                    [(
                        header::CONTENT_TYPE,
                        "application/x-subrip; charset=Windows-1252",
                    )],
                    b"1\r\n00:00:01,000 --> 00:00:03,000\r\nCaf\xe9\r\n".to_vec(),
                )
            }),
        );
    let server = crate::test_support::spawn(async move { axum::serve(listener, mock).await.unwrap() });
    let mut app = fixture();
    app.addons.allow_test_loopback = true;
    let manifest = json!({"id":"subs","name":"Subtitles","version":"1","resources":["subtitles"],"types":["movie"]});
    for path in ["a", "b"] {
        app.db.lock().unwrap().execute(
            "INSERT INTO addons(name,manifest_url,manifest,account_id) VALUES('Subtitles',?1,?2,1)",
            params![format!("http://{address}/{path}/manifest.json"), manifest.to_string()],
        ).unwrap();
    }
    crate::test_support::encrypt_fixture_sources(&app);
    let (status, found) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/subtitles/movie/tt1",
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{found}");
    assert_eq!(found["candidates"].as_array().unwrap().len(), 1);
    assert_eq!(found["providers"][0]["state"], "Ready");
    assert_eq!(found["providers"][1]["state"], "Failed");
    assert!(!found.to_string().contains("private-subtitle-secret"));
    let content = format!(
        "/api/subtitle-content/{}",
        found["candidates"][0]["id"].as_str().unwrap()
    );
    let (status, _) = request(&app, "member-token-2", "GET", &content, json!({})).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let response = router(app.clone())
        .oneshot(
            Request::builder()
                .uri(&content)
                .header(header::AUTHORIZATION, "Bearer member-token-1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/vtt; charset=utf-8"
    );
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    assert_eq!(
        std::str::from_utf8(&body).unwrap(),
        "WEBVTT\n\n00:00:01.000 --> 00:00:03.000\nCafé\n\n"
    );
    let (status, _) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/integrations",
        json!({"revision":0,"browsing_plugin":"stremio","assignments":[]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = request(&app, "member-token-1", "GET", &content, json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, disabled) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/subtitles/movie/tt1",
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(disabled["candidates"].as_array().unwrap().is_empty());
    server.abort();
}

#[tokio::test]
async fn kinds_without_subtitles_return_an_empty_snapshot() {
    let app = fixture();
    for path in ["/api/subtitles/channel/live:42", "/api/subtitles/tv/iptv-7", "/api/subtitles/anime/x"] {
        let (status, found) = request(&app, "member-token-1", "GET", path, json!({})).await;
        assert_eq!(status, StatusCode::OK, "{path} {found}");
        assert_eq!(found["candidates"], json!([]), "{path}");
        assert_eq!(found["providers"], json!([]), "{path}");
        assert_eq!(found["complete"], true, "{path}");
        assert_eq!(found["scope"]["profile_id"], "1", "{path} {found}");
    }
    let (status, _) = request(&app, "member-token-2", "GET", "/api/subtitles/channel/live:42", json!({})).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

struct FakeAddons {
    app: App,
    asked: [Arc<AtomicUsize>; 2],
    server: tokio::task::JoinHandle<()>,
}

impl FakeAddons {
    async fn start<F>(second: impl Fn(usize) -> F + Clone + Send + Sync + 'static) -> Self
    where
        F: std::future::Future<Output = axum::response::Response> + Send + 'static,
    {
        let asked = [Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0))];
        let [first_asked, second_asked] = asked.clone();
        let mock = Router::new()
            .route(
                "/a/subtitles/movie/tt1.json",
                get(move || {
                    first_asked.fetch_add(1, Ordering::SeqCst);
                    async { subtitle_in("fre") }
                }),
            )
            .route(
                "/b/subtitles/movie/tt1.json",
                get(move || second(second_asked.fetch_add(1, Ordering::SeqCst))),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = crate::test_support::spawn(async move { axum::serve(listener, mock).await.unwrap() });
        let mut app = fixture();
        app.addons.allow_test_loopback = true;
        let manifest = json!({"id":"subs","name":"Subtitles","version":"1","resources":["subtitles"],"types":["movie"]});
        for path in ["a", "b"] {
            app.db.lock().unwrap().execute(
                "INSERT INTO addons(name,manifest_url,manifest,account_id) VALUES('Subtitles',?1,?2,1)",
                params![format!("http://{address}/{path}/manifest.json"), manifest.to_string()],
            ).unwrap();
        }
        crate::test_support::encrypt_fixture_sources(&app);
        Self { app, asked, server }
    }
    async fn states(&self) -> [String; 2] {
        let (status, found) = request(&self.app, "member-token-1", "GET", "/api/subtitles/movie/tt1", json!({})).await;
        assert_eq!(status, StatusCode::OK, "{found}");
        assert_eq!(found["complete"], true);
        [0, 1].map(|index| found["providers"][index]["state"].as_str().unwrap().to_owned())
    }
    fn asked(&self) -> [usize; 2] {
        [0, 1].map(|index| self.asked[index].load(Ordering::SeqCst))
    }
}

fn subtitle_in(language: &str) -> axum::response::Response {
    axum::Json(json!({"subtitles":[{"lang":language,"url":"http://127.0.0.1/a.srt"}]})).into_response()
}

#[tokio::test]
async fn an_addon_that_failed_is_asked_again_and_one_that_answered_is_not() {
    let addons = FakeAddons::start(|asked| async move {
        if asked == 0 { StatusCode::BAD_GATEWAY.into_response() } else { subtitle_in("eng") }
    })
    .await;
    assert_eq!(addons.states().await[1], "Failed");
    tokio::time::timeout(Duration::from_secs(30), async {
        while addons.states().await != ["Ready", "Ready"] {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the failed addon is asked again");
    assert_eq!(addons.asked(), [1, 2]);
    addons.server.abort();
}

#[tokio::test]
async fn an_answer_after_the_deadline_is_there_for_the_next_request() {
    let released = Arc::new(tokio::sync::Semaphore::new(0));
    let gate = released.clone();
    let addons = FakeAddons::start(move |_| {
        let gate = gate.clone();
        async move {
            let _open = gate.acquire().await.unwrap();
            subtitle_in("eng")
        }
    })
    .await;
    assert_eq!(addons.states().await[1], "Failed");
    released.add_permits(1);
    tokio::time::timeout(Duration::from_secs(30), async {
        while addons.app.addons.fetches_in_flight() > 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the late answer arrives");
    assert_eq!(addons.states().await, ["Ready", "Ready"]);
    assert_eq!(addons.asked(), [1, 1]);
    addons.server.abort();
}

#[tokio::test]
async fn subtitle_addons_that_hang_leave_the_other_addon_requests_alone() {
    let addons = FakeAddons::start(|_| std::future::pending()).await;
    assert_eq!(addons.states().await[1], "Failed");
    assert!(addons.app.addons.fetches_in_flight() > 0);
    assert_eq!(addons.app.addons.free_requests(), 12);
    addons.server.abort();
}
