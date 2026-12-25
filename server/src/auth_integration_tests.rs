use super::*;
use axum::{
    body::{to_bytes, Body},
    http::Request,
};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

use crate::test_support::request;

pub(crate) fn fixture() -> App {
    seeded(crate::test_support::app())
}
pub(crate) fn seeded(mut a: App) -> App {
    crate::test_support::configure_vault(&mut a);
    {
        let db = a.db.lock().unwrap();
        db.execute("DELETE FROM addons", []).unwrap();
        for id in 1..=2 {
            let role = if id == 1 { "owner" } else { "member" };
            db.execute("INSERT INTO auth_accounts(id,username,password_hash,role,recovery_hash,created_at) VALUES(?1,?2,'unused',?3,'unused',0)",params![id,format!("member{id}"),role]).unwrap();
            let token = format!("member-token-{id}");
            let hash = format!("{:x}", Sha256::digest(token.as_bytes()));
            db.execute("INSERT INTO auth_sessions(id,account_id,access_hash,refresh_hash,csrf_hash,kind,device_name,access_expires,refresh_expires,created_at) VALUES(?1,?2,?3,?4,'unused','browser','test',?5,?5,0)",params![format!("s{id}"),id,hash,format!("refresh{id}"),util::now()+3600]).unwrap();
        }
        db.execute("INSERT INTO profiles(id,name,avatar_seed,presentation_complete) VALUES(1,'Owned','fixture-one',1)", []).unwrap();
        db.execute(
            "INSERT INTO profile_owners(profile_id,account_id,created_at) VALUES(1,1,0)",
            [],
        )
        .unwrap();
        db.execute("INSERT INTO auth_profiles VALUES(1,1)", [])
            .unwrap();
        db.execute(
            "UPDATE auth_sessions SET profile_id=1 WHERE account_id=1",
            [],
        )
        .unwrap();
    }
    a
}
#[tokio::test]
async fn numeric_and_legacy_pairing_codes_support_qr_expiry_and_single_use() {
    let a = fixture();
    for (index, user_code) in ["00123456", "AB12CD34EF"].into_iter().enumerate() {
        let secret = format!("synthetic-device-secret-{index}");
        a.db.lock().unwrap().execute(
            "INSERT INTO auth_pairings(code_hash,device_hash,device_name,expires) VALUES(?1,?2,'Fixture TV',?3)",
            params![auth::hash(user_code), auth::hash(&secret), util::now() + 600],
        ).unwrap();
        let qr_path = format!("/api/auth/device/qr?code={user_code}");
        let qr = router(a.clone())
            .oneshot(
                Request::builder()
                    .uri(&qr_path)
                    .header(header::HOST, "tv.example")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(qr.status(), StatusCode::OK);
        assert_eq!(qr.headers()[header::CONTENT_TYPE], "image/png");
        assert_eq!(qr.headers()[header::CACHE_CONTROL], "no-store");
        assert!(to_bytes(qr.into_body(), 1_000_000)
            .await
            .unwrap()
            .starts_with(b"\x89PNG\r\n\x1a\n"));
        let payload = json!({"user_code":user_code});
        assert_eq!(
            request(
                &a,
                "invalid-token",
                "POST",
                "/api/device/lookup",
                payload.clone()
            )
            .await
            .0,
            StatusCode::UNAUTHORIZED
        );
        let (status, lookup) = request(
            &a,
            "member-token-2",
            "POST",
            "/api/device/lookup",
            payload.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(lookup["user_code"], user_code);
        assert_eq!(
            request(
                &a,
                "member-token-2",
                "POST",
                "/api/device/approve",
                json!({"user_code":user_code,"account_id":1})
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            request(
                &a,
                "member-token-2",
                "POST",
                "/api/device/approve",
                payload.clone()
            )
            .await
            .0,
            StatusCode::OK
        );
        assert_eq!(
            request(
                &a,
                "",
                "POST",
                "/api/device/token",
                json!({"device_code":user_code})
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
        let (status, grant) = request(
            &a,
            "",
            "POST",
            "/api/device/token",
            json!({"device_code":secret}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(grant["account_id"], 2);
        assert!(grant["profile_id"].is_null());
        assert_eq!(
            request(
                &a,
                "",
                "POST",
                "/api/device/token",
                json!({"device_code":secret})
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            request(&a, "member-token-2", "POST", "/api/device/approve", payload)
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        let expired_qr = router(a.clone())
            .oneshot(
                Request::builder()
                    .uri(&qr_path)
                    .header(header::HOST, "tv.example")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(expired_qr.status(), StatusCode::NOT_FOUND);
    }
    a.db.lock().unwrap().execute("INSERT INTO auth_pairings(code_hash,device_hash,device_name,expires) VALUES(?1,?2,'Expired TV',?3)", params![auth::hash("00000002"),auth::hash("expired-secret"),util::now()-1]).unwrap();
    let expired_qr = router(a.clone())
        .oneshot(
            Request::builder()
                .uri("/api/auth/device/qr?code=00000002")
                .header(header::HOST, "tv.example")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(expired_qr.status(), StatusCode::NOT_FOUND);
    for endpoint in ["lookup", "approve"] {
        assert_eq!(
            request(
                &a,
                "member-token-2",
                "POST",
                &format!("/api/device/{endpoint}"),
                json!({"user_code":"00000002"})
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(
        request(
            &a,
            "",
            "POST",
            "/api/device/token",
            json!({"device_code":"expired-secret"})
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn numeric_pairing_lookup_guesses_are_rate_limited_per_account() {
    let a = fixture();
    for _ in 0..120 {
        assert_eq!(
            request(
                &a,
                "member-token-2",
                "POST",
                "/api/device/lookup",
                json!({"user_code":"00123456"})
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(
        request(
            &a,
            "member-token-2",
            "POST",
            "/api/device/lookup",
            json!({"user_code":"00000001"})
        )
        .await
        .0,
        StatusCode::TOO_MANY_REQUESTS
    );
}

#[tokio::test]
async fn public_pairing_qr_guesses_use_a_global_rate_limit() {
    let a = fixture();
    let make_request = || {
        Request::builder()
            .uri("/api/auth/device/qr?code=00123456")
            .header(header::HOST, "tv.example")
            .body(Body::empty())
            .unwrap()
    };
    assert_eq!(
        router(a.clone())
            .oneshot(make_request())
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    {
        let db = a.db.lock().unwrap();
        let count: i64 = db
            .query_row(
                "SELECT count FROM auth_limits WHERE bucket='auth:global:/auth/device/qr'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);
        db.execute(
            "UPDATE auth_limits SET count=600 WHERE bucket='auth:global:/auth/device/qr'",
            [],
        )
        .unwrap();
    }
    assert_eq!(
        router(a.clone())
            .oneshot(make_request())
            .await
            .unwrap()
            .status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    a.db.lock().unwrap().execute("INSERT INTO auth_pairings(code_hash,device_hash,device_name,expires) VALUES(?1,?2,'Valid TV',?3)", params![auth::hash("00000001"),auth::hash("valid-secret"),util::now()+600]).unwrap();
    let valid_request = Request::builder()
        .uri("/api/auth/device/qr?code=00000001")
        .header(header::HOST, "tv.example")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        router(a.clone())
            .oneshot(valid_request)
            .await
            .unwrap()
            .status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    a.db.lock()
        .unwrap()
        .execute(
            "UPDATE auth_limits SET expires=?1 WHERE bucket='auth:global:/auth/device/qr'",
            [util::now() - 1],
        )
        .unwrap();
    assert_eq!(
        router(a.clone())
            .oneshot(make_request())
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn paired_and_native_sessions_both_approve_codes() {
    let a = fixture();
    {
        let db = a.db.lock().unwrap();
        for (token, origin, name) in [
            ("paired-tv-token", "tv", "Living room TV"),
            ("native-token", "native", "Pixel"),
        ] {
            let hash = format!("{:x}", Sha256::digest(token.as_bytes()));
            db.execute("INSERT INTO auth_sessions(id,account_id,profile_id,access_hash,refresh_hash,csrf_hash,kind,origin,device_name,access_expires,refresh_expires,created_at) VALUES(?1,1,1,?2,?3,'unused','device',?4,?5,?6,?7,0)",params![format!("{origin}-session"),hash,format!("{origin}-refresh"),origin,name,util::now()+3600,util::now()+3600]).unwrap();
        }
    }
    let device_sessions = |a: &App| -> i64 {
        a.db.lock()
            .unwrap()
            .query_row(
                "SELECT count(*) FROM auth_sessions WHERE kind='device'",
                [],
                |row| row.get(0),
            )
            .unwrap()
    };
    let before = device_sessions(&a);
    let (_, code) = request(&a, "", "POST", "/api/auth/device/code", json!({"device_name":"Living room TV"})).await;
    let user_code = code["user_code"].clone();
    let (status, pending) = request(&a, "", "POST", "/api/auth/device/token", json!({"device_code":code["device_code"]})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{pending}");
    assert_eq!(pending["error_code"], "authorization_pending");
    assert_eq!(device_sessions(&a), before);
    for (token, path) in [("paired-tv-token", "/api/device/lookup"), ("native-token", "/api/auth/device/lookup")] {
        let (status, looked) = request(&a, token, "POST", path, json!({"user_code":user_code})).await;
        assert_eq!(status, StatusCode::OK, "{token} {path}: {looked}");
        assert_eq!(looked["device"]["device_name"], "Living room TV");
    }
    let (status, approved) = request(&a, "paired-tv-token", "POST", "/api/auth/device/approve", json!({"user_code":user_code})).await;
    assert_eq!(status, StatusCode::OK, "{approved}");
    let (status, grant) = request(&a, "", "POST", "/api/auth/device/token", json!({"device_code":code["device_code"]})).await;
    assert_eq!(status, StatusCode::OK, "{grant}");
    assert_eq!(grant["account_id"], 1);
    assert_eq!(device_sessions(&a), before + 1);
}

#[tokio::test]
async fn profile_lists_are_filtered_and_new_profiles_are_granted_atomically() {
    let a = fixture();
    let (_, first) = request(&a, "member-token-1", "GET", "/api/profiles", Value::Null).await;
    assert_eq!(first["profiles"].as_array().unwrap().len(), 1);
    let (_, second) = request(&a, "member-token-2", "GET", "/api/profiles", Value::Null).await;
    assert_eq!(second["profiles"], json!([]));
    let (status, profile) = request(
        &a,
        "member-token-2",
        "POST",
        "/api/profiles",
        json!({"name":"Private"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let id = profile["id"]
        .as_i64()
        .or_else(|| profile["id"].as_str()?.parse().ok())
        .unwrap();
    let (_, second) = request(&a, "member-token-2", "GET", "/api/profiles", Value::Null).await;
    assert_eq!(second["profiles"], json!([profile]));
    a.db.lock()
        .unwrap()
        .execute(
            "UPDATE auth_sessions SET profile_id=?1 WHERE account_id=2",
            [id],
        )
        .unwrap();
    for suffix in ["favorites", "progress"] {
        let path = if suffix == "progress" {
            format!("/api/profiles/{id}/progress/page")
        } else {
            format!("/api/profiles/{id}/{suffix}")
        };
        assert_eq!(
            request(&a, "member-token-1", "GET", &path, Value::Null)
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            request(&a, "member-token-2", "GET", &path, Value::Null)
                .await
                .0,
            StatusCode::OK
        );
    }
}
#[tokio::test]
async fn favorites_and_progress_require_the_exact_selected_profile() {
    let a = fixture();
    {
        let db = a.db.lock().unwrap();
        db.execute("INSERT INTO profiles(id,name,avatar_seed,presentation_complete) VALUES(2,'Also Owned','fixture-two',1)", []).unwrap();
        db.execute(
            "INSERT INTO profile_owners(profile_id,account_id,created_at) VALUES(2,1,0)",
            [],
        )
        .unwrap();
        db.execute("INSERT INTO auth_profiles VALUES(1,2)", [])
            .unwrap();
    }

    let (status, profiles) =
        request(&a, "member-token-1", "GET", "/api/profiles", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(profiles["profiles"].as_array().unwrap().len(), 2);
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "PATCH",
            "/api/profiles/2",
            json!({"name":"Renamed B"}),
        )
        .await
        .0,
        StatusCode::OK
    );

    let favorite = json!({"id":"tt-favorite","type":"movie","name":"Favorite"});
    let progress = json!({
        "record": {
            "identity": {"id":"tt-progress","kind":"movie","ids":[],"episode":null,"edition":null},
            "provider_id": "fixture",
            "title": "Progress",
            "poster": null,
            "landscape": null,
            "position_millis": 12_000,
            "duration_millis": 120_000,
            "updated_at_millis": 0,
            "completed_at_millis": null
        },
        "ended": false
    });
    for (put_path, get_path, body, items_key) in [
        (
            "/api/profiles/1/favorites",
            "/api/profiles/1/favorites",
            favorite,
            None,
        ),
        (
            "/api/profiles/1/progress",
            "/api/profiles/1/progress/page",
            progress,
            Some("items"),
        ),
    ] {
        assert_eq!(
            request(&a, "member-token-1", "PUT", put_path, body.clone(),)
                .await
                .0,
            StatusCode::OK
        );
        let (status, selected_items) =
            request(&a, "member-token-1", "GET", get_path, Value::Null).await;
        assert_eq!(status, StatusCode::OK);
        let items = match items_key {
            Some(key) => selected_items[key].as_array().unwrap().clone(),
            None => selected_items.as_array().unwrap().clone(),
        };
        assert_eq!(items.len(), 1);

        let other_owned_put = put_path.replace("/profiles/1/", "/profiles/2/");
        let other_owned_get = get_path.replace("/profiles/1/", "/profiles/2/");
        assert_eq!(
            request(&a, "member-token-1", "GET", &other_owned_get, Value::Null,)
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            request(&a, "member-token-1", "PUT", &other_owned_put, body,)
                .await
                .0,
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "PUT",
            "/api/profiles/1/progress",
            json!({"record":{"identity":{"id":"tt-invalid","kind":"movie","ids":[],"episode":null,"edition":null},"provider_id":"fixture","title":"Bad","poster":null,"landscape":null,"position_millis":-1,"duration_millis":100_000,"updated_at_millis":0,"completed_at_millis":null},"ended":false})
        )
        .await
        .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );

    let db = a.db.lock().unwrap();
    let other_favorites: i64 = db
        .query_row(
            "SELECT count(*) FROM favorites WHERE profile_id=2",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let other_progress: i64 = db
        .query_row(
            "SELECT count(*) FROM progress WHERE profile_id=2",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!((other_favorites, other_progress), (0, 0));
}
#[tokio::test]
async fn members_cannot_administer_providers_addons_or_other_resources() {
    let a = fixture();
    {
        let db = a.db.lock().unwrap();
        db.execute("INSERT INTO profiles(id,name,avatar_seed,presentation_complete) VALUES(2,'Second','fixture-two',1)", [])
            .unwrap();
        db.execute(
            "INSERT INTO profile_owners(profile_id,account_id,created_at) VALUES(2,2,0)",
            [],
        )
        .unwrap();
        db.execute("INSERT INTO auth_profiles VALUES(2,2)", [])
            .unwrap();
        db.execute(
            "UPDATE auth_sessions SET profile_id=2 WHERE account_id=2",
            [],
        )
        .unwrap();
    }
    let mut owned = a.clone();
    owned.principal = Some(auth::Principal::Account {
        account_id: 1,
        role: "owner".into(),
        profile_id: Some(1),
        session_id: Some("s1".into()),
    });
    owned.lease = Some(ResourceLease {
        policy_revision: 0,
        principal: owned.identity(),
        session_id: Some("s1".into()),
    });
    owned.own_resource("job", "private-job");
    for path in [
        "/api/streams/private-job",
        "/api/streams/private-job/events",
    ] {
        assert_eq!(
            request(&a, "member-token-2", "GET", path, Value::Null)
                .await
                .0,
            StatusCode::NOT_FOUND
        );
    }
}
#[tokio::test]
async fn profile_scope_is_frozen_into_resource_ownership_and_revocation_is_immediate() {
    let a = fixture();
    {
        let db = a.db.lock().unwrap();
        db.execute("INSERT INTO profiles(id,name,avatar_seed,presentation_complete) VALUES(2,'Second','fixture-two',1)", []).unwrap();
        db.execute(
            "INSERT INTO profile_owners(profile_id,account_id,created_at) VALUES(2,1,0)",
            [],
        )
        .unwrap();
        db.execute("INSERT INTO auth_profiles VALUES(1,2)", [])
            .unwrap();
        db.execute(
            "UPDATE auth_sessions SET profile_id=1 WHERE account_id=1",
            [],
        )
        .unwrap();
    }
    let mut owned = a.clone();
    owned.principal = Some(auth::Principal::Account {
        account_id: 1,
        role: "owner".into(),
        profile_id: Some(1),
        session_id: Some("s1".into()),
    });
    owned.lease = Some(ResourceLease {
        policy_revision: 0,
        principal: owned.identity(),
        session_id: Some("s1".into()),
    });
    owned.own_resource("job", "profile-job");
    owned.own_resource("playback", "profile-playback");
    let (cards, _) = owned.register(
        "addon:1",
        vec![json!({"url":"https://example.com/video.mp4"})],
        "movie",
    );
    a.jobs.lock().unwrap().insert(
        "profile-job".into(),
        Arc::new(Job {metadata_proof:None,
        source_slots:std::sync::atomic::AtomicUsize::new(0),
        cancelled: std::sync::atomic::AtomicBool::new(false),
        configuration_revision: None,
            media_id: None,
            exact_vod: None,
            kind: "movie".into(),
            created: Instant::now(),
            state: Mutex::new(JobState {
                events: vec![],
                pending: 0,
            }),
            notify: Notify::new(),
        }),
    );
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "GET",
            "/api/streams/profile-job",
            Value::Null
        )
        .await
        .0,
        StatusCode::OK
    );
    a.db.lock()
        .unwrap()
        .execute(
            "UPDATE auth_sessions SET profile_id=2 WHERE account_id=1",
            [],
        )
        .unwrap();
    for (method, path) in [
        ("GET", "/api/streams/profile-job"),
        ("GET", "/api/streams/profile-job/events"),
        ("POST", "/api/playback/profile-playback/heartbeat"),
        ("DELETE", "/api/playback/profile-playback"),
    ] {
        assert_eq!(
            request(&a, "member-token-1", method, path, Value::Null)
                .await
                .0,
            if method == "DELETE" {
                StatusCode::OK
            } else {
                StatusCode::NOT_FOUND
            }
        );
    }
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "POST",
            "/api/playback",
            json!({"request_id":"private-scope","stream_id":cards[0]["id"],"client":{"platform":"android","can_play_direct":true,"max_width":1280,"max_height":720,"video_codecs":["h264"],"audio_codecs":["aac"]}})
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    a.db.lock()
        .unwrap()
        .execute(
            "UPDATE auth_sessions SET profile_id=1 WHERE account_id=1",
            [],
        )
        .unwrap();
    a.db.lock()
        .unwrap()
        .execute(
            "DELETE FROM profile_owners WHERE account_id=1 AND profile_id=1",
            [],
        )
        .unwrap();
    for path in [
        "/api/streams/profile-job",
        "/api/profiles/1/favorites",
        "/api/profiles/1/progress",
    ] {
        let status = request(&a, "member-token-1", "GET", path, Value::Null)
            .await
            .0;
        assert!(status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN);
    }
}
#[tokio::test]
async fn owner_paired_device_stays_inside_its_profile_grants() {
    let a = fixture();
    {
        let db = a.db.lock().unwrap();
        db.execute("UPDATE auth_accounts SET role='owner' WHERE id=1", [])
            .unwrap();
        db.execute(
            "UPDATE auth_sessions SET kind='device',profile_id=1 WHERE account_id=1",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO auth_device_profiles(session_id,profile_id) VALUES('s1',1)",
            [],
        )
        .unwrap();
        db.execute("INSERT INTO profiles(id,name) VALUES(2,'Other')", [])
            .unwrap();
        db.execute("INSERT INTO auth_profiles VALUES(1,2)", [])
            .unwrap();
    }
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "GET",
            "/api/profiles/1/favorites",
            Value::Null
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "GET",
            "/api/profiles/2/favorites",
            Value::Null
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "POST",
            "/api/profiles",
            json!({"name":"Device profile"})
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "PATCH",
            "/api/profiles/1",
            json!({"name":"Changed"})
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "DELETE",
            "/api/profiles/1",
            Value::Null
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        request(&a, "member-token-1", "GET", "/api/auth/me", Value::Null)
            .await
            .1["can_create_profile"],
        true
    );
}
#[tokio::test]
async fn media_resource_lease_rechecks_grants_account_state_and_session_expiry() {
    let a = fixture();
    let db = a.db.lock().unwrap();
    db.execute(
        "UPDATE auth_sessions SET profile_id=1 WHERE account_id=1",
        [],
    )
    .unwrap();
    let lease = ResourceLease {
        policy_revision: 0,
        principal: auth::Principal::Account {
            account_id: 1,
            role: "owner".into(),
            profile_id: Some(1),
            session_id: Some("s1".into()),
        },
        session_id: Some("s1".into()),
    };
    assert!(lease.validate(&db).is_ok());
    let mismatched_family = ResourceLease {
        policy_revision: 0,
        principal: lease.principal.clone(),
        session_id: Some("s2".into()),
    };
    assert!(mismatched_family.validate(&db).is_err());
    db.execute("DELETE FROM profile_owners WHERE account_id=1", [])
        .unwrap();
    assert!(lease.validate(&db).is_err());
    db.execute("UPDATE auth_accounts SET role='owner' WHERE id=1", [])
        .unwrap();
    db.execute("UPDATE auth_sessions SET kind='device' WHERE id='s1'", [])
        .unwrap();
    assert!(
        lease.validate(&db).is_err(),
        "An owner-bound device still needs the current grant"
    );
    db.execute(
        "INSERT INTO profile_owners(profile_id,account_id,created_at) VALUES(1,1,0)",
        [],
    )
    .unwrap();
    db.execute("UPDATE auth_accounts SET disabled=1 WHERE id=1", [])
        .unwrap();
    assert!(lease.validate(&db).is_err());
    db.execute("UPDATE auth_accounts SET disabled=0 WHERE id=1", [])
        .unwrap();
    db.execute(
        "UPDATE auth_sessions SET refresh_expires=0 WHERE id='s1'",
        [],
    )
    .unwrap();
    assert!(lease.validate(&db).is_err());
}
#[tokio::test]
async fn playback_ownership_cleanup_preserves_live_and_concurrently_created_sessions() {
    let a = fixture();
    let mut owned = a.clone();
    let principal = auth::Principal::Account {
        account_id: 1,
        role: "owner".into(),
        profile_id: Some(1),
        session_id: Some("s1".into()),
    };
    owned.principal = Some(principal.clone());
    owned.lease = Some(ResourceLease {
        policy_revision: 0,
        principal,
        session_id: Some("s1".into()),
    });
    owned.own_resource("playback", "ended");
    owned.own_resource("playback", "still-live");
    owned.own_resource("job", "unrelated-job");
    let cutoff = Instant::now();
    owned.own_resource("playback", "created-during-snapshot");
    owned.retain_playback_owners(&HashSet::from(["still-live".to_owned()]), cutoff);
    assert!(a.resource_lease("playback", "ended").is_none());
    assert!(a.resource_lease("playback", "still-live").is_some());
    assert!(a
        .resource_lease("playback", "created-during-snapshot")
        .is_some());
    assert!(a.resource_lease("job", "unrelated-job").is_some());
    a.retain_playback_owners(&HashSet::from(["still-live".to_owned()]), Instant::now());
    assert!(a
        .resource_lease("playback", "created-during-snapshot")
        .is_none());
}
#[tokio::test]
async fn stale_authenticated_profile_handlers_recheck_grants_before_db_access() {
    let a = fixture();
    let principal = auth::Principal::Account {
        account_id: 1,
        role: "owner".into(),
        profile_id: Some(1),
        session_id: Some("s1".into()),
    };
    let request = a.clone().with_lease(ResourceLease {
        policy_revision: 0,
        principal,
        session_id: Some("s1".into()),
    });
    let item = json!({"id":"tt1","type":"movie","name":"Private","position":1,"duration":2});
    let _ = save_favorite(State(request.clone()), Path(1), axum::Json(item.clone()))
        .await
        .unwrap();
    let _ = save_progress(State(request.clone()), Path(1), axum::Json(item.clone()))
        .await
        .unwrap();
    a.db.lock()
        .unwrap()
        .execute("DELETE FROM profile_owners WHERE account_id=1", [])
        .unwrap();
    assert_eq!(
        favorites(State(request.clone()), Path(1))
            .await
            .unwrap_err()
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        progress(State(request.clone()), Path(1))
            .await
            .unwrap_err()
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        save_favorite(State(request.clone()), Path(1), axum::Json(item.clone()))
            .await
            .unwrap_err()
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        save_progress(State(request.clone()), Path(1), axum::Json(item))
            .await
            .unwrap_err()
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        delete_favorite(State(request), Path((1, "movie".into(), "tt1".into())))
            .await
            .unwrap_err()
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        a.db.lock()
            .unwrap()
            .query_row("SELECT count(*) FROM favorites", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
}
#[tokio::test]
async fn same_account_and_profile_other_session_cannot_reuse_owned_resources() {
    let a = fixture();
    let token_hash = format!("{:x}", Sha256::digest(b"other-session-token"));
    a.db.lock().unwrap().execute("INSERT INTO auth_sessions(id,account_id,access_hash,refresh_hash,csrf_hash,kind,device_name,access_expires,refresh_expires,created_at) VALUES('other-session',1,?1,'other-refresh','unused','browser','other',?2,?2,0)",params![token_hash,util::now()+3600]).unwrap();
    a.db.lock()
        .unwrap()
        .execute(
            "UPDATE auth_sessions SET profile_id=1 WHERE id='other-session'",
            [],
        )
        .unwrap();
    let owner = a.clone().with_lease(ResourceLease {
        policy_revision: 0,
        principal: auth::Principal::Account {
            account_id: 1,
            role: "owner".into(),
            profile_id: Some(1),
            session_id: Some("s1".into()),
        },
        session_id: Some("s1".into()),
    });
    owner.own_resource("job", "family-job");
    owner.own_resource("playback", "family-playback");
    for (method, path) in [
        ("GET", "/api/streams/family-job"),
        ("GET", "/api/streams/family-job/events"),
        ("POST", "/api/playback/family-playback/heartbeat"),
        ("DELETE", "/api/playback/family-playback"),
    ] {
        assert_eq!(
            request(&a, "other-session-token", method, path, Value::Null)
                .await
                .0,
            if method == "DELETE" {
                StatusCode::OK
            } else {
                StatusCode::NOT_FOUND
            }
        );
    }
    let (cards, _) = owner.register(
        "addon:1",
        vec![json!({"url":"https://example.com/video.mp4"})],
        "movie",
    );
    assert_eq!(
        request(
            &a,
            "other-session-token",
            "POST",
            "/api/playback",
            json!({"request_id":"private-scope","stream_id":cards[0]["id"],"client":{"platform":"android","can_play_direct":true,"max_width":1280,"max_height":720,"video_codecs":["h264"],"audio_codecs":["aac"]}})
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
}
#[tokio::test]
async fn account_media_requires_selected_profile_and_ignores_profile_header() {
    let a = fixture();
    a.db.lock()
        .unwrap()
        .execute(
            "UPDATE auth_sessions SET profile_id=NULL WHERE account_id=1",
            [],
        )
        .unwrap();
    for (method, path) in [
        ("GET", "/api/catalogs"),
        ("GET", "/api/discover"),
        ("GET", "/api/meta/movie/tt1"),
        ("POST", "/api/streams"),
        ("GET", "/api/streams/job"),
        ("GET", "/api/profiles/1/favorites"),
        ("PUT", "/api/profiles/1/progress"),
    ] {
        let response = router(a.clone())
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header("authorization", "Bearer member-token-1")
                    .header("X-Profile-ID", "1")
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{path}");
        let value: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(value["error_code"], "profile_required", "{path}");
    }
    assert_eq!(
        request(&a, "member-token-1", "GET", "/api/profiles", Value::Null)
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "POST",
            "/api/profiles",
            json!({"name":"Another"})
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        request(
            &a,
            "former-static-token-never-valid",
            "GET",
            "/api/catalogs",
            Value::Null
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
}
#[tokio::test]
async fn auth_routes_receive_authentication_but_status_is_public() {
    let a = fixture();
    assert_eq!(
        request(&a, "invalid", "GET", "/api/auth/status", Value::Null)
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        request(&a, "invalid", "GET", "/api/auth/me", Value::Null)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        request(&a, "member-token-1", "GET", "/api/auth/me", Value::Null)
            .await
            .0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn catalog_revision_is_private_profile_guarded_and_account_scoped() {
    let a = fixture();
    let path = "/api/catalogs/revision";
    assert_eq!(
        request(&a, "invalid", "GET", path, Value::Null).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        request(&a, "member-token-2", "GET", path, Value::Null)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let response = router(a.clone())
        .oneshot(
            Request::builder()
                .uri(path)
                .header("authorization", "Bearer member-token-1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
    let baseline = body["revision"].as_str().unwrap();
    assert_eq!(baseline.len(), 32);
    assert!(baseline.bytes().all(|b| b.is_ascii_hexdigit()));
    a.db.lock().unwrap().execute("INSERT INTO addons(name,manifest_url,manifest,account_id) VALUES('Other','https://other.invalid/manifest.json','{}',2)", []).unwrap();
    assert_eq!(
        request(&a, "member-token-1", "GET", path, Value::Null)
            .await
            .1["revision"],
        baseline
    );
    a.db.lock().unwrap().execute("INSERT INTO addons(name,manifest_url,manifest,account_id) VALUES('Mine','https://mine.invalid/manifest.json','{}',1)", []).unwrap();
    assert_ne!(
        request(&a, "member-token-1", "GET", path, Value::Null)
            .await
            .1["revision"],
        baseline
    );
}

#[tokio::test]
async fn addons_are_account_shared_and_cross_account_mutations_are_isolated() {
    let a = fixture();
    {
        let db = a.db.lock().unwrap();
        for owner in 1..=2 {
            db.execute("INSERT INTO addons(id,account_id,name,manifest_url,manifest) VALUES(?1,?1,?2,'https://example.com/manifest.json',?3)",params![owner,format!("Account {owner}"),json!({"name":format!("Account {owner}"),"catalogs":[{"id":"top","type":"movie"}]}).to_string()]).unwrap();
        }
    }
    crate::test_support::encrypt_fixture_sources(&a);
    for owner in 1..=2 {
        let (status, list) = request(
            &a,
            &format!("member-token-{owner}"),
            "GET",
            "/api/addons",
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(list["items"].as_array().unwrap().len(), 1);
        assert_eq!(list["items"][0]["id"], owner);
        assert_eq!(list["items"][0]["priority"], 0);
    }
    let (status, error) = request(
        &a,
        "member-token-1",
        "PATCH",
        "/api/addons/2",
        json!({"enabled":false}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(error["error_code"], "addon_not_found");
    request(
        &a,
        "member-token-1",
        "DELETE",
        "/api/addons/2",
        Value::Null,
    )
    .await;
    let (_, other) = request(&a, "member-token-2", "GET", "/api/addons", Value::Null).await;
    assert_eq!(other["items"][0]["enabled"], true);
    let (_, catalogs) = request(&a, "member-token-1", "GET", "/api/catalogs", Value::Null).await;
    assert_eq!(catalogs.as_array().unwrap().len(), 1);
    assert_eq!(catalogs[0]["addon_id"], 1);
}

#[tokio::test]
async fn household_profile_deletion_protects_primary_and_revokes_selected_resources() {
    let a = fixture();
    let (status, _) = request(
        &a,
        "member-token-1",
        "DELETE",
        "/api/profiles/1",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (_, created) = request(
        &a,
        "member-token-1",
        "POST",
        "/api/profiles",
        json!({"name":"Temporary"}),
    )
    .await;
    let id = created["id"].as_str().unwrap();
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "POST",
            "/api/auth/profile",
            json!({"profile_id":id})
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "PUT",
            &format!("/api/profiles/{id}/progress"),
            json!({"record":{"identity":{"id":"movie","kind":"movie","ids":[],"episode":null,"edition":null},"provider_id":"fixture","title":"Test","poster":null,"landscape":null,"position_millis":20_000,"duration_millis":100_000,"updated_at_millis":0,"completed_at_millis":null}})
        )
        .await
        .0,
        StatusCode::OK
    );
    let mut owned = a.clone();
    owned.principal = Some(auth::Principal::Account {
        account_id: 1,
        role: "owner".into(),
        profile_id: Some(id.parse().unwrap()),
        session_id: Some("s1".into()),
    });
    owned.own_resource("playback", "deleted-profile-media");
    assert_eq!(
        request(
            &a,
            "member-token-2",
            "DELETE",
            &format!("/api/profiles/{id}"),
            Value::Null
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "DELETE",
            &format!("/api/profiles/{id}"),
            Value::Null
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        request(&a, "member-token-1", "GET", "/api/auth/me", Value::Null)
            .await
            .1["profile_id"],
        Value::Null
    );
    assert_eq!(
        request(&a, "member-token-1", "GET", "/api/catalogs", Value::Null)
            .await
            .1["error_code"],
        "profile_required"
    );
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "GET",
            &format!("/api/profiles/{id}/progress/page"),
            Value::Null
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert!(a
        .resource_lease("playback", "deleted-profile-media")
        .is_none());
    let (_, profiles) = request(&a, "member-token-1", "GET", "/api/profiles", Value::Null).await;
    assert_eq!(profiles["profiles"].as_array().unwrap().len(), 1);
    assert_eq!(profiles["profiles"][0]["is_primary"], true);
}

#[tokio::test]
async fn playback_preferences_are_scoped_validated_and_share_autoplay_setting() {
    let a = fixture();
    let (status, defaults) = request(
        &a,
        "member-token-1",
        "GET",
        "/api/profiles/1/preferences",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(defaults["preferences"]["subtitles_enabled"], true);
    assert_eq!(defaults["preferences"]["source_selection"], "best");
    assert_eq!(defaults["revision"], 0);
    assert_eq!(
        request(
            &a,
            "member-token-2",
            "PUT",
            "/api/profiles/1/preferences",
            json!({"revision":0,"preferences":defaults["preferences"]})
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let mut updated = defaults["preferences"].clone();
    updated["preferred_audio_language"] = json!("ja");
    updated["max_quality_height"] = json!(720);
    updated["subtitle_font_scale"] = json!(1.25);
    let (status, saved) = request(&a,"member-token-1","PUT","/api/profiles/1/preferences",json!({"revision":0,"preferences":updated})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(saved["preferences"]["preferred_audio_language"], "ja");
    assert_eq!(saved["preferences"]["max_quality_height"], 720);
    assert_eq!(saved["revision"], 1);
    assert_eq!(
        request(&a,"member-token-1","PUT","/api/profiles/1/preferences",json!({"revision":0,"preferences":updated})).await.0,
        StatusCode::CONFLICT
    );
    let mut invalid = updated.clone();
    invalid["max_quality_height"] = json!(123);
    assert_eq!(
        request(&a,"member-token-1","PUT","/api/profiles/1/preferences",json!({"revision":1,"preferences":invalid})).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        request(&a,"member-token-1","PUT","/api/profiles/1/preferences",json!({"revision":1,"preferences":{"subtitles_enabled":true,"source_selection":"ask","autoplay":false}})).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "GET",
            "/api/profiles/1/preferences",
            Value::Null
        )
        .await
        .1,
        saved
    );
    assert_eq!(defaults["preferences"]["subtitle_mode"], "always");
    assert_eq!(defaults["preferences"]["hdr_preference"], "any");
    let mut modes = saved["preferences"].clone();
    modes["subtitle_mode"] = json!("foreign");
    modes["subtitles_enabled"] = json!(false);
    modes["hdr_preference"] = json!("prefer");
    let (status, foreign) = request(&a,"member-token-1","PUT","/api/profiles/1/preferences",json!({"revision":1,"preferences":modes})).await;
    assert_eq!(status, StatusCode::OK, "{foreign}");
    assert_eq!(foreign["preferences"]["subtitle_mode"], "foreign");
    assert_eq!(foreign["preferences"]["subtitles_enabled"], true);
    assert_eq!(foreign["preferences"]["hdr_preference"], "prefer");
    let (_, read_back) = request(&a,"member-token-1","GET","/api/profiles/1/preferences",Value::Null).await;
    assert_eq!(read_back, foreign);
    let mut legacy_client = foreign["preferences"].clone();
    legacy_client.as_object_mut().unwrap().remove("subtitle_mode");
    let (status, kept) = request(&a,"member-token-1","PUT","/api/profiles/1/preferences",json!({"revision":2,"preferences":legacy_client})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(kept["preferences"]["subtitle_mode"], "foreign");
    for (key, value) in [("subtitle_mode", "sometimes"), ("hdr_preference", "maybe")] {
        let mut invalid = kept["preferences"].clone();
        invalid[key] = json!(value);
        assert_eq!(
            request(&a,"member-token-1","PUT","/api/profiles/1/preferences",json!({"revision":3,"preferences":invalid})).await.0,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{key}"
        );
    }
    for (enabled, mode) in [(true, "always"), (false, "never")] {
        a.db.lock().unwrap().execute(
            "UPDATE engine_profile_preferences SET value=?1 WHERE profile_id=1",
            [json!({"preferred_audio_language":null,"preferred_subtitle_language":null,"subtitles_enabled":enabled,"source_selection":"ask","max_quality_height":null}).to_string()],
        ).unwrap();
        let (status, legacy) = request(&a,"member-token-1","GET","/api/profiles/1/preferences",Value::Null).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(legacy["preferences"]["subtitle_mode"], mode);
        assert_eq!(legacy["preferences"]["subtitles_enabled"], enabled);
        assert_eq!(legacy["preferences"]["hdr_preference"], "any");
    }
}

#[tokio::test]
async fn remembered_source_reuse_defaults_true_round_trips_and_survives_older_clients() {
    let a = fixture();
    let (status, defaults) = request(
        &a,
        "member-token-1",
        "GET",
        "/api/profiles/1/preferences",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(defaults["preferences"]["remembered_source_reuse"], true);
    let mut disabled = defaults["preferences"].clone();
    disabled["remembered_source_reuse"] = json!(false);
    let (status, saved) = request(
        &a,
        "member-token-1",
        "PUT",
        "/api/profiles/1/preferences",
        json!({"revision":0,"preferences":disabled}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["preferences"]["remembered_source_reuse"], false);
    let (_, read_back) = request(
        &a,
        "member-token-1",
        "GET",
        "/api/profiles/1/preferences",
        Value::Null,
    )
    .await;
    assert_eq!(
        read_back["preferences"]["remembered_source_reuse"],
        false
    );
    let mut older = read_back["preferences"].clone();
    older
        .as_object_mut()
        .unwrap()
        .remove("remembered_source_reuse");
    let (status, kept) = request(
        &a,
        "member-token-1",
        "PUT",
        "/api/profiles/1/preferences",
        json!({"revision":1,"preferences":older}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{kept}");
    assert_eq!(kept["preferences"]["remembered_source_reuse"], true);
}

#[tokio::test]
async fn skip_credits_defaults_on_saves_off_and_survives_clients_without_it() {
    let a = fixture();
    let (_, defaults) = request(&a, "member-token-1", "GET", "/api/profiles/1/preferences", Value::Null).await;
    assert_eq!(defaults["preferences"]["skip_intros"], true);
    assert_eq!(defaults["preferences"]["skip_credits"], true);
    let mut off = defaults["preferences"].clone();
    off["skip_credits"] = json!(false);
    off["skip_intros"] = json!(false);
    let (status, saved) = request(&a, "member-token-1", "PUT", "/api/profiles/1/preferences", json!({"revision":0,"preferences":off})).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!((saved["preferences"]["skip_intros"].clone(), saved["preferences"]["skip_credits"].clone()), (json!(false), json!(false)));
    let mut older = saved["preferences"].clone();
    older.as_object_mut().unwrap().remove("skip_credits");
    let (status, kept) = request(&a, "member-token-1", "PUT", "/api/profiles/1/preferences", json!({"revision":1,"preferences":older})).await;
    assert_eq!(status, StatusCode::OK, "{kept}");
    assert_eq!((kept["preferences"]["skip_intros"].clone(), kept["preferences"]["skip_credits"].clone()), (json!(false), json!(false)));
}

#[tokio::test]
async fn subtitle_edge_and_lift_round_trip_and_survive_older_clients() {
    let a = fixture();
    let path = "/api/profiles/1/preferences";
    let look = |body: &Value| {
        let preferences = &body["preferences"];
        (preferences["subtitle_edge_style"].clone(), preferences["subtitle_lift"].clone(), preferences["subtitle_background_color"].clone())
    };
    let (status, defaults) = request(&a, "member-token-1", "GET", path, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!((defaults["preferences"]["subtitle_edge_style"].clone(), defaults["preferences"]["subtitle_lift"].clone()), (json!("auto"), json!(0)));

    let mut chosen = defaults["preferences"].clone();
    chosen["subtitle_edge_style"] = json!("shadow");
    chosen["subtitle_lift"] = json!(20);
    chosen["subtitle_background_color"] = json!("#B3000000");
    let (status, saved) = request(&a, "member-token-1", "PUT", path, json!({"revision":0,"preferences":chosen})).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let expected = (json!("shadow"), json!(20), json!("#B3000000"));
    assert_eq!(look(&saved), expected);
    assert_eq!(look(&request(&a, "member-token-1", "GET", path, Value::Null).await.1), expected);

    let mut older = saved["preferences"].clone();
    older.as_object_mut().unwrap().remove("subtitle_edge_style");
    older.as_object_mut().unwrap().remove("subtitle_lift");
    older["subtitle_font_scale"] = json!(1.25);
    let (status, kept) = request(&a, "member-token-1", "PUT", path, json!({"revision":1,"preferences":older})).await;
    assert_eq!(status, StatusCode::OK, "{kept}");
    assert_eq!(kept["preferences"]["subtitle_font_scale"], 1.25);
    assert_eq!(look(&kept), expected);

    for (key, value, refusal) in [
        ("subtitle_edge_style", json!("glow"), StatusCode::UNPROCESSABLE_ENTITY),
        ("subtitle_lift", json!(-1), StatusCode::UNPROCESSABLE_ENTITY),
        ("subtitle_lift", json!(41), StatusCode::BAD_REQUEST),
    ] {
        let mut refused = kept["preferences"].clone();
        refused[key] = value.clone();
        let (status, body) = request(&a, "member-token-1", "PUT", path, json!({"revision":2,"preferences":refused})).await;
        assert_eq!(status, refusal, "{key}={value}: {body}");
    }
    assert_eq!(look(&request(&a, "member-token-1", "GET", path, Value::Null).await.1), expected);
}

#[tokio::test]
async fn kids_policy_requires_parent_pin_and_blocks_unknown_content_and_exit() {
    let a = fixture();
    let (_, child) = request(
        &a,
        "member-token-1",
        "POST",
        "/api/profiles",
        json!({"name":"Kids"}),
    )
    .await;
    let id = child["id"].as_str().unwrap();
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "PUT",
            &format!("/api/profiles/{id}/kids"),
            json!({"enabled":true,"max_age":12})
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "PUT",
            "/api/parent/pin",
            json!({"pin":"7248"})
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "PUT",
            &format!("/api/profiles/{id}/kids"),
            json!({"enabled":true,"max_age":12})
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "POST",
            "/api/auth/profile",
            json!({"profile_id":id})
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "POST",
            "/api/streams",
            json!({"type":"movie","id":"adult","name":"Kids cartoon","contentRating":"G"})
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "POST",
            "/api/auth/profile",
            json!({"profile_id":"1"})
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "PATCH",
            "/api/profiles/1",
            json!({"name":"Changed"})
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "POST",
            "/api/parent/unlock",
            json!({"pin":"1111"})
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "POST",
            "/api/parent/unlock",
            json!({"pin":"7248"})
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "POST",
            "/api/auth/profile",
            json!({"profile_id":"1"})
        )
        .await
        .0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn a_kids_session_signs_out_and_revokes_its_own_grant_but_stays_out_of_profile_and_pin_changes() {
    let a = fixture();
    let (_, child) = request(
        &a,
        "member-token-1",
        "POST",
        "/api/profiles",
        json!({"name":"Kids"}),
    )
    .await;
    let kid = child["id"].as_str().unwrap().parse::<i64>().unwrap();
    for (method, path, body) in [
        ("PUT", "/api/parent/pin", json!({"pin":"7248"})),
        ("PUT", &format!("/api/profiles/{kid}/kids"), json!({"enabled":true,"max_age":12})),
        ("POST", "/api/auth/profile", json!({"profile_id":kid.to_string()})),
    ] {
        assert_eq!(
            request(&a, "member-token-1", method, path, body).await.0,
            StatusCode::OK,
            "{path}"
        );
    }
    {
        let db = a.db.lock().unwrap();
        for (token, session) in [("kids-tv", "kids-tv-session"), ("kids-legacy", "kids-legacy-session")] {
            db.execute("INSERT INTO auth_sessions(id,account_id,profile_id,access_hash,refresh_hash,csrf_hash,kind,origin,device_name,access_expires,refresh_expires,created_at) VALUES(?1,1,?2,?3,?4,'unused','device','tv','Living room TV',?5,?5,0)",params![session,kid,auth::hash(token),format!("{session}-refresh"),util::now()+3600]).unwrap();
        }
    }
    for token in ["member-token-1", "kids-tv"] {
        for (method, path, body) in [
            ("POST", "/api/auth/profile", json!({"profile_id":"1"})),
            ("POST", "/api/auth/password", json!({"current_password":"a-long-owner-password","new_password":"another-long-password"})),
            ("POST", "/api/auth/recovery-codes", json!({})),
            ("POST", "/api/profiles", json!({"name":"Escape"})),
        ] {
            let (status, error) = request(&a, token, method, path, body).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{token} {path}: {error}");
            assert_eq!(error["error_code"], "parent_required", "{token} {path}");
        }
        assert_eq!(
            request(&a, token, "PUT", &format!("/api/profiles/{kid}/kids"), json!({"enabled":false,"max_age":12})).await.0,
            StatusCode::FORBIDDEN,
            "{token} still needs the PIN to change the kids policy"
        );
    }
    for path in ["/api/auth/device/revoke", "/api/device/revoke-own"] {
        let (sibling_status, sibling) = request(&a, "kids-tv", "POST", path, json!({"session_id":"kids-legacy-session"})).await;
        assert_eq!(sibling_status, StatusCode::FORBIDDEN, "a kids device still cannot revoke a sibling session via {path}: {sibling}");
        assert_eq!(sibling["error_code"], "parent_required", "{path}: {sibling}");
    }
    for (token, path) in [
        ("kids-tv", "/api/device/revoke-own"),
        ("kids-legacy", "/api/auth/device/revoke"),
    ] {
        assert_eq!(
            request(&a, token, "POST", path, json!({})).await.0,
            StatusCode::OK,
            "{path}"
        );
        assert_eq!(
            request(&a, token, "GET", "/api/auth/me", Value::Null).await.0,
            StatusCode::UNAUTHORIZED,
            "{path} ends only the caller's grant"
        );
    }
    let household = || {
        let db = a.db.lock().unwrap();
        (
            db.query_row("SELECT pin_hash FROM parent_controls WHERE account_id=1", [], |row| row.get::<_, String>(0)).unwrap(),
            db.query_row("SELECT enabled FROM kids_profiles WHERE profile_id=?1", [kid], |row| row.get::<_, bool>(0)).unwrap(),
        )
    };
    let before = household();
    assert_eq!(
        request(&a, "member-token-1", "POST", "/api/auth/logout", json!({})).await.0,
        StatusCode::OK
    );
    assert_eq!(
        request(&a, "member-token-1", "GET", "/api/auth/me", Value::Null).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(household(), before, "signing out leaves the PIN and kids mode as they were");
}

#[tokio::test]
async fn kids_policy_reads_need_a_parent_grant_for_the_own_and_a_sibling_profile() {
    let a = fixture();
    let mut profiles = Vec::new();
    for name in ["Kids", "Sibling"] {
        let (status, profile) = request(
            &a,
            "member-token-1",
            "POST",
            "/api/profiles",
            json!({"name":name}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{profile}");
        profiles.push(profile["id"].as_str().unwrap().parse::<i64>().unwrap());
    }
    let (kid, sibling) = (profiles[0], profiles[1]);
    for (method, path, body) in [
        ("PUT", "/api/parent/pin".to_string(), json!({"pin":"7248"})),
        (
            "PUT",
            format!("/api/profiles/{kid}/kids"),
            json!({"enabled":true,"max_age":12}),
        ),
        (
            "POST",
            "/api/auth/profile".to_string(),
            json!({"profile_id":kid.to_string()}),
        ),
    ] {
        assert_eq!(
            request(&a, "member-token-1", method, &path, body).await.0,
            StatusCode::OK,
            "{path}"
        );
    }
    a.db.lock()
        .unwrap()
        .execute(
            "INSERT INTO auth_sessions(id,account_id,profile_id,access_hash,refresh_hash,csrf_hash,kind,origin,device_name,access_expires,refresh_expires,created_at) VALUES('kids-tv-session',1,?1,?2,'kids-tv-refresh','unused','device','tv','Kids TV',?3,?3,0)",
            params![kid, auth::hash("kids-tv"), util::now() + 3600],
        )
        .unwrap();
    for token in ["kids-tv", "member-token-1"] {
        for policy in [kid, sibling] {
            let (status, body) = request(
                &a,
                token,
                "GET",
                &format!("/api/profiles/{policy}/kids"),
                Value::Null,
            )
            .await;
            assert_eq!(
                status,
                StatusCode::FORBIDDEN,
                "{token} reads {policy} without the grant: {body}"
            );
            assert_eq!(body["error_code"], "parent_required", "{token} {policy}");
        }
    }
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "POST",
            "/api/parent/unlock",
            json!({"pin":"7248"})
        )
        .await
        .0,
        StatusCode::OK
    );
    for policy in [kid, sibling] {
        let (status, body) = request(
            &a,
            "member-token-1",
            "GET",
            &format!("/api/profiles/{policy}/kids"),
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "the parent grant reads {policy}: {body}");
        assert_eq!(body["enabled"], policy == kid);
    }
}

#[tokio::test]
async fn library_pages_and_atomic_toggle_are_profile_scoped() {
    let a = fixture();
    for id in ["c", "a", "b"] {
        let (status, _) = request(
            &a,
            "member-token-1",
            "PUT",
            "/api/profiles/1/favorites",
            json!({"id":id,"type":"movie","name":id}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }
    let (status, page) = request(
        &a,
        "member-token-1",
        "GET",
        "/api/profiles/1/favorites/page?limit=2&offset=0",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page["items"][0]["id"], "a");
    assert_eq!(page["items"].as_array().unwrap().len(), 2);
    assert_eq!(page["next_offset"], 2);
    let (_, result) = request(
        &a,
        "member-token-1",
        "POST",
        "/api/profiles/1/favorites/toggle",
        json!({"id":"a","type":"movie","name":"a"}),
    )
    .await;
    assert_eq!(result["saved"], false);
    let (_, page) = request(
        &a,
        "member-token-1",
        "GET",
        "/api/profiles/1/favorites/page?limit=2&offset=0",
        Value::Null,
    )
    .await;
    assert_eq!(page["total"], 2);
    assert_eq!(page["items"][0]["id"], "b");
    assert!(page["next_offset"].is_null());
    assert_eq!(
        request(
            &a,
            "member-token-2",
            "GET",
            "/api/profiles/1/favorites/page",
            Value::Null
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn library_corrections_update_history_and_continue_without_losing_source() {
    let a = fixture();
    let episode = json!({"record":{"identity":{"id":"opaque-episode","kind":"series","ids":[],"episode":{"order":"aired","season":2,"episode":3},"edition":null},"provider_id":"fixture","title":"Series","poster":null,"landscape":null,"position_millis":35_000,"duration_millis":100_000,"updated_at_millis":0,"completed_at_millis":null,"parent_identity":{"id":"opaque-series","kind":"series","ids":[],"episode":null,"edition":null}}});
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "PUT",
            "/api/profiles/1/progress",
            episode.clone()
        )
        .await
        .0,
        StatusCode::OK
    );
    let mut correction = json!({"id":"opaque-episode","type":"series","name":"Series","series_id":"opaque-series","season":2,"episode":3,"duration":100,"source_addon_id":"provider:1","source_fingerprint":"stable","action":"watched"});
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "PUT",
            "/api/profiles/1/progress/correct",
            correction.clone()
        )
        .await
        .0,
        StatusCode::OK
    );
    let (_, page) = request(
        &a,
        "member-token-1",
        "GET",
        "/api/profiles/1/progress/page?limit=20",
        Value::Null,
    )
    .await;
    assert_eq!(page["items"][0]["position"], 100.0);
    assert_eq!(page["items"][0]["series_id"], "opaque-series");
    assert_eq!(page["items"][0]["source_fingerprint"], "stable");
    correction["action"] = json!("unwatched");
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "PUT",
            "/api/profiles/1/progress/correct",
            correction.clone()
        )
        .await
        .0,
        StatusCode::OK
    );
    let (_, queue) = request(
        &a,
        "member-token-1",
        "GET",
        "/api/profiles/1/continue",
        Value::Null,
    )
    .await;
    assert_eq!(queue["entries"][0]["record"]["identity"]["id"], "opaque-episode");
    assert_eq!(queue["entries"][0]["record"]["position_millis"], 0);
    correction["action"] = json!("position");
    correction["position"] = json!(24.0);
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "PUT",
            "/api/profiles/1/progress/correct",
            correction.clone()
        )
        .await
        .0,
        StatusCode::OK
    );
    let (_, page) = request(
        &a,
        "member-token-1",
        "GET",
        "/api/profiles/1/progress/page?limit=20",
        Value::Null,
    )
    .await;
    assert_eq!(page["items"][0]["position"], 24.0);
    correction["position"] = json!(200.0);
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "PUT",
            "/api/profiles/1/progress/correct",
            correction.clone()
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        request(
            &a,
            "member-token-2",
            "PUT",
            "/api/profiles/1/progress/correct",
            correction
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn episode_history_is_scoped_to_the_open_series() {
    let a = fixture();
    for (id, series) in [("a:1", "a"), ("b:1", "b")] {
        assert_eq!(request(&a,"member-token-1","PUT","/api/profiles/1/progress",json!({"record":{"identity":{"id":id,"kind":"series","ids":[],"episode":{"order":"aired","season":1,"episode":1},"edition":null},"provider_id":"fixture","title":series,"poster":null,"landscape":null,"position_millis":20_000,"duration_millis":20_000,"updated_at_millis":0,"completed_at_millis":null,"parent_identity":{"id":series,"kind":"series","ids":[],"episode":null,"edition":null}}})).await.0,StatusCode::OK);
    }
    let (status, items) = request(
        &a,
        "member-token-1",
        "GET",
        "/api/profiles/1/progress/series?series_id=a",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(items.as_array().unwrap().len(), 1);
    assert_eq!(items[0]["id"], "a:1");
}

#[tokio::test]
async fn manual_watched_does_not_invent_an_episode_duration() {
    let a = fixture();
    let item = json!({"id":"unknown-duration","type":"series","name":"Show","series_id":"show","season":1,"episode":1,"action":"watched"});
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "PUT",
            "/api/profiles/1/progress/correct",
            item
        )
        .await
        .0,
        StatusCode::OK
    );
    let (_, history) = request(
        &a,
        "member-token-1",
        "GET",
        "/api/profiles/1/progress/page",
        Value::Null,
    )
    .await;
    assert_eq!(history["items"][0]["duration"], 0.0);
    assert_eq!(history["items"][0]["watched"], true);
    let (_, queue) = request(
        &a,
        "member-token-1",
        "GET",
        "/api/profiles/1/continue",
        Value::Null,
    )
    .await;
    assert_eq!(queue["entries"][0]["status"], "Pending");
    assert_eq!(request(&a,"member-token-1","PUT","/api/profiles/1/progress",json!({"record":{"identity":{"id":"unknown-duration","kind":"series","ids":[],"episode":{"order":"aired","season":1,"episode":1},"edition":null},"provider_id":"fixture","title":"Show","poster":null,"landscape":null,"position_millis":10_000,"duration_millis":100_000,"updated_at_millis":0,"completed_at_millis":null,"parent_identity":{"id":"show","kind":"series","ids":[],"episode":null,"edition":null}}})).await.0,StatusCode::OK);
    let (_, history) = request(
        &a,
        "member-token-1",
        "GET",
        "/api/profiles/1/progress/page",
        Value::Null,
    )
    .await;
    assert_eq!(history["items"][0]["watched"], false);
}

#[tokio::test]
async fn home_favorites_page_does_not_let_live_channels_hide_saved_movies() {
    let a = fixture();
    for (id, kind, name) in [
        ("channel", "live", "A channel"),
        ("movie", "movie", "Z movie"),
    ] {
        assert_eq!(
            request(
                &a,
                "member-token-1",
                "PUT",
                "/api/profiles/1/favorites",
                json!({"id":id,"type":kind,"name":name})
            )
            .await
            .0,
            StatusCode::OK
        );
    }
    let (_, page) = request(
        &a,
        "member-token-1",
        "GET",
        "/api/profiles/1/favorites/page?limit=1&exclude_live=true",
        Value::Null,
    )
    .await;
    assert_eq!(page["items"][0]["id"], "movie");
    assert_eq!(page["total"], 1);
}

#[tokio::test]
async fn playback_after_a_correction_becomes_the_current_episode_immediately() {
    let a = fixture();
    for _ in 0..3 {
        assert_eq!(request(&a,"member-token-1","PUT","/api/profiles/1/progress/correct",json!({"id":"ep1","type":"series","name":"Show","series_id":"show","season":1,"episode":1,"action":"watched"})).await.0,StatusCode::OK);
    }
    assert_eq!(request(&a,"member-token-1","PUT","/api/profiles/1/progress",json!({"record":{"identity":{"id":"ep2","kind":"series","ids":[],"episode":{"order":"aired","season":1,"episode":2},"edition":null},"provider_id":"fixture","title":"Show","poster":null,"landscape":null,"position_millis":5_000,"duration_millis":100_000,"updated_at_millis":0,"completed_at_millis":null,"parent_identity":{"id":"show","kind":"series","ids":[],"episode":null,"edition":null}}})).await.0,StatusCode::OK);
    let (_, queue) = request(
        &a,
        "member-token-1",
        "GET",
        "/api/profiles/1/continue",
        Value::Null,
    )
    .await;
    assert_eq!(queue["entries"][0]["record"]["identity"]["id"], "ep2");
}

async fn kids_metadata_fixture() -> (App, tokio::task::JoinHandle<()>) {
    let mut a = fixture();
    a.addons.allow_test_loopback = true;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let service = Router::new().route(
        "/meta/:kind/:id",
        get(|Path((kind, id)): Path<(String, String)>| async move {
            let id = id.trim_end_matches(".json");
            let mut meta = json!({"id":id,"type":kind,"name":format!("Trusted {id}")});
            if id == "mixed" {
                meta["contentRating"] = json!("TV-Y");
                meta["videos"] = json!([
                    {"id":"mixed-safe","season":1,"episode":1,"title":"Allowed"},
                    {"id":"mixed-adult","season":1,"episode":2,"title":"Adult","contentRating":"TV-MA"},
                    {"id":"mixed-older","season":1,"episode":3,"title":"Older","contentRating":"TV-14"},
                    {"id":"mixed-conflict","season":1,"episode":4,"title":"Conflicting","contentRating":"TV-Y","certification":"R"},
                    {"id":"episode-one","season":1,"episode":5,"title":"Ambiguous"}
                ]);
            }
            if id == "large" {
                meta["contentRating"] = json!("TV-Y");
                meta["videos"] = json!((0..2000).map(|n|json!({"id":format!("large-{n}"),"season":1,"episode":n+1,"title":format!("Episode {n}"),"description":"x".repeat(512),"contentRating":"TV-Y"})).collect::<Vec<_>>());
            }
            if id == "safe" || id == "series" {
                meta["contentRating"] = json!("TV-Y");
            }
            if id == "adult" || id == "adultseries" {
                meta["contentRating"] = json!("TV-MA");
            }
            if id == "conflict" {
                meta["contentRating"] = json!("TV-Y");
                meta["certification"] = json!("R");
            }
            if id == "series" || id == "adultseries" {
                meta["videos"] =
                    json!([{"id":"episode-one","season":1,"episode":1,"title":"Episode one"}]);
            }
            axum::Json(json!({"meta":meta}))
        }),
    );
    let metas = move |axum::extract::Path((kind, _)): axum::extract::Path<(String, String)>| {
        let metas = if kind == "series" {
            json!({"metas":[{"id":"safe","type":"series","name":"Trusted safe series","contentRating":"TV-Y"},{"id":"unknown","type":"series","name":"Unknown series"},{"id":"adult","type":"series","name":"Adult series","contentRating":"TV-MA"}]})
        } else {
            json!({"metas":[{"id":"safe","type":"movie","name":"Trusted safe","contentRating":"TV-Y"},{"id":"unknown","type":"movie","name":"Unknown"},{"id":"adult","type":"movie","name":"Adult","contentRating":"TV-MA"}]})
        };
        async move { axum::Json(metas) }
    };
    let service = service
        .route("/catalog/:kind/:catalog/:extra", get(metas))
        .route("/catalog/:kind/:catalog", get(metas));
    let task = crate::test_support::spawn(async move { axum::serve(listener, service).await.unwrap() });
    {
        let db = a.db.lock().unwrap();
        db.execute("INSERT INTO addons(account_id,name,manifest_url,manifest) VALUES(1,'Fixture',?1,?2)",params![format!("http://{address}/manifest.json"),json!({"id":"fixture","name":"Fixture","resources":["meta","catalog"],"types":["movie","series"],"catalogs":[{"id":"top","type":"movie"},{"id":"top-series","type":"series"},{"id":"search","type":"movie","extra":[{"name":"search","isRequired":true}]}]}).to_string()]).unwrap();
        let hash = format!("{:x}", Sha256::digest(b"parent-token"));
        db.execute("INSERT INTO auth_sessions(id,account_id,access_hash,refresh_hash,csrf_hash,profile_id,kind,device_name,access_expires,refresh_expires,created_at) VALUES('parent',1,?1,'parent-refresh','unused',1,'browser','parent',?2,?2,0)",params![hash,util::now()+3600]).unwrap();
    }
    crate::test_support::encrypt_fixture_sources(&a);
    (a, task)
}
#[tokio::test]
async fn kids_library_uses_trusted_ratings_approvals_and_exact_episode_membership() {
    let (a, task) = kids_metadata_fixture().await;
    let (_, child) = request(
        &a,
        "parent-token",
        "POST",
        "/api/profiles",
        json!({"name":"Kids"}),
    )
    .await;
    let id = child["id"].as_str().unwrap();
    assert_eq!(
        request(
            &a,
            "parent-token",
            "PUT",
            "/api/parent/pin",
            json!({"pin":"7248"})
        )
        .await
        .0,
        StatusCode::OK
    );
    for (kind, title) in [
        ("movie", "safe"),
        ("movie", "unknown"),
        ("movie", "conflict"),
        ("movie", "adult"),
        ("series", "series"),
    ] {
        assert_eq!(
            request(
                &a,
                "parent-token",
                "GET",
                &format!("/api/meta/{kind}/{title}"),
                Value::Null
            )
            .await
            .0,
            StatusCode::OK
        );
    }
    request(
        &a,
        "member-token-1",
        "POST",
        "/api/auth/profile",
        json!({"profile_id":id}),
    )
    .await;
    let (_, parent_discover) = request(
        &a,
        "parent-token",
        "GET",
        "/api/discover?type=movie",
        Value::Null,
    )
    .await;
    assert_eq!(parent_discover["cards"].as_array().unwrap().len(), 3);
    for card in parent_discover["cards"].as_array().unwrap() {
        let id = card["identity"]["id"].as_str().unwrap();
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        query.append_pair("card", &card.to_string());
        let (status, _) = request(
            &a,
            "parent-token",
            "GET",
            &format!("/api/meta/movie/{id}?{}", query.finish()),
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }
    for title in ["safe", "adult", "unknown"] {
        request(
            &a,
            "member-token-1",
            "PUT",
            &format!("/api/profiles/{id}/favorites"),
            json!({"id":title,"type":"movie","name":"Untrusted label"}),
        )
        .await;
    }
    assert_eq!(
        request(
            &a,
            "parent-token",
            "PUT",
            &format!("/api/profiles/{id}/kids"),
            json!({"enabled":true,"max_age":12})
        )
        .await
        .0,
        StatusCode::OK
    );
    let (_, discover) = request(
        &a,
        "member-token-1",
        "GET",
        "/api/discover?type=movie",
        Value::Null,
    )
    .await;
    assert_eq!(
        discover["cards"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["identity"]["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["safe"]
    );
    let (_, favorites) = request(
        &a,
        "member-token-1",
        "GET",
        &format!("/api/profiles/{id}/favorites/page?limit=1"),
        Value::Null,
    )
    .await;
    assert_eq!(favorites["total"], 1);
    assert_eq!(favorites["items"][0]["name"], "Trusted safe");
    assert!(favorites["next_offset"].is_null());
    for (path, body) in [
        (
            "/api/streams".to_string(),
            json!({"id":"adult","type":"movie","name":"safe","contentRating":"TV-Y"}),
        ),
        (
            "/api/streams".to_string(),
            json!({"id":"unknown-episode","type":"series","series_id":"series","season":1,"episode":1,"name":"safe"}),
        ),
        (
            format!("/api/profiles/{id}/progress/correct"),
            json!({"id":"unknown-episode","type":"series","series_id":"series","name":"safe","action":"watched"}),
        ),
    ] {
        let method = if path.ends_with("correct") {
            "PUT"
        } else {
            "POST"
        };
        assert_eq!(
            request(&a, "member-token-1", method, &path, body).await.0,
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "GET",
            "/api/meta/movie/adult",
            Value::Null
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        request(&a, "member-token-1", "GET", "/api/addons", Value::Null)
            .await
            .1["error_code"],
        "parent_required"
    );
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "POST",
            "/api/auth/recovery-codes",
            json!({})
        )
        .await
        .1["error_code"],
        "parent_required"
    );
    assert_eq!(
        request(
            &a,
            "parent-token",
            "POST",
            &format!("/api/profiles/{id}/approvals"),
            json!({"id":"adult","type":"movie","approved":true,"contentRating":"G"})
        )
        .await
        .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let (_, unknown_card) = request(
        &a,
        "parent-token",
        "GET",
        "/api/meta/movie/unknown",
        Value::Null,
    )
    .await;
    assert_eq!(
        request(
            &a,
            "parent-token",
            "POST",
            &format!("/api/profiles/{id}/approvals"),
            json!({"id":"unknown","type":"movie","approved":true,"card":unknown_card["item"]})
        )
        .await
        .0,
        StatusCode::OK
    );
    let mut unknown_query = url::form_urlencoded::Serializer::new(String::new());
    unknown_query.append_pair(
        "metadata_origin",
        &unknown_card["item"]["metadata_origin"].to_string(),
    );
    unknown_query.append_pair("card", &unknown_card["item"].to_string());
    let (_, member_unknown) = request(
        &a,
        "member-token-1",
        "GET",
        &format!("/api/meta/movie/unknown?{}", unknown_query.finish()),
        Value::Null,
    )
    .await;
    assert_eq!(member_unknown["item"]["title"], "Trusted unknown");
    assert_eq!(request(&a,"member-token-1","PUT",&format!("/api/profiles/{id}/progress/correct"),json!({"id":"episode-one","type":"series","series_id":"adultseries","name":"Adult spoof","action":"watched"})).await.0,StatusCode::OK);
    let (_, history) = request(
        &a,
        "member-token-1",
        "GET",
        &format!("/api/profiles/{id}/progress/series?series_id=series"),
        Value::Null,
    )
    .await;
    assert_eq!(history[0]["series_id"], "series");
    let (_, series_card) = request(
        &a,
        "parent-token",
        "GET",
        "/api/meta/series/series",
        Value::Null,
    )
    .await;
    assert_eq!(
        request(
            &a,
            "parent-token",
            "POST",
            &format!("/api/profiles/{id}/approvals"),
            json!({"id":"series","type":"series","approved":true,"card":series_card["item"]})
        )
        .await
        .0,
        StatusCode::OK
    );
    let (status, old_job) = request(
        &a,
        "member-token-1",
        "POST",
        "/api/streams",
        json!({"id":"episode-one","type":"series"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        request(
            &a,
            "parent-token",
            "GET",
            "/api/meta/series/adultseries",
            Value::Null
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "GET",
            &format!(
                "/api/streams/{}?after=0",
                old_job["id"].as_str().unwrap()
            ),
            Value::Null
        )
        .await
        .1["error_code"],
        "profile_policy_changed"
    );
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "POST",
            "/api/streams",
            json!({"id":"episode-one","type":"series"})
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "GET",
            &format!("/api/profiles/{id}/progress/page"),
            Value::Null
        )
        .await
        .1["total"],
        0
    );
    task.abort();
}

#[tokio::test]
async fn parent_pin_rotation_invalidates_grants_and_attempts_are_rate_limited() {
    let a = fixture();
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "PUT",
            "/api/parent/pin",
            json!({"pin":"7248"})
        )
        .await
        .0,
        StatusCode::OK
    );
    let (unlock, rotate) = tokio::join!(
        request(
            &a,
            "member-token-1",
            "POST",
            "/api/parent/unlock",
            json!({"pin":"7248"})
        ),
        request(
            &a,
            "member-token-1",
            "PUT",
            "/api/parent/pin",
            json!({"pin":"9632","current_pin":"7248"})
        )
    );
    assert_eq!(rotate.0, StatusCode::OK);
    assert!([StatusCode::OK, StatusCode::FORBIDDEN].contains(&unlock.0));
    let (_, status) = request(
        &a,
        "member-token-1",
        "GET",
        "/api/parent/status",
        Value::Null,
    )
    .await;
    assert_eq!(status["unlocked"], false);
    assert_eq!(status["pin_configured"], true);
    assert!(!status.to_string().contains("argon2"));
    assert!(!status.to_string().contains("9632"));
    assert_eq!(
        request(
            &a,
            "member-token-2",
            "POST",
            "/api/parent/unlock",
            json!({"pin":"9632"})
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    for _ in 0..5 {
        assert_eq!(
            request(
                &a,
                "member-token-1",
                "POST",
                "/api/parent/unlock",
                json!({"pin":"0000"})
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "POST",
            "/api/parent/unlock",
            json!({"pin":"9632"})
        )
        .await
        .0,
        StatusCode::TOO_MANY_REQUESTS
    );
}
#[tokio::test]
async fn kids_policy_changes_revoke_already_issued_resources() {
    let (a, task) = kids_metadata_fixture().await;
    let (_, child) = request(
        &a,
        "parent-token",
        "POST",
        "/api/profiles",
        json!({"name":"Kids"}),
    )
    .await;
    let id = child["id"].as_str().unwrap();
    request(
        &a,
        "parent-token",
        "PUT",
        "/api/parent/pin",
        json!({"pin":"7248"}),
    )
    .await;
    request(
        &a,
        "parent-token",
        "GET",
        "/api/meta/movie/safe",
        Value::Null,
    )
    .await;
    request(
        &a,
        "parent-token",
        "PUT",
        &format!("/api/profiles/{id}/kids"),
        json!({"enabled":true,"max_age":12}),
    )
    .await;
    request(
        &a,
        "member-token-1",
        "POST",
        "/api/auth/profile",
        json!({"profile_id":id}),
    )
    .await;
    let observed = a.db.lock().unwrap().query_row("SELECT age,conflict FROM kids_media WHERE account_id=1 AND kind='movie' AND id='safe'",[],|row|Ok((row.get::<_,Option<i64>>(0)?,row.get::<_,bool>(1)?))).optional().unwrap();
    assert_eq!(observed,Some((Some(0),false)),"the parent metadata observation must seed the legacy allowed-title proof");
    let (status, job) = request(
        &a,
        "member-token-1",
        "POST",
        "/api/streams",
        json!({"type":"movie","id":"safe"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{job}");
    let job_id = job["id"].as_str().unwrap();
    request(
        &a,
        "parent-token",
        "PUT",
        &format!("/api/profiles/{id}/kids"),
        json!({"enabled":true,"max_age":7}),
    )
    .await;
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "GET",
            &format!("/api/streams/{job_id}?after=0"),
            Value::Null
        )
        .await
        .1["error_code"],
        "profile_policy_changed"
    );
    task.abort();
}

#[tokio::test]
async fn kids_large_series_preserves_parent_response_and_exact_bounded_episode_membership() {
    let (a, task) = kids_metadata_fixture().await;
    let (status, original) = request(
        &a,
        "parent-token",
        "GET",
        "/api/meta/series/large",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(original["episodes"].as_array().unwrap().len(), 24);
    assert_eq!(
        original["episodes"][23]["description"]
            .as_str()
            .unwrap()
            .len(),
        512
    );
    let mut scoped_query = url::form_urlencoded::Serializer::new(String::new());
    scoped_query.append_pair("card", &original["item"].to_string());
    let (status, _) = request(
        &a,
        "parent-token",
        "GET",
        &format!("/api/meta/series/large?{}", scoped_query.finish()),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    request(
        &a,
        "parent-token",
        "PUT",
        "/api/parent/pin",
        json!({"pin":"7248"}),
    )
    .await;
    let (_, child) = request(
        &a,
        "parent-token",
        "POST",
        "/api/profiles",
        json!({"name":"Small"}),
    )
    .await;
    let id = child["id"].as_str().unwrap();
    assert_eq!(
        request(
            &a,
            "parent-token",
            "PUT",
            &format!("/api/profiles/{id}/kids"),
            json!({"enabled":true,"max_age":7})
        )
        .await
        .0,
        StatusCode::OK
    );
    request(
        &a,
        "member-token-1",
        "POST",
        "/api/auth/profile",
        json!({"profile_id":id}),
    )
    .await;
    let (status, parent_series) = request(
        &a,
        "parent-token",
        "GET",
        "/api/discover?type=series",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(parent_series["cards"].as_array().unwrap().len(), 3);
    for card in parent_series["cards"].as_array().unwrap() {
        let id = card["identity"]["id"].as_str().unwrap();
        let kind = card["identity"]["kind"].as_str().unwrap();
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        query.append_pair("card", &card.to_string());
        let (status, _) = request(
            &a,
            "parent-token",
            "GET",
            &format!("/api/meta/{kind}/{id}?{}", query.finish()),
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }
    let (status, page) = request(
        &a,
        "member-token-1",
        "GET",
        "/api/discover?type=series",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page["cards"].as_array().unwrap().len(), 1);
    assert!(page["cards"][0]["parent_identity"].is_null());
    let mut large_query = url::form_urlencoded::Serializer::new(String::new());
    large_query.append_pair(
        "metadata_origin",
        &original["item"]["metadata_origin"].to_string(),
    );
    large_query.append_pair("card", &original["item"].to_string());
    let (status, meta) = request(
        &a,
        "member-token-1",
        "GET",
        &format!("/api/meta/series/large?{}", large_query.finish()),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(meta["episodes"].as_array().unwrap().len(), 24);
    assert!(meta["episodes"][0]["description"].is_string());
    for (episode, expected) in [
        ("large-1999", StatusCode::OK),
        ("large-2000", StatusCode::CONFLICT),
    ] {
        assert_eq!(request(&a,"member-token-1","PUT",&format!("/api/profiles/{id}/progress"),json!({"record":{"identity":{"id":episode,"kind":"series","ids":[],"episode":{"order":"aired","season":1,"episode":2000},"edition":null},"provider_id":"stremio","title":episode,"poster":null,"landscape":null,"position_millis":1_000,"duration_millis":100_000,"updated_at_millis":0,"completed_at_millis":null,"metadata_origin":original["item"]["metadata_origin"],"parent_identity":{"id":"large","kind":"series","ids":[],"episode":null,"edition":null}}})).await.0,expected);
    }
    task.abort();
}

#[tokio::test]
async fn parent_title_search_uses_server_ids_and_requires_parent_authority() {
    let (a, task) = kids_metadata_fixture().await;
    let (status, result) = request(
        &a,
        "parent-token",
        "GET",
        "/api/parent/search?query=Trusted",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rows = result["rows"].as_array().unwrap();
    let addon_row = rows
        .iter()
        .find(|row| row["addon_id"] == 1)
        .expect("addon search row");
    let items = addon_row["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["card"]["identity"]["id"], "safe");
    assert!(items[0]["approval_supported"].is_boolean());
    assert_eq!(
        request(
            &a,
            "parent-token",
            "GET",
            "/api/parent/search?query=",
            Value::Null
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    let (status, pin) = request(
        &a,
        "parent-token",
        "PUT",
        "/api/parent/pin",
        json!({"pin":"7248"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "set parent PIN: {pin}");
    let (status, kids) = request(
        &a,
        "parent-token",
        "PUT",
        "/api/profiles/1/kids",
        json!({"enabled":true,"max_age":7}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "enable kids profile: {kids}");
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "GET",
            "/api/parent/search?query=Trusted",
            Value::Null,
        )
        .await
        .1["error_code"],
        "parent_required"
    );
    task.abort();
}

#[tokio::test]
async fn kids_mixed_series_details_omit_every_episode_disallowed_by_sources() {
    let (a, task) = kids_metadata_fixture().await;
    let mut parent_cards = std::collections::HashMap::new();
    for title in ["series", "mixed"] {
        let (status, details) = request(
            &a,
            "parent-token",
            "GET",
            &format!("/api/meta/series/{title}"),
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        parent_cards.insert(title.to_string(), details["item"].clone());
    }
    let (status, pin) = request(
        &a,
        "parent-token",
        "PUT",
        "/api/parent/pin",
        json!({"pin":"7248"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "set parent PIN: {pin}");
    let (status, child) = request(
        &a,
        "parent-token",
        "POST",
        "/api/profiles",
        json!({"name":"Small"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create child profile: {child}");
    let id = child["id"].as_str().unwrap();
    let (status, kids) = request(
        &a,
        "parent-token",
        "PUT",
        &format!("/api/profiles/{id}/kids"),
        json!({"enabled":true,"max_age":7}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "enable kids profile: {kids}");
    let (status, selected) = request(
        &a,
        "member-token-1",
        "POST",
        "/api/auth/profile",
        json!({"profile_id":id}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "select child profile: {selected}");
    for title in ["series", "mixed"] {
        let card = parent_cards.get(title).unwrap();
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        query.append_pair("card", &card.to_string());
        let (status, _) = request(
            &a,
            "parent-token",
            "GET",
            &format!("/api/meta/series/{title}?{}", query.finish()),
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }
    let mixed_card = parent_cards.get("mixed").unwrap();
    let mut mixed_query = url::form_urlencoded::Serializer::new(String::new());
    mixed_query.append_pair(
        "metadata_origin",
        &mixed_card["metadata_origin"].to_string(),
    );
    mixed_query.append_pair("card", &mixed_card.to_string());
    let (status, details) = request(
        &a,
        "member-token-1",
        "GET",
        &format!("/api/meta/series/mixed?{}", mixed_query.finish()),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        details["episodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["identity"]["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["mixed-safe"]
    );
    for episode in [
        "mixed-adult",
        "mixed-older",
        "episode-one",
    ] {
        assert_eq!(
            request(
                &a,
                "member-token-1",
                "POST",
                "/api/streams",
                json!({"type":"series","id":episode,"series_id":"mixed"})
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "POST",
            "/api/streams",
            json!({"type":"series","id":"mixed-conflict","series_id":"mixed"})
        )
        .await
        .0,
        StatusCode::OK
    );
    let (_, original) = request(
        &a,
        "parent-token",
        "GET",
        "/api/meta/series/mixed",
        Value::Null,
    )
    .await;
    assert_eq!(original["episodes"].as_array().unwrap().len(), 5);
    task.abort();
}

#[tokio::test]
async fn parent_approval_cap_is_idempotent_and_legacy_overflow_remains_revocable() {
    let (a, task) = kids_metadata_fixture().await;
    {
        let mut db = a.db.lock().unwrap();
        let tx = db.transaction().unwrap();
        for n in 0..501 {
            tx.execute(
                "INSERT INTO kids_approvals(profile_id,kind,id) VALUES(1,'movie',?1)",
                [format!("title-{n:03}")],
            )
            .unwrap();
        }
        tx.commit().unwrap();
    }
    let (_, first) = request(
        &a,
        "parent-token",
        "GET",
        "/api/profiles/1/approvals",
        Value::Null,
    )
    .await;
    assert_eq!(first["items"].as_array().unwrap().len(), 500);
    let (_, last) = request(
        &a,
        "parent-token",
        "GET",
        "/api/profiles/1/approvals?offset=500",
        Value::Null,
    )
    .await;
    assert_eq!(last["items"].as_array().unwrap().len(), 1);
    assert_eq!(last["items"][0]["id"], "title-500");
    assert_eq!(
        request(
            &a,
            "parent-token",
            "POST",
            "/api/profiles/1/approvals",
            json!({"id":"title-500","type":"movie","approved":false})
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        request(
            &a,
            "parent-token",
            "POST",
            "/api/profiles/1/approvals",
            json!({"id":"new-title","type":"movie","approved":true})
        )
        .await
        .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        request(
            &a,
            "parent-token",
            "POST",
            "/api/profiles/1/approvals",
            json!({"id":"title-000","type":"movie","approved":true})
        )
        .await
        .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    task.abort();
}

#[tokio::test]
async fn device_profile_management_preserves_household_boundaries() {
    let a = fixture();
    a.db.lock()
        .unwrap()
        .execute("UPDATE auth_sessions SET kind='device' WHERE id='s1'", [])
        .unwrap();
    let (status, created) = request(
        &a,
        "member-token-1",
        "POST",
        "/api/profiles",
        json!({"name":"TV profile","avatar_id":"zayne"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let id = created["id"].as_str().unwrap();
    let (_, me) = request(&a, "member-token-1", "GET", "/api/auth/me", Value::Null).await;
    assert_eq!(me["can_create_profile"], true);
    assert_eq!(me["can_manage_profiles"], true);
    assert_eq!(me["capabilities"]["manage_profiles"], true);
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "DELETE",
            "/api/profiles/1",
            Value::Null
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let (_, foreign) = request(
        &a,
        "member-token-2",
        "POST",
        "/api/profiles",
        json!({"name":"Other household"}),
    )
    .await;
    let foreign_id = foreign["id"].as_str().unwrap();
    for method in ["PATCH", "DELETE"] {
        assert_eq!(
            request(
                &a,
                "member-token-1",
                method,
                &format!("/api/profiles/{foreign_id}"),
                json!({"name":"Forbidden"})
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "GET",
            "/api/auth/accounts",
            Value::Null
        )
        .await
        .0,
        StatusCode::OK
    );
    let (_, edited) = request(
        &a,
        "member-token-1",
        "PATCH",
        &format!("/api/profiles/{id}"),
        json!({"name":"Renamed","avatar_id":"initial-pink"}),
    )
    .await;
    assert_eq!(edited["id"], created["id"]);
    assert_eq!(edited["name"], "Renamed");
    assert_eq!(edited["avatar_id"], "initial-pink");
    let (status, catalog) = request(
        &a,
        "member-token-1",
        "PATCH",
        &format!("/api/profiles/{id}"),
        json!({"avatar_style":"animal-friends","avatar_choice":12}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{catalog}");
    assert_eq!(catalog["avatar_style"], "animal-friends");
    assert_eq!(catalog["avatar_choice"], 12);
    assert_eq!(catalog["avatar_id"], Value::Null);
    let (_, me) = request(&a, "member-token-1", "GET", "/api/auth/me", Value::Null).await;
    let account = me["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == created["id"])
        .unwrap();
    assert_eq!(account["avatar_url"], catalog["avatar_url"]);
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "POST",
            "/api/auth/profile",
            json!({"profile_id":id})
        )
        .await
        .0,
        StatusCode::OK
    );
    let mut selected = a.clone();
    selected.principal = Some(auth::Principal::Account {
        account_id: 1,
        role: "device".into(),
        profile_id: Some(id.parse().unwrap()),
        session_id: Some("s1".into()),
    });
    selected.own_resource("playback", "removed-device-profile");
    let stale = selected.request_lease();
    let mut other = a.clone();
    other.principal = Some(auth::Principal::Account {
        account_id: 2,
        role: "member".into(),
        profile_id: None,
        session_id: Some("s2".into()),
    });
    other.own_resource("playback", "other-viewer");
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "DELETE",
            &format!("/api/profiles/{id}"),
            Value::Null
        )
        .await
        .0,
        StatusCode::OK
    );
    assert!(stale.validate(&a.db.lock().unwrap()).is_err());
    assert!(a
        .resource_lease("playback", "removed-device-profile")
        .is_none());
    assert!(a.resource_lease("playback", "other-viewer").is_some());
    let (status, me) = request(&a, "member-token-1", "GET", "/api/auth/me", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert!(me["profile_id"].is_null());
    assert_eq!(me["role"], "owner");
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "POST",
            "/api/auth/profile",
            json!({"profile_id":"1"})
        )
        .await
        .0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn device_profile_mutations_require_live_parent_grant_and_lease() {
    let a = fixture();
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "PUT",
            "/api/parent/pin",
            json!({"pin":"7248"})
        )
        .await
        .0,
        StatusCode::OK
    );
    let (_, child) = request(
        &a,
        "member-token-1",
        "POST",
        "/api/profiles",
        json!({"name":"Kids"}),
    )
    .await;
    let id = child["id"].as_str().unwrap();
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "PUT",
            &format!("/api/profiles/{id}/kids"),
            json!({"enabled":true,"max_age":7})
        )
        .await
        .0,
        StatusCode::OK
    );
    a.db.lock()
        .unwrap()
        .execute(
            "UPDATE auth_sessions SET kind='device',profile_id=?1 WHERE id='s1'",
            [id],
        )
        .unwrap();
    for (method, path, body) in [
        (
            "POST",
            "/api/profiles".to_string(),
            json!({"name":"Escape"}),
        ),
        (
            "PATCH",
            "/api/profiles/1".to_string(),
            json!({"name":"Escape"}),
        ),
        ("DELETE", format!("/api/profiles/{id}"), Value::Null),
    ] {
        let (status, body) = request(&a, "member-token-1", method, &path, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body["error_code"], "parent_required");
    }
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "POST",
            "/api/parent/unlock",
            json!({"pin":"7248"})
        )
        .await
        .0,
        StatusCode::OK
    );
    let (status, created) = request(
        &a,
        "member-token-1",
        "POST",
        "/api/profiles",
        json!({"name":"Parent created"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let target = created["id"].as_str().unwrap();
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "PATCH",
            &format!("/api/profiles/{target}"),
            json!({"name":"Parent edited"})
        )
        .await
        .0,
        StatusCode::OK
    );
    let mut scoped = a.clone();
    scoped.principal = Some(auth::Principal::Account {
        account_id: 1,
        role: "device".into(),
        profile_id: Some(id.parse().unwrap()),
        session_id: Some("s1".into()),
    });
    let lease = scoped.request_lease();
    let scoped = scoped.with_lease(lease);
    a.db.lock()
        .unwrap()
        .execute("UPDATE parent_grants SET expires=0", [])
        .unwrap();
    assert!(
        create_profile(State(scoped.clone()), axum::Json(json!({"name":"Expired"})))
            .await
            .is_err()
    );
    assert!(update_profile(
        State(scoped.clone()),
        Path(target.parse().unwrap()),
        axum::Json(json!({"name":"Expired"}))
    )
    .await
    .is_err());
    assert!(delete_profile_authenticated(
        State(a.clone()),
        Extension(scoped.request_lease()),
        Path(target.parse().unwrap())
    )
    .await
    .is_err());
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "POST",
            "/api/parent/unlock",
            json!({"pin":"7248"})
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "DELETE",
            &format!("/api/profiles/{target}"),
            Value::Null
        )
        .await
        .0,
        StatusCode::OK
    );
    a.db.lock()
        .unwrap()
        .execute("UPDATE auth_sessions SET profile_id=1 WHERE id='s1'", [])
        .unwrap();
    assert!(
        create_profile(State(scoped.clone()), axum::Json(json!({"name":"Stale"})))
            .await
            .is_err()
    );
    assert!(update_profile(
        State(scoped.clone()),
        Path(1),
        axum::Json(json!({"name":"Stale"}))
    )
    .await
    .is_err());
    assert!(delete_profile_authenticated(
        State(a.clone()),
        Extension(scoped.request_lease()),
        Path(id.parse().unwrap())
    )
    .await
    .is_err());
}


#[tokio::test]
async fn device_token_poll_reports_denied_and_expired_codes_on_the_wire() {
    let a = fixture();
    for (user_code, secret, expires) in [
        ("00000011", "denied-device-secret", util::now() + 600),
        ("00000012", "expired-device-secret", util::now() - 1),
    ] {
        a.db.lock().unwrap().execute(
            "INSERT INTO auth_pairings(code_hash,device_hash,device_name,expires) VALUES(?1,?2,'Wire TV',?3)",
            params![auth::hash(user_code), auth::hash(secret), expires],
        ).unwrap();
    }
    let poll = |secret: &'static str| {
        let a = a.clone();
        async move {
            request(
                &a,
                "",
                "POST",
                "/api/auth/device/token",
                json!({"device_code":secret}),
            )
            .await
        }
    };
    let (status, body) = poll("denied-device-secret").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "authorization_pending");
    assert_eq!(body["error_code"], "authorization_pending");
    assert_eq!(
        request(
            &a,
            "member-token-2",
            "POST",
            "/api/auth/device/deny",
            json!({"user_code":"00000011"})
        )
        .await
        .0,
        StatusCode::OK
    );
    let (status, body) = poll("denied-device-secret").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "access_denied");
    assert_eq!(body["error_code"], "access_denied");
    let (status, body) = poll("expired-device-secret").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "expired_token");
    assert_eq!(body["error_code"], "expired_token");
}

#[tokio::test]
async fn parent_pin_cpu_budget_is_scoped_to_each_app() {
    let busy = fixture();
    let other = fixture();
    let held = busy
        .pin_cpu_gate
        .clone()
        .acquire_many_owned(kids::PIN_CPU_PERMITS as u32)
        .await
        .expect("PIN budget permits");
    let (status, body) = request(
        &busy,
        "member-token-1",
        "PUT",
        "/api/parent/pin",
        json!({"pin":"7248"}),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::TOO_MANY_REQUESTS,
        "exhausted PIN budget must refuse: {body}"
    );
    let (status, body) = request(
        &other,
        "member-token-1",
        "PUT",
        "/api/parent/pin",
        json!({"pin":"7248"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "second app must save its PIN: {body}");
    drop(held);
}

#[tokio::test]
async fn profile_rows_outside_the_world_size_project_no_choice() {
    let a = fixture();
    a.db.lock()
        .unwrap()
        .execute(
            "UPDATE profiles SET avatar_style='princesses',avatar_seed='viptv-princesses-12' WHERE id=1",
            [],
        )
        .unwrap();
    let first = "/api/avatars/1/critters-1.png";
    let (status, list) = request(&a, "member-token-1", "GET", "/api/profiles", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let card = list["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "1")
        .cloned()
        .unwrap();
    assert_eq!(card["avatar_style"], "princesses", "{card}");
    assert_eq!(card["avatar_choice"], Value::Null, "{card}");
    assert_eq!(card["avatar_url"], first, "{card}");

    let (status, me) = request(&a, "member-token-1", "GET", "/api/auth/me", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{me}");
    let account = me["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "1")
        .cloned()
        .unwrap();
    assert_eq!(account["avatar_choice"], Value::Null, "{account}");
    assert_eq!(account["avatar_url"], first, "{account}");

    let (status, bootstrap) =
        request(&a, "member-token-1", "GET", "/api/bootstrap", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    let managed = bootstrap["profile_management"]["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "1")
        .cloned()
        .unwrap();
    assert_eq!(managed["avatar_choice"], Value::Null, "{managed}");

    let (status, configuration) = request(
        &a,
        "member-token-1",
        "GET",
        "/api/profiles/1/integrations",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{configuration}");
    assert_eq!(
        configuration["configuration"]["avatar_choice"],
        Value::Null,
        "{configuration}"
    );

    let (status, renamed) = request(
        &a,
        "member-token-1",
        "PATCH",
        "/api/profiles/1",
        json!({"name":"Renamed"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{renamed}");
    assert_eq!(renamed["name"], "Renamed");
    assert_eq!(renamed["avatar_choice"], Value::Null, "{renamed}");
    assert_eq!(renamed["avatar_url"], first, "{renamed}");
}

#[tokio::test]
async fn password_change_is_rate_limited_with_retry_after() {
    let a = fixture();
    let (status, body) = request(
        &a,
        "member-token-1",
        "POST",
        "/api/auth/password",
        json!({"current_password":"fixture-current-password","new_password":"fixture-new-long-password"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error_code"], "password_incorrect", "{body}");
    let bucket = format!("auth:subject:/auth/password:{}", auth::hash("account-1"));
    a.db.lock()
        .unwrap()
        .execute(
            "INSERT INTO auth_limits(bucket,count,expires) VALUES(?1,30,?2) ON CONFLICT(bucket) DO UPDATE SET count=30,expires=excluded.expires",
            params![bucket, util::now() + 300],
        )
        .unwrap();
    let response = router(a.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/password")
                .header("authorization", "Bearer member-token-1")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"current_password":"fixture-current-password","new_password":"fixture-new-long-password"})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    let retry = response
        .headers()
        .get(header::RETRY_AFTER)
        .expect("Retry-After")
        .to_str()
        .unwrap()
        .parse::<i64>()
        .unwrap();
    assert!(retry >= 1);
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(body["error_code"], "rate_limited", "{body}");
}

fn secondary_session(a: &App, id: &str, account: i64, kind: &str) -> String {
    let token = format!("{id}-token");
    let hash = format!("{:x}", Sha256::digest(token.as_bytes()));
    a.db.lock()
        .unwrap()
        .execute(
            "INSERT INTO auth_sessions(id,account_id,access_hash,refresh_hash,csrf_hash,kind,device_name,access_expires,refresh_expires,created_at) VALUES(?1,?2,?3,?4,'unused',?5,'Fixture',?6,?6,0)",
            params![id, account, hash, format!("{id}-refresh"), kind, util::now() + 3600],
        )
        .unwrap();
    token
}

fn native_session(a: &App, id: &str, account: i64) -> String {
    let token = format!("{id}-token");
    let hash = format!("{:x}", Sha256::digest(token.as_bytes()));
    a.db.lock()
        .unwrap()
        .execute(
            "INSERT INTO auth_sessions(id,account_id,access_hash,refresh_hash,csrf_hash,kind,origin,device_name,access_expires,refresh_expires,created_at) VALUES(?1,?2,?3,?4,'unused','device','native','Fixture phone',?5,?5,0)",
            params![id, account, hash, format!("{id}-refresh"), util::now() + 3600],
        )
        .unwrap();
    token
}

struct Guarded {
    method: &'static str,
    path: String,
    body: Value,
    owner: Option<StatusCode>,
    member: &'static str,
}
impl Guarded {
    fn new(method: &'static str, path: &str, body: Value, owner: Option<StatusCode>) -> Self {
        Self {
            method,
            path: path.into(),
            body,
            owner,
            member: "",
        }
    }
    fn member_code(self, code: &'static str) -> Self {
        Self { member: code, ..self }
    }
}

#[tokio::test]
async fn own_account_writes_open_to_members_never_reach_another_accounts_rows() {
    let a = fixture();
    secondary_session(&a, "second-browser", 1, "browser");
    secondary_session(&a, "second-tv", 1, "device");
    {
        let db = a.db.lock().unwrap();
        for id in [10, 11] {
            db.execute("INSERT INTO addons(id,account_id,name,manifest_url,manifest) VALUES(?1,1,?2,?3,'{}')", params![id, format!("Addon {id}"), format!("https://example.com/{id}/manifest.json")]).unwrap();
        }
    }
    let gateway = json!({"name":"Living room","endpoint":"https://gateway.example","namespace":"main","integration_key":"pgk_short"});
    let calls = vec![
        Guarded::new("PUT", "/api/parent/pin", json!({"pin":"7248"}), Some(StatusCode::OK)),
        Guarded::new("POST", "/api/addons", json!({"manifest_url":""}), Some(StatusCode::BAD_REQUEST)).member_code("invalid_addon_endpoint"),
        Guarded::new("PATCH", "/api/addons/10", json!({"enabled":false}), Some(StatusCode::OK)).member_code("addon_not_found"),
        Guarded::new("DELETE", "/api/addons/11", Value::Null, Some(StatusCode::OK)).member_code("addon_not_found"),
        Guarded::new("POST", "/api/iptv/connections", json!({"name":"Living room","url":"not-a-url","username":"viewer","password":"secret"}), Some(StatusCode::BAD_REQUEST)).member_code("invalid_provider_endpoint"),
        Guarded::new("PATCH", "/api/iptv/connections/999", json!({"enabled":false}), Some(StatusCode::NOT_FOUND)).member_code("provider_not_found"),
        Guarded::new("DELETE", "/api/iptv/connections/999", Value::Null, Some(StatusCode::NOT_FOUND)).member_code("provider_not_found"),
        Guarded::new("PUT", "/api/iptv/connections/999/credentials", json!({"password":"replacement"}), Some(StatusCode::NOT_FOUND)).member_code("provider_not_found"),
        Guarded::new("POST", "/api/iptv/connections/999/refresh", Value::Null, Some(StatusCode::NOT_FOUND)).member_code("provider_not_found"),
        Guarded::new("DELETE", "/api/iptv/connections/999/refresh", Value::Null, Some(StatusCode::NOT_FOUND)).member_code("provider_not_found"),
        Guarded::new("PUT", "/api/iptv/matches", json!({"vod_id":"missing-vod","metadata_id":"tmdb:1","type":"movie"}), Some(StatusCode::NOT_FOUND)).member_code("stream_candidate_not_found"),
        Guarded::new("PUT", "/api/iptv/live-default", json!({"catalog_id":999}), Some(StatusCode::NOT_FOUND)).member_code("catalog_unavailable"),
        Guarded::new("POST", "/api/gateways", gateway.clone(), Some(StatusCode::BAD_REQUEST)).member_code("invalid_gateway_key"),
        Guarded::new("PUT", "/api/gateways/unknown", gateway, Some(StatusCode::NOT_FOUND)).member_code("gateway_not_found"),
        Guarded::new("PATCH", "/api/gateways/unknown", json!({"enabled":false}), Some(StatusCode::NOT_FOUND)).member_code("gateway_not_found"),
        Guarded::new("DELETE", "/api/gateways/unknown", Value::Null, Some(StatusCode::NOT_FOUND)).member_code("gateway_not_found"),
        Guarded::new("GET", "/api/gateways/unknown/grants", Value::Null, Some(StatusCode::NOT_FOUND)).member_code("gateway_not_found"),
        Guarded::new("PUT", "/api/gateways/unknown/grants", json!({"account_id":2,"enabled":true}), Some(StatusCode::NOT_FOUND)).member_code("gateway_not_found"),
        Guarded::new("POST", "/api/gateways/unknown/check", Value::Null, Some(StatusCode::NOT_FOUND)).member_code("gateway_not_found"),
        Guarded::new("PUT", "/api/profiles/1/source-integrations", json!({"revision":0,"plugin_id":"vsources","configuration":{"tmdb_api_key":"fixture-write-only-key"}}), None).member_code("profile_required"),
        Guarded::new("DELETE", "/api/profiles/1/source-integrations/addon:1?revision=0", Value::Null, None).member_code("profile_required"),
        Guarded::new("DELETE", "/api/account/devices/second-browser", Value::Null, Some(StatusCode::OK)).member_code("device_not_found"),
        Guarded::new("DELETE", "/api/devices/second-tv", Value::Null, Some(StatusCode::OK)).member_code("device_not_found"),
    ];
    for call in calls {
        let (status, error) = request(&a, "member-token-2", call.method, &call.path, call.body.clone()).await;
        let expected = if call.member.is_empty() { Value::Null } else { json!(call.member) };
        assert_eq!(error["error_code"], expected, "{} {} member {status} {error}", call.method, call.path);
        if call.member.is_empty() {
            assert_eq!(status, StatusCode::OK, "{} {} member {error}", call.method, call.path);
        }
        let (status, reply) = request(&a, "member-token-1", call.method, &call.path, call.body).await;
        if let Some(owner) = call.owner {
            assert_eq!(
                status, owner,
                "{} {} owner: {reply}",
                call.method, call.path
            );
        }
        assert_ne!(reply["error_code"], "owner_required", "{} {}", call.method, call.path);
        assert_ne!(reply["error_code"], "account_session_required", "{} {}", call.method, call.path);
    }
    for path in [
        "/api/addons",
        "/api/iptv/connections",
        "/api/iptv/matches",
        "/api/iptv/live-default",
        "/api/gateways",
        "/api/account/devices",
        "/api/parent/status",
    ] {
        assert_eq!(
            request(&a, "member-token-2", "GET", path, Value::Null).await.0,
            StatusCode::OK,
            "{path}"
        );
    }
    let (status, listed) = request(&a, "member-token-1", "GET", "/api/addons", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed["items"].as_array().unwrap().len(), 1);
    assert_eq!(listed["items"][0]["id"], 10);
    assert_eq!(listed["items"][0]["enabled"], false);
}

#[tokio::test]
async fn a_member_signs_out_only_its_own_sessions() {
    let a = fixture();
    secondary_session(&a, "second-browser", 1, "browser");
    let tv = secondary_session(&a, "tv-one", 1, "device");
    secondary_session(&a, "member-browser", 2, "browser");
    let (status, reply) = request(&a, "member-token-2", "DELETE", "/api/auth/sessions", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let remaining = |account: i64| -> i64 {
        a.db.lock().unwrap().query_row("SELECT COUNT(*) FROM auth_sessions WHERE account_id=?1", [account], |row| row.get(0)).unwrap()
    };
    assert_eq!(remaining(2), 0);
    assert_eq!(remaining(1), 3);
    assert_eq!(a.db.lock().unwrap().query_row("SELECT count(*) FROM auth_sessions WHERE id='second-browser'", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    assert_eq!(
        request(&a, &tv, "DELETE", "/api/auth/sessions", Value::Null)
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(a.db.lock().unwrap().query_row("SELECT count(*) FROM auth_sessions WHERE id='second-browser'", [], |r| r.get::<_, i64>(0)).unwrap(), 0);

    let b = fixture();
    secondary_session(&b, "second-browser", 1, "browser");
    let tv = secondary_session(&b, "tv-one", 1, "device");
    let (status, error) = request(&b, "member-token-2", "DELETE", "/api/account/devices/second-browser", Value::Null).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(error["error_code"], "device_not_found");
    assert_eq!(request(&b, "member-token-2", "DELETE", "/api/account/devices", Value::Null).await.0, StatusCode::OK);
    assert_eq!(b.db.lock().unwrap().query_row("SELECT count(*) FROM auth_sessions WHERE id='second-browser'", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    assert_eq!(
        request(&b, &tv, "DELETE", "/api/account/devices/second-browser", Value::Null)
            .await
            .0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn account_credentials_are_self_service_for_account_and_paired_sessions() {
    let a = fixture();
    let tv = secondary_session(&a, "tv-one", 1, "device");
    let password = json!({"current_password":"wrong-password","new_password":"twelve-characters"});
    for token in [tv.as_str(), "member-token-2"] {
        let (status, error) = request(&a, token, "POST", "/api/auth/password", password.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{token}");
        assert_eq!(error["error_code"], "password_incorrect", "{token}");
        let (status, error) = request(&a, token, "POST", "/api/auth/recovery-codes", json!({})).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{token}");
        assert_eq!(error["error_code"], "step_up_required", "{token}");
        a.db.lock()
            .unwrap()
            .execute(
                "INSERT INTO auth_session_step_up(session_id,method,expires_at) SELECT id,'password',?2 FROM auth_sessions WHERE access_hash=?1",
                params![auth::hash(token), util::now() + 300],
            )
            .unwrap();
        let (status, codes) = request(&a, token, "POST", "/api/auth/recovery-codes", json!({})).await;
        assert_eq!(status, StatusCode::OK, "{token}");
        assert_eq!(codes["recovery_codes"].as_array().unwrap().len(), 1, "{token}");
        let (status, error) = request(&a, token, "DELETE", "/api/auth/account", json!({"username":"member1","password":"wrong-password"})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{token}");
        assert_eq!(error["error_code"], "account_delete_rejected", "{token}");
    }
}

#[tokio::test]
async fn native_and_paired_sessions_manage_devices_and_the_household_pin_by_role() {
    let a = fixture();
    let native_owner = native_session(&a, "native-owner", 1);
    let native_member = native_session(&a, "native-member", 2);
    let tv = secondary_session(&a, "paired-tv", 1, "device");
    let legacy = secondary_session(&a, "legacy-device", 1, "device");
    let account_devices = [
        (native_owner.as_str(), "1"),
        (native_member.as_str(), "2"),
        ("member-token-1", "1"),
        ("member-token-2", "2"),
        (tv.as_str(), "1"),
        (legacy.as_str(), "1"),
    ];
    for (token, account) in account_devices {
        let (status, devices) = request(&a, token, "GET", "/api/account/devices", Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{token} {devices}");
        assert_eq!(devices["account"]["id"], account, "{token}");
        assert!(
            devices["devices"]
                .as_array()
                .unwrap()
                .iter()
                .any(|device| device["current"] == true),
            "{token}"
        );
    }
    let pin = json!({"pin":"7248","current_pin":"7248"});
    for token in [native_owner.as_str(), "member-token-1", tv.as_str(), legacy.as_str()] {
        let (status, reply) = request(&a, token, "PUT", "/api/parent/pin", pin.clone()).await;
        assert_eq!(status, StatusCode::OK, "{token} {reply}");
        assert_eq!(reply["pin_configured"], true, "{token}");
    }
    for token in [native_member.as_str(), "member-token-2"] {
        let (status, reply) = request(&a, token, "PUT", "/api/parent/pin", pin.clone()).await;
        assert_eq!(status, StatusCode::OK, "{token} {reply}");
        assert_eq!(reply["pin_configured"], true, "{token}");
    }
    for (token, expected) in [
        (tv.as_str(), true),
        (legacy.as_str(), true),
        (native_owner.as_str(), true),
        (native_member.as_str(), false),
        ("member-token-1", true),
        ("member-token-2", false),
    ] {
        let (status, me) = request(&a, token, "GET", "/api/auth/me", Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{token} {me}");
        assert_eq!(me["capabilities"]["manage_account"], expected, "{token} {me}");
    }
    let (_, reply) = request(&a, &tv, "PATCH", "/api/addons/10", json!({"enabled":false})).await;
    assert_ne!(reply["error_code"], "account_session_required", "{reply}");
    let (status, error) = request(&a, &native_member, "PATCH", "/api/addons/10", json!({"enabled":false})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(error["error_code"], "addon_not_found");
}

#[tokio::test]
async fn bootstrap_projects_manage_account_matching_auth_me() {
    let a = fixture();
    let tv = secondary_session(&a, "paired-tv", 1, "device");
    for (token, expected) in [("member-token-1", true), (tv.as_str(), true)] {
        let (status, me) = request(&a, token, "GET", "/api/auth/me", Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{token} {me}");
        let (status, bootstrap) = request(&a, token, "GET", "/api/bootstrap", Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{token} {bootstrap}");
        assert_eq!(bootstrap["capabilities"]["manage_account"], expected, "{token} {bootstrap}");
        assert_eq!(bootstrap["capabilities"], me["capabilities"], "{token}");
    }
}

#[tokio::test]
async fn server_admin_routes_stay_owner_only() {
    let a = fixture();
    for path in ["/api/auth/accounts", "/api/admin/devices"] {
        let (status, error) = request(&a, "member-token-2", "GET", path, Value::Null).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
        assert_eq!(error["error_code"], "owner_required", "{path}");
        assert_eq!(
            request(&a, "member-token-1", "GET", path, Value::Null).await.0,
            StatusCode::OK,
            "{path}"
        );
    }
}

mod own_account;
mod own_integrations;
