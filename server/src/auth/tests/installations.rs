use super::*;

fn sign_in(db: &Connection, body: Value) -> Result<Value, ApiError> {
    let mut payload = json!({"username":"owner","password":"a-long-owner-password"});
    payload.as_object_mut().unwrap().extend(body.as_object().unwrap().clone());
    dispatch(db, "/auth/login", None, &headers(), &payload, SESSION_TOKEN).map(|(out, _)| out)
}

fn pair(db: &Connection, body: Value) -> Value {
    let code = dispatch(db, "/auth/device/code", None, &HeaderMap::new(), &body, SESSION_TOKEN)
        .unwrap()
        .0;
    dispatch(db, "/auth/device/approve", Some(owner()), &headers(), &json!({"user_code":code["user_code"]}), SESSION_TOKEN).unwrap();
    dispatch(db, "/auth/device/token", None, &HeaderMap::new(), &json!({"device_code":code["device_code"]}), SESSION_TOKEN)
        .unwrap()
        .0
}

fn rows(db: &Connection, installation: &str) -> Vec<(String, String)> {
    db.prepare("SELECT id,device_name FROM auth_sessions WHERE client_device_id=?1 ORDER BY created_at,rowid")
        .unwrap()
        .query_map([installation], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

#[test]
fn signing_in_again_replaces_the_installation_session_and_keeps_its_custom_name() {
    let db = db();
    claim(&db);
    let first = sign_in(&db, json!({"client_device_id":"install-aaaa-1111","device_name":"Chrome on Linux"})).unwrap();
    assert_eq!(rows(&db, "install-aaaa-1111"), [(first["session_id"].as_str().unwrap().to_owned(), "Chrome on Linux".to_owned())]);
    let second = sign_in(&db, json!({"client_device_id":"install-aaaa-1111","device_name":"Firefox on Linux"})).unwrap();
    assert_eq!(rows(&db, "install-aaaa-1111"), [(second["session_id"].as_str().unwrap().to_owned(), "Firefox on Linux".to_owned())]);
    db.execute("UPDATE auth_sessions SET device_name='Office laptop',name_custom=1 WHERE id=?1", [second["session_id"].as_str().unwrap()]).unwrap();
    let third = sign_in(&db, json!({"client_device_id":"install-aaaa-1111","device_name":"Chrome on Linux"})).unwrap();
    assert_eq!(rows(&db, "install-aaaa-1111"), [(third["session_id"].as_str().unwrap().to_owned(), "Office laptop".to_owned())]);
    let blank = sign_in(&db, json!({"client_device_id":"install-aaaa-1111"})).unwrap();
    assert_eq!(rows(&db, "install-aaaa-1111"), [(blank["session_id"].as_str().unwrap().to_owned(), "Office laptop".to_owned())]);
    assert!(!db.query_row("SELECT EXISTS(SELECT 1 FROM auth_sessions WHERE id=?1)", [first["session_id"].as_str().unwrap()], |row| row.get::<_, bool>(0)).unwrap());
}

#[test]
fn distinct_installations_and_clients_without_an_id_stay_separate_rows() {
    let db = db();
    claim(&db);
    let before: i64 = db.query_row("SELECT count(*) FROM auth_sessions WHERE account_id=1", [], |row| row.get(0)).unwrap();
    sign_in(&db, json!({"client_device_id":"pixel-8-install-a","device_name":"Pixel 8"})).unwrap();
    sign_in(&db, json!({"client_device_id":"pixel-8-install-b","device_name":"Pixel 8"})).unwrap();
    sign_in(&db, json!({"device_name":"Pixel 8"})).unwrap();
    sign_in(&db, json!({"device_name":"Pixel 8"})).unwrap();
    let after: i64 = db.query_row("SELECT count(*) FROM auth_sessions WHERE account_id=1", [], |row| row.get(0)).unwrap();
    assert_eq!(after - before, 4);
}

#[test]
fn browser_sign_in_stores_the_submitted_name_and_rejects_bad_input() {
    let db = db();
    claim(&db);
    let out = sign_in(&db, json!({"device_name":"  Safari on\u{7} iPhone "})).unwrap();
    let name: String = db.query_row("SELECT device_name FROM auth_sessions WHERE id=?1", [out["session_id"].as_str().unwrap()], |row| row.get(0)).unwrap();
    assert_eq!(name, "Safari on iPhone");
    for body in [
        json!({"device_name":"x".repeat(101)}),
        json!({"device_name":7}),
        json!({"client_device_id":"short"}),
        json!({"client_device_id":"has spaces in it"}),
        json!({"client_device_id":"x".repeat(129)}),
        json!({"client_device_id":42}),
    ] {
        assert_eq!(sign_in(&db, body.clone()).unwrap_err().0, StatusCode::BAD_REQUEST, "{body}");
    }
}

#[test]
fn tv_pairing_carries_the_installation_through_to_its_session() {
    let db = db();
    claim(&db);
    let first = pair(&db, json!({"device_name":"Fire TV","client_device_id":"fire-tv-install-1"}));
    db.execute("UPDATE auth_sessions SET device_name='Living room',name_custom=1 WHERE id=?1", [first["session_id"].as_str().unwrap()]).unwrap();
    let second = pair(&db, json!({"device_name":"Fire TV","client_device_id":"fire-tv-install-1"}));
    assert_eq!(rows(&db, "fire-tv-install-1"), [(second["session_id"].as_str().unwrap().to_owned(), "Living room".to_owned())]);
}
