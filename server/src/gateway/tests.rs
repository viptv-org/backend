use super::*;
use crate::{auth_integration_tests::fixture, secret_store::Vault, test_support::request, App};
use axum::{
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

struct Peer {
    task: tokio::task::JoinHandle<()>,
    calls: Arc<AtomicUsize>,
    mode: Arc<AtomicUsize>,
    hold: Arc<tokio::sync::Notify>,
}
impl Drop for Peer {
    fn drop(&mut self) {
        self.task.abort();
    }
}
fn key() -> String {
    format!("pgk_{}", "a".repeat(64))
}
fn vault(byte: u8) -> Vault {
    Vault::from_json(
        &json!({"active":"test","keys":{"test":STANDARD.encode([byte;32])}}).to_string(),
    )
    .unwrap()
}
fn registration() -> Value {
    json!({"name":"Private gateway","endpoint":"https://gateway.example.test/","namespace":"fixture","priority":10,"integration_key":key()})
}

#[tokio::test]
async fn gateway_http_and_async_failures_share_only_allowlisted_classifications() {
    let cases = [
        (429, "source_connection_limit", "provider_connection_limit"),
        (403, "source_connection_limit", "provider_connection_limit"),
        (502, "source_preparation_failed", "source_unavailable"),
        (502, "source_unavailable", "source_unavailable"),
        (422, "unsupported_output", "delivery_unsupported"),
        (422, "unsupported_media", "delivery_unsupported"),
        (503, "input_cleanup_pending", "gateway_cleanup_pending"),
        (429, "viewer_capacity", "gateway_capacity"),
        (504, "startup_timeout", "gateway_startup_timeout"),
        (502, "processing_failed", "gateway_processing_failed"),
    ];
    for (status, code, expected) in cases {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = client::Client::fixture(
            format!("http://{}/", listener.local_addr().unwrap())
                .parse()
                .unwrap(),
        );
        let routes = Router::new().route("/v1/sessions", axum::routing::post(move || async move {
            (StatusCode::from_u16(status).unwrap(), Json(json!({"error":{"code":code,"message":"https://provider.invalid/private-password"}})))
        }));
        let task = crate::test_support::spawn(async move {
            axum::serve(listener, routes).await.unwrap();
        });
        let failure = client
            .request(
                "https://gateway.example.test/",
                key().as_bytes(),
                reqwest::Method::POST,
                "v1/sessions",
                None,
                None,
                std::time::Duration::from_secs(3),
            )
            .await
            .unwrap_err();
        assert_eq!(failure, expected);
        let session = protocol::Session::parse(json!({"id":"viewer","status":"failed","expires_at":0,"error_code":code,"error":"https://provider.invalid/private-password"})).unwrap();
        assert_eq!(session.failure(), expected);
        task.abort();
    }
    for (status, expected) in [
        (403, "gateway_scope_missing"),
        (429, "gateway_capacity"),
        (400, "invalid_playback_request"),
        (409, "playback_starting"),
        (410, "playback_expired"),
        (422, "delivery_unsupported"),
        (503, "gateway_unavailable"),
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = client::Client::fixture(
            format!("http://{}/", listener.local_addr().unwrap())
                .parse()
                .unwrap(),
        );
        let routes = Router::new().route("/v1/sessions", axum::routing::post(move || async move {
            (StatusCode::from_u16(status).unwrap(), Json(json!({"error":{"code":"untrusted-private-password","message":"connection limit reached"}})))
        }));
        let task = crate::test_support::spawn(async move {
            axum::serve(listener, routes).await.unwrap();
        });
        assert_eq!(
            client
                .request(
                    "https://gateway.example.test/",
                    key().as_bytes(),
                    reqwest::Method::POST,
                    "v1/sessions",
                    None,
                    None,
                    std::time::Duration::from_secs(3)
                )
                .await
                .unwrap_err(),
            expected
        );
        task.abort();
    }
    let session = protocol::Session::parse(json!({"id":"viewer","status":"failed","expires_at":0,"error_code":"untrusted-private-password","error":"connection limit reached"})).unwrap();
    assert_eq!(session.failure(), "gateway_processing_failed");
}
#[test]
fn every_gateway_control_failure_code_keeps_its_own_human_classification() {
    let unclassified = crate::account_api::details("unclassified_gateway_answer");
    assert_eq!(
        unclassified.1,
        "IPTV data is temporarily unavailable. Try again."
    );
    assert_eq!(protocol::failure_code(None), None);
    assert_eq!(protocol::failure_code(Some("unclassified_gateway_answer")), None);
    let cases = [
        ("unauthorized", "gateway_key_rejected", StatusCode::UNPROCESSABLE_ENTITY),
        ("forbidden", "gateway_scope_missing", StatusCode::UNPROCESSABLE_ENTITY),
        ("not_ready", "gateway_not_ready", StatusCode::BAD_GATEWAY),
        ("credential_store_unavailable", "gateway_unavailable", StatusCode::BAD_GATEWAY),
        ("session_store_unavailable", "gateway_unavailable", StatusCode::BAD_GATEWAY),
        ("media_storage_unavailable", "gateway_unavailable", StatusCode::BAD_GATEWAY),
        ("torrent_cache_unavailable", "gateway_unavailable", StatusCode::BAD_GATEWAY),
        ("clock_unavailable", "gateway_unavailable", StatusCode::BAD_GATEWAY),
        ("invalid_request", "invalid_playback_request", StatusCode::BAD_REQUEST),
        ("invalid_input", "invalid_playback_request", StatusCode::BAD_REQUEST),
        ("invalid_headers", "invalid_playback_request", StatusCode::BAD_REQUEST),
        ("invalid_output", "invalid_playback_request", StatusCode::BAD_REQUEST),
        ("invalid_position", "invalid_playback_request", StatusCode::BAD_REQUEST),
        ("invalid_idempotency_key", "invalid_playback_request", StatusCode::BAD_REQUEST),
        ("invalid_torrent_configuration", "invalid_playback_request", StatusCode::BAD_REQUEST),
        ("request_too_large", "invalid_playback_request", StatusCode::BAD_REQUEST),
        ("method_not_allowed", "gateway_protocol_invalid", StatusCode::UNPROCESSABLE_ENTITY),
        ("not_found", "gateway_protocol_invalid", StatusCode::UNPROCESSABLE_ENTITY),
        ("session_not_found", "playback_expired", StatusCode::GONE),
        ("session_expired", "playback_expired", StatusCode::GONE),
        ("media_unauthorized", "playback_expired", StatusCode::GONE),
        ("media_unavailable", "playback_expired", StatusCode::GONE),
        ("media_not_found", "playback_expired", StatusCode::GONE),
        ("source_preparation_cancelled", "playback_expired", StatusCode::GONE),
        ("session_not_ready", "playback_starting", StatusCode::SERVICE_UNAVAILABLE),
        ("input_cleanup_pending", "gateway_cleanup_pending", StatusCode::CONFLICT),
        ("viewer_capacity", "gateway_capacity", StatusCode::SERVICE_UNAVAILABLE),
        ("input_capacity", "gateway_capacity", StatusCode::SERVICE_UNAVAILABLE),
        ("output_capacity", "gateway_capacity", StatusCode::SERVICE_UNAVAILABLE),
        ("session_capacity", "gateway_capacity", StatusCode::SERVICE_UNAVAILABLE),
        ("torrent_cache_capacity", "gateway_capacity", StatusCode::SERVICE_UNAVAILABLE),
        ("encoder_capacity", "gateway_encoder_capacity", StatusCode::SERVICE_UNAVAILABLE),
        ("source_connection_limit", "provider_connection_limit", StatusCode::TOO_MANY_REQUESTS),
        ("source_preparation_failed", "source_unavailable", StatusCode::BAD_GATEWAY),
        ("source_unavailable", "source_unavailable", StatusCode::BAD_GATEWAY),
        ("egress_unavailable", "source_unavailable", StatusCode::BAD_GATEWAY),
        ("unsupported_output", "delivery_unsupported", StatusCode::NOT_ACCEPTABLE),
        ("unsupported_media", "delivery_unsupported", StatusCode::NOT_ACCEPTABLE),
        ("startup_timeout", "gateway_startup_timeout", StatusCode::GATEWAY_TIMEOUT),
        ("torrent_no_peers", "native_no_peers", StatusCode::GATEWAY_TIMEOUT),
        ("torrent_metadata_timeout", "native_metadata_timeout", StatusCode::GATEWAY_TIMEOUT),
        ("torrent_archive_timeout", "native_archive_timeout", StatusCode::GATEWAY_TIMEOUT),
        ("torrent_buffering_timeout", "native_buffering_timeout", StatusCode::GATEWAY_TIMEOUT),
        ("compressed_archive_unsupported", "native_archive_compressed", StatusCode::NOT_ACCEPTABLE),
        ("encrypted_archive_unsupported", "native_archive_encrypted", StatusCode::NOT_ACCEPTABLE),
        ("archive_volume_missing", "native_archive_missing", StatusCode::NOT_ACCEPTABLE),
        ("archive_metadata_invalid", "native_archive_invalid", StatusCode::NOT_ACCEPTABLE),
        ("processing_failed", "gateway_processing_failed", StatusCode::BAD_GATEWAY),
        ("idempotency_conflict", "playback_conflict", StatusCode::CONFLICT),
        ("invalid_caption", "caption_invalid", StatusCode::BAD_REQUEST),
        ("caption_capacity", "caption_capacity", StatusCode::TOO_MANY_REQUESTS),
        ("torrent_worker_unavailable", "gateway_worker_unavailable", StatusCode::SERVICE_UNAVAILABLE),
        ("torrent_worker_unsettled", "gateway_worker_unavailable", StatusCode::SERVICE_UNAVAILABLE),
    ];
    for (gateway_code, code, status) in cases {
        assert_eq!(protocol::failure_code(Some(gateway_code)), Some(code), "{gateway_code}");
        let (actual, message) = crate::account_api::details(code);
        assert_eq!(actual, status, "{gateway_code} -> {code}");
        assert_ne!(message, unclassified.1, "{gateway_code} -> {code}");
    }
}
#[test]
fn every_documented_session_status_is_accepted_and_only_prepared_and_starting_await_delivery() {
    let status = |status: &str| {
        protocol::Session::parse(json!({"id":"viewer","status":status,"expires_at":60})).unwrap()
    };
    for prepared in ["prepared", "starting"] {
        assert!(status(prepared).awaiting_delivery(), "{prepared}");
    }
    for terminal in ["ready", "failed", "released", "expired"] {
        assert!(!status(terminal).awaiting_delivery(), "{terminal}");
    }
    assert!(protocol::Session::parse(json!({"id":"viewer","status":"deferred","expires_at":60})).is_err());
}
async fn setup() -> (App, Peer) {
    let mut app = fixture();
    app.secret_vault = Some(Arc::new(vault(7)));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    app.gateway_client = client::Client::fixture(
        format!("http://{}/", listener.local_addr().unwrap())
            .parse()
            .unwrap(),
    );
    let calls = Arc::new(AtomicUsize::new(0));
    let mode = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let behavior = mode.clone();
    let hold = Arc::new(tokio::sync::Notify::new());
    let waiting = hold.clone();
    let routes=Router::new().route("/v1/capabilities",axum::routing::get(move|headers:HeaderMap|{
        let count=count.clone();let behavior=behavior.clone();let waiting=waiting.clone();async move {
            count.fetch_add(1,Ordering::SeqCst);
            assert_eq!(headers.get("authorization").unwrap().to_str().unwrap(),format!("Bearer {}",key()));
            let mode = behavior.load(Ordering::SeqCst);
            if mode == 7 { waiting.notified().await; }
            match mode {
                1=>StatusCode::UNAUTHORIZED.into_response(),
                2=>(StatusCode::FOUND,[("location","/must-not-follow")]).into_response(),
                3=>(StatusCode::OK,"x".repeat(65537)).into_response(),
                8=>(StatusCode::BAD_GATEWAY,"error code: 502").into_response(),
                9=>(StatusCode::OK,"not a gateway response").into_response(),
                mode=>Json(json!({"version":1,"ready":mode!=5,"protocols":["hls","progressive"],"namespaces":["fixture"],"scopes":if mode==4 {vec!["capabilities"]}else{vec!["capabilities","create","read","renew","release"]},"available":if matches!(mode,6|7) {Some(json!({"inputs":0,"outputs":2,"viewers":3}))}else{None}})).into_response(),
            }
        }
    })).route("/must-not-follow",axum::routing::get(||async{panic!("redirect must not be followed"); #[allow(unreachable_code)] StatusCode::OK}));
    let task = crate::test_support::spawn(async move {
        axum::serve(listener, routes).await.unwrap();
    });
    (
        app,
        Peer {
            task,
            calls,
            mode,
            hold,
        },
    )
}

#[tokio::test]
async fn grant_recipient_pages_require_operator_and_own_registration() {
    let (app, _peer) = setup().await;
    let (_, added) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/gateways",
        registration(),
    )
    .await;
    let id = added["id"].as_str().unwrap();
    let root = format!("/api/gateways/{id}/grants");
    let (status, error) = request(&app, "member-token-2", "GET", &root, Value::Null).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(error["error_code"], "gateway_not_found");
    {
        let db = app.db.lock().unwrap();
        for account in 3..=253 {
            db.execute("INSERT INTO auth_accounts(id,username,password_hash,role,recovery_hash,created_at) VALUES(?1,?2,'unused','member','unused',0)", rusqlite::params![account,format!("recipient{account}")]).unwrap();
            db.execute(
                "INSERT INTO playback_gateway_grants VALUES(?1,?2)",
                rusqlite::params![id, account],
            )
            .unwrap();
        }
    }
    let (status, first) = request(&app, "member-token-1", "GET", &root, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["items"].as_array().unwrap().len(), 50);
    assert_eq!(first["items"][0], json!({"account_id":3,"enabled":true}));
    let cursor = first["next_cursor"].as_str().unwrap();
    let (_, second) = request(
        &app,
        "member-token-1",
        "GET",
        &format!("{root}?limit=200&cursor={cursor}"),
        Value::Null,
    )
    .await;
    assert_eq!(second["items"].as_array().unwrap().len(), 200);
    assert_eq!(second["items"][0]["account_id"], 53);
    let (_, terminal) = request(
        &app,
        "member-token-1",
        "GET",
        &format!(
            "{root}?limit=200&cursor={}",
            second["next_cursor"].as_str().unwrap()
        ),
        Value::Null,
    )
    .await;
    assert_eq!(
        terminal["items"],
        json!([{"account_id":253,"enabled":true}])
    );
    assert!(terminal["next_cursor"].is_null());
    assert!(!first.to_string().contains(&key()));
    for suffix in ["?limit=201", "?limit=0", "?limit=private-sentinel"] {
        let (status, error) = request(
            &app,
            "member-token-1",
            "GET",
            &format!("{root}{suffix}"),
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(error["error_code"], "invalid_catalog_query");
    }
    let mut other = registration();
    other["namespace"] = json!("other");
    let other: registry::Registration = serde_json::from_value(other).unwrap();
    let other = registry::register(
        &app.db.lock().unwrap(),
        app.secret_vault.as_ref().unwrap(),
        1,
        other,
    )
    .unwrap();
    let (status, error) = request(
        &app,
        "member-token-1",
        "GET",
        &format!("/api/gateways/{}/grants?cursor={cursor}", other.id),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["error_code"], "invalid_cursor");
    request(
        &app,
        "member-token-1",
        "PUT",
        &root,
        json!({"account_id":2,"enabled":true}),
    )
    .await;
    assert_eq!(
        request(&app, "member-token-2", "GET", &root, Value::Null)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    app.db.lock().unwrap().execute_batch("UPDATE auth_accounts SET role='member' WHERE id=1; UPDATE auth_accounts SET role='owner' WHERE id=2;").unwrap();
    let (status, error) = request(&app, "member-token-2", "GET", &root, Value::Null).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(error["error_code"], "gateway_not_found");
    app.db.lock().unwrap().execute_batch("UPDATE auth_accounts SET role='member' WHERE id=2; UPDATE auth_accounts SET role='owner' WHERE id=1; INSERT INTO kids_profiles(profile_id,enabled) VALUES(1,1);").unwrap();
    let (status, error) = request(&app, "member-token-1", "GET", &root, Value::Null).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(error["error_code"], "parent_required");
    app.db
        .lock()
        .unwrap()
        .execute_batch(
            "DELETE FROM kids_profiles; UPDATE auth_sessions SET kind='device' WHERE account_id=1;",
        )
        .unwrap();
    let (status, data) = request(&app, "member-token-1", "GET", &root, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{data}");
}

fn third_account(app: &App) -> &'static str {
    let token = "member-token-3";
    let db = app.db.lock().unwrap();
    db.execute("INSERT INTO auth_accounts(id,username,password_hash,role,recovery_hash,created_at) VALUES(3,'member3','unused','member','unused',0)", []).unwrap();
    db.execute("INSERT INTO auth_sessions(id,account_id,access_hash,refresh_hash,csrf_hash,kind,device_name,access_expires,refresh_expires,created_at) VALUES('s3',3,?1,'refresh3','unused','browser','test',?2,?2,0)", rusqlite::params![crate::auth::hash(token), crate::util::now() + 3600]).unwrap();
    token
}
async fn listed(app: &App, token: &str) -> Vec<Value> {
    let (status, body) = request(app, token, "GET", "/api/gateways", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.to_string().contains(&key()));
    body["items"].as_array().unwrap().clone()
}

#[tokio::test]
async fn a_member_manages_only_its_own_gateways_and_cannot_share_them_with_all_accounts() {
    let (app, peer) = setup().await;
    let mut shared = registration();
    shared["share_with_all_accounts"] = json!(true);
    let (status, error) = request(&app, "member-token-2", "POST", "/api/gateways", shared).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{error}");
    assert_eq!(error["error_code"], "owner_required");
    assert_eq!(peer.calls.load(Ordering::SeqCst), 0);
    assert!(listed(&app, "member-token-2").await.is_empty());
    let mut private = registration();
    private["share_with_all_accounts"] = json!(false);
    let (status, own) = request(&app, "member-token-2", "POST", "/api/gateways", private).await;
    assert_eq!(status, StatusCode::OK, "{own}");
    assert_eq!(own["can_manage"], true);
    assert_eq!(own["share_with_all_accounts"], false);
    let id = own["id"].as_str().unwrap().to_owned();
    let path = format!("/api/gateways/{id}");
    let grants = format!("{path}/grants");
    for body in [json!({"share_with_all_accounts":true}), json!({"enabled":false,"share_with_all_accounts":true})] {
        let (status, error) = request(&app, "member-token-2", "PATCH", &path, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{error}");
        assert_eq!(error["error_code"], "owner_required");
    }
    let mut replacement = registration();
    replacement["name"] = json!("Renamed");
    replacement["share_with_all_accounts"] = json!(true);
    let (status, error) = request(&app, "member-token-2", "PUT", &path, replacement.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{error}");
    assert_eq!(error["error_code"], "owner_required");
    assert_eq!(listed(&app, "member-token-2").await[0]["name"], "Private gateway");
    assert_eq!(listed(&app, "member-token-2").await[0]["enabled"], true);
    replacement.as_object_mut().unwrap().remove("share_with_all_accounts");
    let third = third_account(&app);
    for (method, url, body) in [
        ("PATCH", path.as_str(), json!({"enabled":false,"share_with_all_accounts":false})),
        ("PATCH", path.as_str(), json!({"enabled":true})),
        ("PUT", path.as_str(), replacement.clone()),
        ("PUT", grants.as_str(), json!({"account_id":3,"enabled":true})),
        ("GET", grants.as_str(), Value::Null),
    ] {
        let (status, reply) = request(&app, "member-token-2", method, url, body).await;
        assert_eq!(status, StatusCode::OK, "{method} {url}: {reply}");
    }
    assert_eq!(listed(&app, "member-token-2").await[0]["name"], "Renamed");
    for (method, url, body) in [
        ("PATCH", path.as_str(), json!({"enabled":false})),
        ("PATCH", path.as_str(), json!({"share_with_all_accounts":true})),
        ("PUT", path.as_str(), registration()),
        ("DELETE", path.as_str(), Value::Null),
        ("GET", grants.as_str(), Value::Null),
        ("PUT", grants.as_str(), json!({"account_id":1,"enabled":true})),
        ("POST", &format!("{path}/check"), Value::Null),
    ] {
        let (status, error) = request(&app, "member-token-1", method, url, body).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "owner {method} {url}: {error}");
        assert_eq!(error["error_code"], "gateway_not_found", "owner {method} {url}");
    }
    assert!(listed(&app, "member-token-1").await.is_empty());
    let granted = listed(&app, third).await;
    assert_eq!(granted.len(), 1);
    assert_eq!(granted[0]["can_manage"], false);
    assert_eq!(granted[0]["enabled"], true);
    let (status, error) = request(&app, third, "PATCH", &path, json!({"share_with_all_accounts":false})).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{error}");
    assert_eq!(request(&app, "member-token-2", "DELETE", &path, Value::Null).await.0, StatusCode::OK);
    let (status, error) = request(&app, "member-token-2", "DELETE", &path, Value::Null).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(error["error_code"], "gateway_not_found");
    assert!(listed(&app, third).await.is_empty());
}

#[tokio::test]
async fn the_owners_shared_gateway_reaches_every_account_until_sharing_stops() {
    let (app, peer) = setup().await;
    let (_, added) = request(&app, "member-token-1", "POST", "/api/gateways", registration()).await;
    assert_eq!(added["share_with_all_accounts"], false);
    let id = added["id"].as_str().unwrap().to_owned();
    let path = format!("/api/gateways/{id}");
    let check = format!("{path}/check");
    assert!(listed(&app, "member-token-2").await.is_empty());
    let (status, error) = request(&app, "member-token-2", "POST", &check, Value::Null).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(error["error_code"], "gateway_not_found");
    let (status, reply) = request(&app, "member-token-1", "PATCH", &path, json!({"share_with_all_accounts":true})).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let owner = listed(&app, "member-token-1").await;
    assert_eq!(owner[0]["share_with_all_accounts"], true);
    assert_eq!(owner[0]["can_manage"], true);
    let third = third_account(&app);
    for token in ["member-token-2", third] {
        let rows = listed(&app, token).await;
        assert_eq!(rows.len(), 1, "{token}");
        assert_eq!(rows[0]["id"], id.as_str());
        assert_eq!(rows[0]["can_manage"], false);
        assert_eq!(rows[0]["share_with_all_accounts"], true);
        let (status, reply) = request(&app, token, "POST", &check, Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{token} {reply}");
        for (method, url, body) in [
            ("PATCH", path.as_str(), json!({"enabled":false})),
            ("PUT", path.as_str(), registration()),
            ("DELETE", path.as_str(), Value::Null),
            ("GET", &format!("{path}/grants"), Value::Null),
            ("PUT", &format!("{path}/grants"), json!({"account_id":2,"enabled":true})),
        ] {
            let (status, error) = request(&app, token, method, url, body).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{token} {method} {url}: {error}");
            assert_eq!(error["error_code"], "gateway_not_found");
        }
    }
    let mut renamed = registration();
    renamed["name"] = json!("Household gateway");
    let (status, reply) = request(&app, "member-token-1", "PUT", &path, renamed).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["share_with_all_accounts"], true, "PUT without the field keeps sharing");
    let (status, reply) = request(&app, "member-token-1", "PUT", &format!("{path}/grants"), json!({"account_id":2,"enabled":true})).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let (status, grants) = request(&app, "member-token-1", "GET", &format!("{path}/grants"), Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(grants["items"], json!([{"account_id":2,"enabled":true}]));
    app.db.lock().unwrap().execute("UPDATE auth_accounts SET role='member' WHERE id=1", []).unwrap();
    assert!(listed(&app, third).await.is_empty(), "sharing needs a registrant who is the server owner");
    app.db.lock().unwrap().execute("UPDATE auth_accounts SET role='owner' WHERE id=1", []).unwrap();
    assert_eq!(listed(&app, third).await.len(), 1);
    let (status, reply) = request(&app, "member-token-1", "PATCH", &path, json!({"share_with_all_accounts":false})).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert!(listed(&app, third).await.is_empty());
    let (status, error) = request(&app, third, "POST", &check, Value::Null).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(error["error_code"], "gateway_not_found");
    let granted = listed(&app, "member-token-2").await;
    assert_eq!(granted.len(), 1, "turning sharing off keeps grants");
    assert_eq!(granted[0]["share_with_all_accounts"], false);
    drop(peer);
}

#[tokio::test]
async fn ingress_text_error_is_transport_failure_not_invalid_gateway_protocol() {
    let (app, peer) = setup().await;
    peer.mode.store(8, Ordering::SeqCst);
    let outcome = app
        .gateway_client
        .capabilities(
            "https://gateway.fixture.invalid",
            key().as_bytes(),
            "fixture",
        )
        .await;
    assert_eq!(outcome.err(), Some("gateway_unavailable"));
    peer.mode.store(9, Ordering::SeqCst);
    let outcome = app
        .gateway_client
        .capabilities(
            "https://gateway.fixture.invalid",
            key().as_bytes(),
            "fixture",
        )
        .await;
    assert_eq!(outcome.err(), Some("gateway_protocol_invalid"));
}

#[tokio::test]
async fn saved_gateway_checks_expose_scoped_capacity_and_revalidate_revoked_grants() {
    let (app, peer) = setup().await;
    let (_, added) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/gateways",
        registration(),
    )
    .await;
    let id = added["id"].as_str().unwrap();
    let path = format!("/api/gateways/{id}/check");
    let (status, absent) = request(&app, "member-token-1", "POST", &path, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(absent, json!({"ready":true,"version":1,"available":null}));
    peer.mode.store(6, Ordering::SeqCst);
    let (status, checked) = request(&app, "member-token-1", "POST", &path, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        checked,
        json!({"ready":true,"version":1,"available":{"inputs":0,"outputs":2,"viewers":3}})
    );
    app.db
        .lock()
        .unwrap()
        .execute("UPDATE auth_accounts SET role='owner' WHERE id=1", [])
        .unwrap();
    request(
        &app,
        "member-token-1",
        "PUT",
        &format!("/api/gateways/{id}/grants"),
        json!({"account_id":2,"enabled":true}),
    )
    .await;
    let (status, checked) = request(&app, "member-token-2", "POST", &path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{checked}");
    assert_eq!(checked, json!({"ready":true,"version":1,"available":{"inputs":0,"outputs":2,"viewers":3}}));
    peer.mode.store(7, Ordering::SeqCst);
    request(
        &app,
        "member-token-1",
        "PUT",
        &format!("/api/gateways/{id}/grants"),
        json!({"account_id":2,"enabled":false}),
    )
    .await;
    let (_, granted) = request(&app, "member-token-2", "GET", "/api/gateways", Value::Null).await;
    assert!(granted["items"].as_array().unwrap().is_empty());
    let (_, grants) = request(
        &app,
        "member-token-1",
        "GET",
        &format!("/api/gateways/{id}/grants"),
        Value::Null,
    )
    .await;
    assert_eq!(grants["items"], json!([]));
    app.db
        .lock()
        .unwrap()
        .execute(
            "UPDATE auth_sessions SET kind='device' WHERE account_id=1",
            [],
        )
        .unwrap();
    let (_, reply) = request(&app, "member-token-1", "POST", &path, Value::Null).await;
    assert_ne!(reply["error_code"], "account_session_required", "{reply}");
}

#[tokio::test]
async fn gateway_keys_are_encrypted_and_family_gateway_has_no_implicit_public_grant() {
    let (app, peer) = setup().await;
    let (status, added) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/gateways",
        registration(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{added}");
    let id = added["id"].as_str().unwrap();
    assert!(!added.to_string().contains(&key()) && added.get("secret").is_none());
    let envelope: String = app
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT secret FROM playback_gateways WHERE id=?1",
            [id],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!envelope.contains(&key()));
    assert!(app
        .secret_vault
        .as_ref()
        .unwrap()
        .open(2, "gateway_key", id, &envelope)
        .is_err());
    let (_, other) = request(
        &app,
        "member-token-2",
        "GET",
        "/api/gateways",
        Value::Null,
    )
    .await;
    assert!(other["items"].as_array().unwrap().is_empty());
    let (status, error) = request(
        &app,
        "member-token-2",
        "POST",
        &format!("/api/gateways/{id}/check"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(error["error_code"], "gateway_not_found");
    assert_eq!(peer.calls.load(Ordering::SeqCst), 1);
    let (status, error) = request(
        &app,
        "member-token-2",
        "PUT",
        &format!("/api/gateways/{id}/grants"),
        json!({"account_id":2,"enabled":true}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(error["error_code"], "gateway_not_found");
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "PUT",
            &format!("/api/gateways/{id}/grants"),
            json!({"account_id":2,"enabled":true})
        )
        .await
        .0,
        StatusCode::OK
    );
    let (_, other) = request(
        &app,
        "member-token-2",
        "GET",
        "/api/gateways",
        Value::Null,
    )
    .await;
    assert_eq!(other["items"][0]["id"], id);
    assert_eq!(other["items"][0]["can_manage"], false);
    let (status, checked) = request(
        &app,
        "member-token-2",
        "POST",
        &format!("/api/gateways/{id}/check"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{checked}");
    assert_eq!(checked, json!({"ready":true,"version":1,"available":null}));
    let (status, error) = request(
        &app,
        "member-token-2",
        "PATCH",
        &format!("/api/gateways/{id}"),
        json!({"enabled":false}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(error["error_code"], "gateway_not_found");
    app.db
        .lock()
        .unwrap()
        .execute_batch("UPDATE auth_accounts SET role='member' WHERE id=1; UPDATE auth_accounts SET role='owner' WHERE id=2;")
        .unwrap();
    assert_eq!(
        request(
            &app,
            "member-token-2",
            "PUT",
            &format!("/api/gateways/{id}"),
            registration()
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    app.db.lock().unwrap().execute_batch("UPDATE auth_accounts SET role='member' WHERE id=2; UPDATE auth_accounts SET role='owner' WHERE id=1;").unwrap();
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "PATCH",
            &format!("/api/gateways/{id}"),
            json!({"name":"Label change","priority":20})
        )
        .await
        .0,
        StatusCode::OK
    );
    let (_, listed) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/gateways",
        Value::Null,
    )
    .await;
    assert_eq!(
        listed["items"][0]["revision"], 1,
        "cosmetic/ranking edits must not invalidate existing playback affinity"
    );
    let mut replacement = registration();
    replacement["name"] = json!("Renamed gateway");
    let (_, updated) = request(
        &app,
        "member-token-1",
        "PUT",
        &format!("/api/gateways/{id}"),
        replacement,
    )
    .await;
    assert_eq!(updated["id"], id);
    assert_eq!(updated["revision"], 2);
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "PUT",
            &format!("/api/gateways/{id}/grants"),
            json!({"account_id":2,"enabled":false})
        )
        .await
        .0,
        StatusCode::OK
    );
    let (status, error) = request(
        &app,
        "member-token-2",
        "POST",
        &format!("/api/gateways/{id}/check"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(error["error_code"], "gateway_not_found");
}

#[tokio::test]
async fn invalid_endpoints_credentials_and_keyring_fail_closed_without_persistence() {
    let (mut app, peer) = setup().await;
    for endpoint in [
        "http://public.example.test",
        "https://127.0.0.1",
        "https://[::ffff:127.0.0.1]",
        "https://169.254.169.254",
        "https://user:secret@example.test",
        "https://example.test/?key=private",
    ] {
        let mut body = registration();
        body["endpoint"] = json!(endpoint);
        assert_eq!(
            request(&app, "member-token-1", "POST", "/api/gateways", body)
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
    }
    let mut bootstrap = registration();
    bootstrap["integration_key"] = json!("bootstrap-private-value-that-must-not-be-sent");
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "POST",
            "/api/gateways",
            bootstrap
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(peer.calls.load(Ordering::SeqCst), 0);
    for (mode, code, status) in [
        (1, "gateway_key_rejected", StatusCode::UNPROCESSABLE_ENTITY),
        (
            2,
            "gateway_redirect_rejected",
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            3,
            "gateway_protocol_invalid",
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (4, "gateway_scope_missing", StatusCode::UNPROCESSABLE_ENTITY),
        (5, "gateway_not_ready", StatusCode::BAD_GATEWAY),
    ] {
        peer.mode.store(mode, Ordering::SeqCst);
        let (actual, error) = request(
            &app,
            "member-token-1",
            "POST",
            "/api/gateways",
            registration(),
        )
        .await;
        assert_eq!(actual, status);
        assert_eq!(error["error_code"], code);
        assert!(!error.to_string().contains(&key()));
    }
    assert_eq!(
        app.db
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM playback_gateways", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    peer.mode.store(0, Ordering::SeqCst);
    let (_, added) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/gateways",
        registration(),
    )
    .await;
    app.secret_vault = Some(Arc::new(vault(8)));
    let (status, error) = request(
        &app,
        "member-token-1",
        "POST",
        &format!("/api/gateways/{}/check", added["id"].as_str().unwrap()),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(error["error_code"], "secret_authentication_failed");
    app.secret_vault = None;
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "POST",
            "/api/gateways",
            registration()
        )
        .await
        .0,
        StatusCode::SERVICE_UNAVAILABLE
    );
}

#[test]
fn gateway_network_policy_rejects_private_reserved_and_transition_addresses() {
    for ip in [
        "127.0.0.1",
        "10.0.0.1",
        "192.168.1.1",
        "169.254.169.254",
        "100.64.0.1",
        "198.18.0.1",
        "192.0.2.1",
        "::1",
        "::ffff:127.0.0.1",
        "fc00::1",
        "2002:7f00:1::",
        "2001:db8::1",
    ] {
        assert!(!client::public_ip(ip.parse().unwrap()));
    }
    for ip in ["8.8.8.8", "1.1.1.1", "2606:4700:4700::1111"] {
        assert!(client::public_ip(ip.parse().unwrap()));
    }
    assert_eq!(
        client::endpoint("https://gateway.example.test/prefix")
            .unwrap()
            .join("v1/capabilities")
            .unwrap()
            .path(),
        "/prefix/v1/capabilities"
    );
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "requires VIPTV_TEST_GATEWAY_BINARY and qualified real FFmpeg/ffprobe"]
async fn registration_interoperates_with_the_independent_gateway_service() {
    use std::time::Duration;
    let binary = std::env::var("VIPTV_TEST_GATEWAY_BINARY").unwrap();
    let ffmpeg = std::env::var("VIPTV_TEST_FFMPEG").unwrap();
    let ffprobe = std::env::var("VIPTV_TEST_FFPROBE").unwrap();
    let root = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let bootstrap = "backend-gateway-fixture-bootstrap-only";
    let mut child = tokio::process::Command::new(binary)
        .kill_on_drop(true)
        .env("API_KEY", bootstrap)
        .env("DATA_DIR", root.path().join("state"))
        .env("BIND_ADDRESS", address.to_string())
        .env("FFMPEG_PATH", ffmpeg)
        .env("FFPROBE_PATH", ffprobe)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            assert!(
                child.try_wait().unwrap().is_none(),
                "gateway fixture exited before listening"
            );
            if tokio::net::TcpStream::connect(address).await.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let network = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let issued:Value=network.post(format!("http://{address}/v1/keys")).bearer_auth(bootstrap)
        .json(&json!({"label":"Backend fixture","namespaces":["fixture"],"scopes":["capabilities","create","read","renew","release"],"quotas":{"inputs":1,"outputs":1,"viewers":5},"expires_at":null}))
        .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    let mut app = fixture();
    app.secret_vault = Some(Arc::new(vault(7)));
    app.gateway_client = client::Client::fixture(format!("http://{address}/").parse().unwrap());
    let mut body = registration();
    body["integration_key"] = issued["secret"].clone();
    let (status, registered) =
        request(&app, "member-token-1", "POST", "/api/gateways", body).await;
    assert_eq!(status, StatusCode::OK, "{registered}");
    assert!(!registered
        .to_string()
        .contains(issued["secret"].as_str().unwrap()));
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "POST",
            &format!(
                "/api/gateways/{}/check",
                registered["id"].as_str().unwrap()
            ),
            Value::Null
        )
        .await
        .0,
        StatusCode::OK
    );
    assert!(tokio::process::Command::new("kill")
        .args(["-TERM", &child.id().unwrap().to_string()])
        .status()
        .await
        .unwrap()
        .success());
    assert!(tokio::time::timeout(Duration::from_secs(10), child.wait())
        .await
        .unwrap()
        .unwrap()
        .success());
}
