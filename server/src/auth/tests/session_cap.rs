use super::*;

fn pair_device(db: &Connection, name: &str) -> Result<Value, ApiError> {
    let code = dispatch(
        db,
        "/auth/device/code",
        None,
        &HeaderMap::new(),
        &json!({"device_name":name}),
        SESSION_TOKEN,
    )?
    .0;
    dispatch(
        db,
        "/auth/device/approve",
        Some(owner()),
        &headers(),
        &json!({"user_code":code["user_code"]}),
        SESSION_TOKEN,
    )?;
    dispatch(
        db,
        "/auth/device/token",
        None,
        &HeaderMap::new(),
        &json!({"device_code":code["device_code"]}),
        SESSION_TOKEN,
    )
    .map(|(grant, _)| grant)
}

fn login(db: &Connection) -> Result<(Value, Option<(String, String)>), ApiError> {
    dispatch(
        db,
        "/auth/login",
        None,
        &headers(),
        &json!({"username":"owner","password":"a-long-owner-password"}),
        SESSION_TOKEN,
    )
}

fn seed(
    db: &Connection,
    id: &str,
    kind: &str,
    created_at: i64,
    refresh_expires: i64,
) {
    db.execute(
        "INSERT INTO auth_sessions(id,account_id,access_hash,refresh_hash,csrf_hash,profile_id,kind,device_name,access_expires,refresh_expires,created_at) VALUES(?1,1,?2,?3,?4,NULL,?5,'fixture',?6,?7,?8)",
        params![
            id,
            format!("access-{id}"),
            format!("refresh-{id}"),
            format!("csrf-{id}"),
            kind,
            now() + ACCESS,
            refresh_expires,
            created_at
        ],
    )
    .unwrap();
}

fn activity(db: &Connection, id: &str, last_request: i64, last_progress: Option<i64>) {
    db.execute(
        "INSERT INTO auth_session_activity(session_id,client,last_request,last_progress) VALUES(?1,'fixture',?2,?3)",
        params![id, last_request, last_progress],
    )
    .unwrap();
}

fn account_sessions(db: &Connection) -> i64 {
    db.query_row(
        "SELECT count(*) FROM auth_sessions WHERE account_id=1",
        [],
        |row| row.get(0),
    )
    .unwrap()
}

fn exists(db: &Connection, id: &str) -> bool {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM auth_sessions WHERE id=?1)",
        [id],
        |row| row.get(0),
    )
    .unwrap()
}

#[test]
fn repeated_device_pairings_never_lock_the_account_out_of_sign_in() {
    let db = db();
    claim(&db);
    let mut last = Value::Null;
    for index in 0..MAX_SESSIONS_PER_ACCOUNT + 8 {
        last = pair_device(&db, &format!("Living room TV {index}"))
            .unwrap_or_else(|error| panic!("pairing {index:02} was refused: {error:?}"));
    }
    assert!(
        account_sessions(&db) <= MAX_SESSIONS_PER_ACCOUNT,
        "stored {} sessions",
        account_sessions(&db)
    );
    assert!(exists(&db, last["session_id"].as_str().unwrap()));
    let (_, cookies) = login(&db).unwrap();
    assert!(cookies.is_some());
    assert!(account_sessions(&db) <= MAX_SESSIONS_PER_ACCOUNT);
    assert!(db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM auth_events WHERE kind='sessions_evicted' AND account_id=1)",
            [],
            |row| row.get::<_, bool>(0)
        )
        .unwrap());
}

#[test]
fn expired_sessions_never_count_against_the_account_cap() {
    let db = db();
    claim(&db);
    db.execute("DELETE FROM auth_sessions", []).unwrap();
    for index in 0..MAX_SESSIONS_PER_ACCOUNT {
        let kind = if index % 2 == 0 { "device" } else { "browser" };
        seed(
            &db,
            &format!("expired-{index:02}"),
            kind,
            index,
            now() - 1,
        );
    }
    session(&db, 1, None, "device", "New TV").unwrap();
    session(&db, 1, None, "browser", "").unwrap();
    assert_eq!(account_sessions(&db), 2);
}

#[test]
fn a_browser_sign_in_at_the_cap_evicts_a_browser_before_an_older_device() {
    let db = db();
    claim(&db);
    db.execute("DELETE FROM auth_sessions", []).unwrap();
    for index in 0..20 {
        seed(&db, &format!("device-{index:02}"), "device", index, DEVICE_EXPIRY);
    }
    for index in 0..12 {
        seed(
            &db,
            &format!("browser-{index:02}"),
            "browser",
            100 + index,
            now() + REFRESH,
        );
    }
    session(&db, 1, None, "browser", "").unwrap();
    assert_eq!(account_sessions(&db), MAX_SESSIONS_PER_ACCOUNT);
    assert!(!exists(&db, "browser-00"));
    assert!(exists(&db, "browser-01"));
    for index in 0..20 {
        assert!(exists(&db, &format!("device-{index:02}")));
    }
}

