use crate::{auth_integration_tests::fixture, test_support::request, *};
use tower::ServiceExt;

const KEYS: [&str; 6] = [
    "library",
    "configuration",
    "addons",
    "policy",
    "preferences",
    "profiles",
];

async fn revisions_as(app: &App, token: &str, profile: i64) -> Value {
    let (status, value) = request(
        app,
        token,
        "GET",
        &format!("/api/profiles/{profile}/revisions"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    value
}
async fn revisions(app: &App) -> Value {
    revisions_as(app, "member-token-1", 1).await
}
async fn ok(app: &App, token: &str, method: &str, path: &str, body: Value) -> Value {
    let (status, value) = request(app, token, method, path, body).await;
    assert_eq!(status, StatusCode::OK, "{method} {path}: {value}");
    value
}
fn changed(before: &Value, after: &Value) -> Vec<&'static str> {
    KEYS.into_iter()
        .filter(|key| before[*key] != after[*key])
        .collect()
}
fn progress(position: u64) -> Value {
    let identity = |id: &str, episode: bool| {
        json!({"id":id,"kind":"series","ids":[{"namespace":"addon","value":id}],"edition":null,
            "episode":if episode {json!({"order":"aired","season":1,"episode":2})} else {Value::Null}})
    };
    json!({"record":{"identity":identity("rev-episode",true),"parent_identity":identity("rev-parent",false),"provider_id":"stremio","title":"Episode","poster":null,"landscape":null,"position_millis":position,"duration_millis":100_000,"updated_at_millis":1,"completed_at_millis":null}})
}
fn favorite(id: &str) -> Value {
    json!({"card":{"identity":{"id":id,"kind":"movie","ids":[{"namespace":"imdb","value":"tt7654321"}],"edition":null,"episode":null},"provider_id":"stremio","title":"Saved","subtitle":null,"description":null,"poster":null,"landscape":null,"logo":null,"progress":null,"badges":[],"parent_identity":null}})
}
fn attach_second_account_profile(app: &App) {
    app.db.lock().unwrap().execute_batch("INSERT INTO profiles(id,name,avatar_seed,presentation_complete) VALUES(2,'Other account','fixture-two',1);
        INSERT INTO profile_owners(profile_id,account_id,created_at) VALUES(2,2,0);
        INSERT INTO auth_profiles VALUES(2,2);
        UPDATE auth_sessions SET profile_id=2 WHERE account_id=2;").unwrap();
}

#[tokio::test]
async fn inherited_preferences_change_only_the_selected_profiles_preference_token() {
    let app = fixture();
    attach_second_account_profile(&app);
    let before = revisions(&app).await;
    let other = revisions_as(&app,"member-token-2",2).await;
    app.db.lock().unwrap().execute("INSERT INTO playback_preferences(profile_id,value) VALUES(1,?1)", [json!({"audio_language":"ja","subtitle_language":"fr","subtitles_enabled":false}).to_string()]).unwrap();
    let inherited = revisions(&app).await;
    assert_eq!(changed(&before,&inherited), vec!["preferences"]);
    assert_eq!(revisions_as(&app,"member-token-2",2).await,other);
    assert_eq!(revisions(&app).await,inherited);
    app.db.lock().unwrap().execute("UPDATE playback_preferences SET value=?1 WHERE profile_id=1", [json!({"audio_language":"ko","subtitle_language":"fr","subtitles_enabled":false}).to_string()]).unwrap();
    assert_eq!(changed(&inherited,&revisions(&app).await),vec!["preferences"]);
}

#[tokio::test]
async fn revisions_are_opaque_stable_strings_and_private() {
    let app = fixture();
    let first = revisions(&app).await;
    let object = first.as_object().unwrap();
    assert_eq!(object.len(), KEYS.len() + 1, "{first}");
    for key in KEYS.into_iter().chain(["home"]) {
        assert!(first[key].is_string(), "{key}: {first}");
    }
    assert_eq!(first["library"], "0");
    assert_eq!(first["configuration"], "0");
    assert_eq!(first["policy"], "0");
    assert_eq!(first["preferences"], "0");
    for _ in 0..3 {
        assert_eq!(revisions(&app).await, first);
    }
    let catalogs = ok(
        &app,
        "member-token-1",
        "GET",
        "/api/catalogs/revision",
        Value::Null,
    )
    .await;
    assert_eq!(first["addons"], catalogs["revision"]);
    let response = router(app.clone())
        .oneshot(
            axum::http::Request::builder()
                .uri("/api/profiles/1/revisions")
                .header("authorization", "Bearer member-token-1")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
}

#[tokio::test]
async fn revisions_reject_missing_sessions_unselected_and_foreign_profiles() {
    let app = fixture();
    let get = |token: &'static str, profile: &'static str| {
        let app = app.clone();
        async move {
            request(
                &app,
                token,
                "GET",
                &format!("/api/profiles/{profile}/revisions"),
                Value::Null,
            )
            .await
        }
    };
    assert_eq!(get("invalid-token", "1").await.0, StatusCode::UNAUTHORIZED);
    let (status, body) = get("member-token-2", "1").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    attach_second_account_profile(&app);
    assert_eq!(get("member-token-2", "1").await.0, StatusCode::FORBIDDEN);
    assert_eq!(get("member-token-1", "2").await.0, StatusCode::FORBIDDEN);
    assert_eq!(get("member-token-1", "999").await.0, StatusCode::FORBIDDEN);
    assert_eq!(
        get("member-token-1", "abc").await.0,
        StatusCode::BAD_REQUEST
    );
    let created = ok(
        &app,
        "member-token-1",
        "POST",
        "/api/profiles",
        json!({"name":"Second"}),
    )
    .await;
    let id = created["id"].as_str().unwrap().to_owned();
    let (status, _) = request(
        &app,
        "member-token-1",
        "GET",
        &format!("/api/profiles/{id}/revisions"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(get("member-token-2", "2").await.0, StatusCode::OK);
}

#[tokio::test]
async fn library_writes_bump_only_the_library_token() {
    let app = fixture();
    let token = "member-token-1";
    let mut before = revisions(&app).await;
    for (method, path, body) in [
        ("PUT", "/api/profiles/1/progress", progress(30_000)),
        ("PUT", "/api/profiles/1/progress", progress(60_000)),
        ("PUT", "/api/profiles/1/library", favorite("rev-movie")),
        (
            "DELETE",
            "/api/profiles/1/library/movie/rev-movie",
            Value::Null,
        ),
        ("DELETE", "/api/profiles/1/history", Value::Null),
    ] {
        ok(&app, token, method, path, body).await;
        let after = revisions(&app).await;
        assert_eq!(changed(&before, &after), ["library"], "{method} {path}");
        before = after;
    }
}

#[tokio::test]
async fn configuration_preferences_and_addon_writes_bump_their_own_token() {
    let app = fixture();
    let token = "member-token-1";
    let before = revisions(&app).await;
    ok(
        &app,
        token,
        "PUT",
        "/api/profiles/1/integrations",
        json!({"revision":0,"browsing_plugin":"stremio","assignments":[]}),
    )
    .await;
    let after = revisions(&app).await;
    assert_eq!(changed(&before, &after), ["configuration"]);

    let before = after;
    let current = ok(
        &app,
        token,
        "GET",
        "/api/profiles/1/preferences",
        Value::Null,
    )
    .await;
    ok(
        &app,
        token,
        "PUT",
        "/api/profiles/1/preferences",
        json!({"revision":current["revision"],"preferences":current["preferences"]}),
    )
    .await;
    let after = revisions(&app).await;
    assert_eq!(changed(&before, &after), ["preferences"]);

    let before = after;
    let added = {
        let db = app.db.lock().unwrap();
        db.execute("INSERT INTO addons(name,manifest_url,manifest,account_id) VALUES('Rev','https://rev.invalid/manifest.json','{}',1)", []).unwrap();
        db.last_insert_rowid()
    };
    let after = revisions(&app).await;
    assert_eq!(changed(&before, &after), ["addons"]);
    let catalogs = ok(&app, token, "GET", "/api/catalogs/revision", Value::Null).await;
    assert_eq!(after["addons"], catalogs["revision"]);
    let before = after;
    app.db
        .lock()
        .unwrap()
        .execute("DELETE FROM addons WHERE id=?1", [added])
        .unwrap();
    let after = revisions(&app).await;
    assert_eq!(changed(&before, &after), ["addons"]);
}

#[tokio::test]
async fn kids_policy_and_parent_controls_bump_policy_and_profile_management() {
    let app = fixture();
    let token = "member-token-1";
    let before = revisions(&app).await;
    ok(&app, token, "PUT", "/api/parent/pin", json!({"pin":"7248"})).await;
    let after = revisions(&app).await;
    assert_eq!(changed(&before, &after), ["profiles"]);

    let before = after;
    ok(
        &app,
        token,
        "PUT",
        "/api/profiles/1/kids",
        json!({"enabled":false,"max_age":9}),
    )
    .await;
    let after = revisions(&app).await;
    assert_eq!(changed(&before, &after), ["policy", "profiles"]);

    let before = after;
    app.db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO kids_profiles(profile_id,revision) VALUES(1,1) ON CONFLICT(profile_id) DO UPDATE SET revision=revision+1",
            [],
        )
        .unwrap();
    let after = revisions(&app).await;
    assert_eq!(changed(&before, &after), ["policy"]);

    let before = after;
    ok(
        &app,
        token,
        "PUT",
        "/api/profiles/1/kids",
        json!({"enabled":true,"max_age":9}),
    )
    .await;
    let after = revisions(&app).await;
    assert!(changed(&before, &after).contains(&"policy"));
    assert!(changed(&before, &after).contains(&"profiles"));
    let catalogs = ok(&app, token, "GET", "/api/catalogs/revision", Value::Null).await;
    assert_ne!(after["addons"], catalogs["revision"]);

    let before = after;
    ok(
        &app,
        token,
        "POST",
        "/api/parent/unlock",
        json!({"pin":"7248"}),
    )
    .await;
    let after = revisions(&app).await;
    assert_eq!(changed(&before, &after), ["profiles"]);
    assert_eq!(revisions(&app).await, after);
}

#[tokio::test]
async fn profile_management_writes_bump_only_the_profiles_token() {
    let app = fixture();
    let token = "member-token-1";
    let mut before = revisions(&app).await;
    let created = ok(
        &app,
        token,
        "POST",
        "/api/profiles",
        json!({"name":"Second","avatar_id":"vynxc"}),
    )
    .await;
    let id = created["id"].as_str().unwrap().to_owned();
    let mut after = revisions(&app).await;
    assert_eq!(changed(&before, &after), ["profiles"], "create");
    for (method, path, body) in [
        (
            "PATCH",
            "/api/profiles/1".to_owned(),
            json!({"name":"Renamed"}),
        ),
        (
            "PATCH",
            "/api/profiles/1".to_owned(),
            json!({"avatar_id":"zayne"}),
        ),
        (
            "PATCH",
            format!("/api/profiles/{id}"),
            json!({"avatar_id":null}),
        ),
        ("DELETE", format!("/api/profiles/{id}"), Value::Null),
    ] {
        before = after;
        ok(&app, token, method, &path, body.clone()).await;
        after = revisions(&app).await;
        assert_eq!(
            changed(&before, &after),
            ["profiles"],
            "{method} {path} {body}"
        );
    }
}

#[tokio::test]
async fn another_accounts_writes_do_not_move_this_accounts_tokens() {
    let app = fixture();
    attach_second_account_profile(&app);
    let mine = revisions(&app).await;
    let theirs = revisions_as(&app, "member-token-2", 2).await;
    let other = "member-token-2";
    ok(
        &app,
        other,
        "PUT",
        "/api/profiles/2/progress",
        progress(30_000),
    )
    .await;
    ok(
        &app,
        other,
        "PUT",
        "/api/profiles/2/library",
        favorite("other-movie"),
    )
    .await;
    ok(
        &app,
        other,
        "PUT",
        "/api/profiles/2/integrations",
        json!({"revision":0,"browsing_plugin":"stremio","assignments":[]}),
    )
    .await;
    let current = ok(
        &app,
        other,
        "GET",
        "/api/profiles/2/preferences",
        Value::Null,
    )
    .await;
    ok(
        &app,
        other,
        "PUT",
        "/api/profiles/2/preferences",
        json!({"revision":current["revision"],"preferences":current["preferences"]}),
    )
    .await;
    ok(
        &app,
        other,
        "PATCH",
        "/api/profiles/2",
        json!({"name":"Theirs","avatar_id":"zayne"}),
    )
    .await;
    let extra = ok(
        &app,
        other,
        "POST",
        "/api/profiles",
        json!({"name":"Extra"}),
    )
    .await;
    ok(
        &app,
        other,
        "DELETE",
        &format!("/api/profiles/{}", extra["id"].as_str().unwrap()),
        Value::Null,
    )
    .await;
    ok(
        &app,
        other,
        "PUT",
        "/api/profiles/2/kids",
        json!({"enabled":false,"max_age":5}),
    )
    .await;
    app.db.lock().unwrap().execute("INSERT INTO addons(name,manifest_url,manifest,account_id) VALUES('Theirs','https://theirs.invalid/manifest.json','{}',2)", []).unwrap();
    assert_eq!(revisions(&app).await, mine);
    let changed_theirs = changed(&theirs, &revisions_as(&app, other, 2).await);
    assert_eq!(changed_theirs, KEYS, "account 2 observes its own writes");
}

#[tokio::test]
async fn bootstrap_carries_the_selected_profile_revisions() {
    let app = fixture();
    ok(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/progress",
        progress(30_000),
    )
    .await;
    let bootstrap = ok(&app, "member-token-1", "GET", "/api/bootstrap", Value::Null).await;
    assert!(bootstrap["revisions"].is_object(), "{bootstrap}");
    assert_eq!(bootstrap["revisions"], revisions(&app).await);
    assert_ne!(bootstrap["revisions"]["library"], "0");
    assert!(bootstrap["home"]["revision"].is_u64(), "{bootstrap}");
    let unselected = ok(&app, "member-token-2", "GET", "/api/bootstrap", Value::Null).await;
    assert!(unselected["revisions"].is_null(), "{unselected}");
}

#[tokio::test]
async fn profile_revision_triggers_are_idempotent_and_survive_cascading_deletes() {
    let app = fixture();
    let db = app.db.lock().unwrap();
    super::revisions::init(&db).unwrap();
    super::revisions::init(&db).unwrap();
    let read = |db: &rusqlite::Connection| -> i64 {
        db.query_row(
            "SELECT COALESCE((SELECT revision FROM engine_account_profile_revisions WHERE account_id=1),0)",
            [],
            |r| r.get(0),
        )
        .unwrap()
    };
    let start = read(&db);
    db.execute_batch("INSERT INTO profiles(id,name) VALUES(7,'Cascade'); INSERT INTO profile_owners(profile_id,account_id,created_at) VALUES(7,1,0);").unwrap();
    let created = read(&db);
    assert!(created > start);
    db.execute("DELETE FROM profiles WHERE id=7", []).unwrap();
    assert!(read(&db) > created, "profile deletion cascades to a bump");
    db.execute("DELETE FROM auth_accounts WHERE id=1", [])
        .unwrap();
    let rows: i64 = db
        .query_row(
            "SELECT count(*) FROM engine_account_profile_revisions WHERE account_id=1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(rows, 0);
}

fn restricted_kids(app: &App) {
    app.db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO kids_profiles(profile_id,enabled,max_age) VALUES(1,1,12)",
            [],
        )
        .unwrap();
}

async fn unlock(app: &App) {
    ok(
        app,
        "member-token-1",
        "POST",
        "/api/parent/unlock",
        json!({"pin":"7248"}),
    )
    .await;
}

async fn parent(app: &App) {
    ok(
        app,
        "member-token-1",
        "PUT",
        "/api/parent/pin",
        json!({"pin":"7248"}),
    )
    .await;
    unlock(app).await;
}

fn store_addon(app: &App, name: &str) -> i64 {
    let db = app.db.lock().unwrap();
    crate::addon::credentials_v2::store_checked(
        &db,
        app.secret_vault.as_ref().unwrap(),
        1,
        &format!("https://{name}.example/manifest.json"),
        &json!({"id":name,"name":name,"version":"1","resources":["stream"],"types":["movie"]}),
        &None,
    )
    .unwrap()
}

async fn assign(app: &App, connections: &[&str]) {
    let current = ok(
        app,
        "member-token-1",
        "GET",
        "/api/profiles/1/integrations",
        Value::Null,
    )
    .await;
    let assignments: Vec<Value> = connections
        .iter()
        .map(|id| json!({"connection_id":id,"enabled":["Sources"]}))
        .collect();
    ok(
        app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/integrations",
        json!({"revision":current["configuration"]["scope"]["revision"],"browsing_plugin":"stremio","assignments":assignments}),
    )
    .await;
}

async fn set_enabled(app: &App, addon: i64, enabled: bool) {
    ok(
        app,
        "member-token-1",
        "PATCH",
        &format!("/api/addons/{addon}"),
        json!({"enabled":enabled}),
    )
    .await;
}

fn addons_token(value: &Value) -> String {
    let token = value["addons"].as_str().expect("addons token").to_owned();
    assert_eq!(token.len(), 32, "opaque 32-hex token: {value}");
    assert!(
        token.chars().all(|c| c.is_ascii_hexdigit()),
        "opaque 32-hex token: {value}"
    );
    token
}

#[tokio::test]
async fn kids_addons_token_follows_every_change_to_the_addons_the_profile_gets() {
    let app = fixture();
    let token = "member-token-1";
    parent(&app).await;
    restricted_kids(&app);
    let served = store_addon(&app, "served");
    let other = store_addon(&app, "other");
    let mut before = addons_token(&revisions(&app).await);
    assert_eq!(revisions(&app).await["addons"], before, "stable");
    let account = ok(&app, token, "GET", "/api/catalogs/revision", Value::Null).await;
    assert_ne!(Value::String(before.clone()), account["revision"], "{before}");

    set_enabled(&app, served, false).await;
    let mut after = addons_token(&revisions(&app).await);
    assert_ne!(before, after, "turned off");
    set_enabled(&app, served, true).await;
    let moved = addons_token(&revisions(&app).await);
    assert_ne!(after, moved, "turned on");
    after = moved;

    let added = store_addon(&app, "added");
    let moved = addons_token(&revisions(&app).await);
    assert_ne!(after, moved, "added");
    after = moved;
    ok(
        &app,
        token,
        "DELETE",
        &format!("/api/addons/{added}"),
        Value::Null,
    )
    .await;
    let moved = addons_token(&revisions(&app).await);
    assert_ne!(after, moved, "removed");
    after = moved;

    let disabled = store_addon(&app, "disabled");
    let moved = addons_token(&revisions(&app).await);
    assert_ne!(after, moved, "added");
    after = moved;
    set_enabled(&app, disabled, false).await;
    let moved = addons_token(&revisions(&app).await);
    assert_ne!(after, moved, "turned off");
    after = moved;
    ok(
        &app,
        token,
        "DELETE",
        &format!("/api/addons/{disabled}"),
        Value::Null,
    )
    .await;
    assert_eq!(
        addons_token(&revisions(&app).await),
        after,
        "removed an add-on the profile is not served from"
    );

    assign(&app, &[&format!("addon:{served}")]).await;
    let moved = addons_token(&revisions(&app).await);
    assert_ne!(after, moved, "assigning without a stored configuration");
    after = moved;

    set_enabled(&app, other, false).await;
    let unchanged = revisions(&app).await;
    assert_eq!(revisions(&app).await, unchanged, "stable");
    assert_eq!(addons_token(&unchanged), after, "an unassigned add-on");
    let unassigned = store_addon(&app, "unassigned");
    assert_eq!(
        addons_token(&revisions(&app).await),
        after,
        "an add-on added but not assigned"
    );

    assign(&app, &[&format!("addon:{served}"), &format!("addon:{unassigned}")]).await;
    let moved = addons_token(&revisions(&app).await);
    assert_ne!(after, moved, "assigning with a stored configuration");
    after = moved;

    set_enabled(&app, served, false).await;
    let moved = addons_token(&revisions(&app).await);
    assert_ne!(after, moved, "turned off with a stored configuration");
    after = moved;
    ok(
        &app,
        token,
        "DELETE",
        &format!("/api/addons/{unassigned}"),
        Value::Null,
    )
    .await;
    let moved = addons_token(&revisions(&app).await);
    assert_ne!(after, moved, "removed with a stored configuration");
    after = moved;

    set_enabled(&app, served, true).await;
    let moved = addons_token(&revisions(&app).await);
    assert_ne!(after, moved, "turned on with a stored configuration");
    before = moved;

    assign(&app, &[]).await;
    assert_ne!(before, addons_token(&revisions(&app).await), "unassigned");
}

#[tokio::test]
async fn kids_addons_token_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("viptv.sqlite");
    let open = || {
        let mut app = crate::test_support::app_with_db(rusqlite::Connection::open(&path).unwrap());
        crate::test_support::configure_vault(&mut app);
        app
    };
    let app = crate::auth_integration_tests::seeded(open());
    parent(&app).await;
    restricted_kids(&app);
    let served = store_addon(&app, "served");
    store_addon(&app, "other");
    let before = revisions(&app).await;
    drop(app);

    let app = open();
    let after = revisions(&app).await;
    for key in ["addons", "configuration", "policy"] {
        assert_eq!(after[key], before[key], "restart: {key}");
    }
    unlock(&app).await;
    set_enabled(&app, served, false).await;
    assert_ne!(
        addons_token(&revisions(&app).await),
        addons_token(&before),
        "still moving after a restart"
    );
}
