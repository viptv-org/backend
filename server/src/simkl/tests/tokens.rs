use super::*;

pub(super) fn expired(app: &App) {
    let value = json!({"access_token":"expired-access","refresh_token":"refresh-private","scope":"media:read media:write","expires_at":1});
    let sealed = app
        .secret_vault
        .as_ref()
        .unwrap()
        .seal(1, "simkl", "1", value.to_string().as_bytes())
        .unwrap();
    app.db
        .lock()
        .unwrap()
        .execute(
            "UPDATE simkl_links SET credential=?1 WHERE profile_id=1",
            [sealed],
        )
        .unwrap();
}

#[tokio::test]
async fn expired_profile_token_refresh_is_coalesced_sealed_and_preserves_link_revision() {
    let (mut app, initial, _) = server().await;
    link(&app).await;
    initial.abort();
    expired(&app);
    let count = Arc::new(AtomicUsize::new(0));
    let called = count.clone();
    let routes=axum::Router::new().route("/oauth2/token",post(move|axum::Form(body):axum::Form<HashMap<String,String>>|{let called=called.clone();async move{
        assert_eq!(body["grant_type"],"refresh_token");assert_eq!(body["refresh_token"],"refresh-private");called.fetch_add(1,Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(20)).await;
        axum::Json(json!({"access_token":"fresh-access","refresh_token":"fresh-refresh","token_type":"Bearer","expires_in":604800,"scope":"media:read media:write"}))
    }})).route("/movies/10",get(|headers:axum::http::HeaderMap|async move{
        if headers.get(header::AUTHORIZATION).and_then(|v|v.to_str().ok())!=Some("Bearer fresh-access"){return StatusCode::UNAUTHORIZED.into_response();}
        axum::Json(json!({"title":"Movie","ids":{"simkl":10}})).into_response()
    })).route("/sync/history",post(|headers:axum::http::HeaderMap|async move{
        if headers.get(header::AUTHORIZATION).and_then(|v|v.to_str().ok())!=Some("Bearer fresh-access"){return StatusCode::UNAUTHORIZED.into_response();}
        axum::Json(json!({"added":{"movies":1}})).into_response()
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = crate::test_support::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    app.simkl = Arc::new(Service::fixture(&format!("http://{address}")));
    let revision: i64 = app
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT revision FROM simkl_links WHERE profile_id=1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let requests = (0..6).map(|_| {
        request(
            &app,
            "member-token-1",
            "POST",
            "/api/profiles/1/simkl/watched",
            json!({"category":"movie","id":10,"season":null,"episode":null}),
        )
    });
    for (status, _) in futures::future::join_all(requests).await {
        assert_eq!(status, StatusCode::OK);
    }
    assert_eq!(count.load(Ordering::SeqCst), 1);
    let (current, sealed): (i64, String) = app
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT revision,credential FROM simkl_links WHERE profile_id=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(revision, current);
    assert!(!sealed.contains("fresh-access"));
    assert!(!sealed.contains("fresh-refresh"));
    let clear = app
        .secret_vault
        .as_ref()
        .unwrap()
        .open(1, "simkl", "1", &sealed)
        .unwrap();
    let stored: Value = serde_json::from_slice(clear.expose()).unwrap();
    assert_eq!(stored["refresh_token"], "fresh-refresh");
    assert!(stored["expires_at"].as_i64().unwrap() > util::now());
    task.abort();
}

#[tokio::test]
async fn wrong_oauth_issuer_does_not_consume_valid_state_or_exchange_code() {
    let (app, task, _) = server().await;
    let state = start(&app).await;
    assert!(callback(
        State(app.clone()),
        Query(crate::simkl::oauth::Callback {
            state: state.clone(),
            code: Some("fixture-code".into()),
            error: None,
            iss: Some("https://simkl.com.attacker.invalid".into())
        })
    )
    .await
    .is_err());
    assert!(callback(
        State(app),
        Query(crate::simkl::oauth::Callback {
            state,
            code: Some("fixture-code".into()),
            error: None,
            iss: Some("https://simkl.com".into())
        })
    )
    .await
    .is_ok());
    task.abort();
}

#[tokio::test]
async fn cancelled_refresh_caller_still_seals_the_replacement_and_never_replays() {
    let (mut app, initial, _) = server().await;
    link(&app).await;
    initial.abort();
    expired(&app);
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Semaphore::new(0));
    let reads = Arc::new(AtomicUsize::new(0));
    let routes=Router::new().route("/oauth2/token",post({let started=started.clone();let release=release.clone();let reads=reads.clone();move|axum::Form(body):axum::Form<HashMap<String,String>>|{let started=started.clone();let release=release.clone();let reads=reads.clone();async move{
        assert_eq!(body["refresh_token"],"refresh-private");assert_eq!(reads.fetch_add(1,Ordering::SeqCst),0,"A consumed token must never be replayed");started.notify_one();let _permit=release.acquire().await.unwrap();
        axum::Json(json!({"access_token":"fresh-access","refresh_token":"fresh-refresh","token_type":"Bearer","expires_in":604800,"scope":"media:read media:write"}))
    }}})).route("/movies/10",get(||async{axum::Json(json!({"title":"Movie","ids":{"simkl":10}}))}))
        .route("/sync/history",post(||async{axum::Json(json!({"added":{"movies":1}}))}));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = crate::test_support::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    app.simkl = Arc::new(Service::fixture(&format!("http://{address}")));
    let pending = crate::test_support::spawn({
        let app = app.clone();
        async move {
            request(
                &app,
                "member-token-1",
                "POST",
                "/api/profiles/1/simkl/watched",
                json!({"category":"movie","id":10,"season":null,"episode":null}),
            )
            .await
        }
    });
    tokio::time::timeout(Duration::from_secs(2), started.notified())
        .await
        .unwrap();
    pending.abort();
    assert!(pending.await.unwrap_err().is_cancelled());
    release.add_permits(1);
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let sealed: String = app
                .db
                .lock()
                .unwrap()
                .query_row(
                    "SELECT credential FROM simkl_links WHERE profile_id=1",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            let clear = app
                .secret_vault
                .as_ref()
                .unwrap()
                .open(1, "simkl", "1", &sealed)
                .unwrap();
            let token: Value = serde_json::from_slice(clear.expose()).unwrap();
            if token["refresh_token"] == "fresh-refresh" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let (status, _) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/profiles/1/simkl/watched",
        json!({"category":"movie","id":10,"season":null,"episode":null}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    task.abort();
}