#[test]
fn a_device_sign_in_at_the_cap_evicts_the_oldest_browser_session() {
    let db = db();
    claim(&db);
    db.execute("DELETE FROM auth_sessions", []).unwrap();
    for index in 0..MAX_SESSIONS_PER_ACCOUNT {
        seed(
            &db,
            &format!("browser-{index:02}"),
            "browser",
            index,
            now() + REFRESH,
        );
    }
    let grant = session(&db, 1, None, "device", "Living room TV").unwrap().0;
    assert_eq!(account_sessions(&db), MAX_SESSIONS_PER_ACCOUNT);
    assert!(exists(&db, grant["session_id"].as_str().unwrap()));
    assert!(!exists(&db, "browser-00"));
    assert!(exists(&db, "browser-01"));
}
#[test]
fn a_daily_used_device_survives_while_an_unused_newer_device_is_evicted() {
    let db = db();
    claim(&db);
    db.execute("DELETE FROM auth_sessions", []).unwrap();
    seed(&db, "daily-tv", "device", 1, DEVICE_EXPIRY);
    activity(&db, "daily-tv", now() - 60, None);
    seed(&db, "unused-tv", "device", 100, DEVICE_EXPIRY);
    for index in 0..MAX_SESSIONS_PER_ACCOUNT - 2 {
        seed(
            &db,
            &format!("filler-{index:02}"),
            "device",
            200 + index,
            DEVICE_EXPIRY,
        );
    }
    session(&db, 1, None, "device", "New TV").unwrap();
    assert_eq!(account_sessions(&db), MAX_SESSIONS_PER_ACCOUNT);
    assert!(exists(&db, "daily-tv"));
    assert!(!exists(&db, "unused-tv"));
    assert!(exists(&db, "filler-00"));
}

#[test]
fn a_device_sign_in_evicts_an_idle_browser_before_a_used_device() {
    let db = db();
    claim(&db);
    db.execute("DELETE FROM auth_sessions", []).unwrap();
    seed(&db, "daily-tv", "device", 1, DEVICE_EXPIRY);
    activity(&db, "daily-tv", now() - 60, None);
    for index in 0..4 {
        seed(
            &db,
            &format!("device-{index:02}"),
            "device",
            100 + index,
            DEVICE_EXPIRY,
        );
    }
    for index in 0..27 {
        seed(
            &db,
            &format!("browser-{index:02}"),
            "browser",
            200 + index,
            now() + REFRESH,
        );
    }
    let grant = session(&db, 1, None, "device", "New TV").unwrap().0;
    assert_eq!(account_sessions(&db), MAX_SESSIONS_PER_ACCOUNT);
    assert!(exists(&db, grant["session_id"].as_str().unwrap()));
    assert!(exists(&db, "daily-tv"));
    assert!(!exists(&db, "browser-00"));
    assert!(exists(&db, "browser-01"));
}

#[test]
fn a_browser_sign_in_evicts_the_least_used_browser_not_the_oldest_created() {
    let db = db();
    claim(&db);
    db.execute("DELETE FROM auth_sessions", []).unwrap();
    seed(&db, "old-but-used", "browser", 1, now() + REFRESH);
    activity(&db, "old-but-used", now(), None);
    seed(&db, "newer-unused", "browser", 100, now() + REFRESH);
    for index in 0..MAX_SESSIONS_PER_ACCOUNT - 2 {
        seed(
            &db,
            &format!("device-{index:02}"),
            "device",
            200 + index,
            DEVICE_EXPIRY,
        );
    }
    session(&db, 1, None, "browser", "").unwrap();
    assert_eq!(account_sessions(&db), MAX_SESSIONS_PER_ACCOUNT);
    assert!(exists(&db, "old-but-used"));
    assert!(!exists(&db, "newer-unused"));
    assert!(exists(&db, "device-00"));
}

#[test]
fn last_progress_counts_as_recent_use_when_evicting() {
    let db = db();
    claim(&db);
    db.execute("DELETE FROM auth_sessions", []).unwrap();
    seed(&db, "playing-tv", "device", 1, DEVICE_EXPIRY);
    activity(&db, "playing-tv", 10, Some(now()));
    seed(&db, "idle-tv", "device", 100, DEVICE_EXPIRY);
    for index in 0..MAX_SESSIONS_PER_ACCOUNT - 2 {
        seed(
            &db,
            &format!("filler-{index:02}"),
            "device",
            200 + index,
            DEVICE_EXPIRY,
        );
    }
    session(&db, 1, None, "device", "New TV").unwrap();
    assert!(exists(&db, "playing-tv"));
    assert!(!exists(&db, "idle-tv"));
}

#[test]
fn evicted_device_gets_plain_unauthorized_not_refresh_token_reuse() {
    let db = db();
    claim(&db);
    db.execute("DELETE FROM auth_sessions", []).unwrap();
    let grant = session(&db, 1, None, "device", "Evicted TV").unwrap().0;
    let sid = grant["session_id"].as_str().unwrap();
    db.execute("UPDATE auth_sessions SET created_at=1 WHERE id=?1", [sid]).unwrap();
    activity(&db, sid, now() - 3600, None);
    for index in 0..MAX_SESSIONS_PER_ACCOUNT - 1 {
        seed(
            &db,
            &format!("device-{index:02}"),
            "device",
            now() - 1800 + index,
            DEVICE_EXPIRY,
        );
    }
    session(&db, 1, None, "browser", "").unwrap();
    assert!(!exists(&db, sid));
    let error = dispatch(
        &db,
        "/auth/device/refresh",
        None,
        &HeaderMap::new(),
        &json!({"refresh_token": grant["refresh_token"]}),
        SESSION_TOKEN,
    )
    .unwrap_err();
    assert_eq!(error.0, StatusCode::UNAUTHORIZED);
    assert_eq!(error.1, "Unauthorized");
    assert_ne!(error.1, "Refresh token reuse detected");
}
