use crate::{auth_integration_tests::fixture, test_support::request, *};

fn store_addon(app: &App, id: &str) -> String {
    let db = app.db.lock().unwrap();
    let stored = crate::addon::credentials_v2::store_checked(
        &db,
        app.secret_vault.as_ref().unwrap(),
        1,
        &format!("https://{id}.example/manifest.json"),
        &json!({"id":id,"name":id,"version":"1","resources":["stream"],"types":["movie"]}),
        &None,
    )
    .unwrap();
    format!("addon:{stored}")
}

fn store_configuration(app: &App, profile: i64, revision: u64, connections: &[&str]) {
    let assignments: Vec<Value> = connections
        .iter()
        .map(|id| json!({"connection_id":id,"enabled":["Sources"]}))
        .collect();
    let value = json!({
        "scope":{"connection_id":"server","account_id":"1","profile_id":profile.to_string(),"revision":revision},
        "mode":"Server","name":"Owned","browsing_plugin":"stremio","assignments":assignments
    });
    app.db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO engine_profile_configuration VALUES(?1,1,?2,?3) ON CONFLICT(profile_id) DO UPDATE SET revision=excluded.revision,value=excluded.value",
            params![profile, revision, value.to_string()],
        )
        .unwrap();
}

fn stored(app: &App, profile: i64) -> (u64, Vec<String>) {
    let (revision, value): (u64, String) = app
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT revision,value FROM engine_profile_configuration WHERE profile_id=?1",
            [profile],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    let value: Value = serde_json::from_str(&value).unwrap();
    assert_eq!(value["scope"]["revision"], revision);
    let ids = value["assignments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|assignment| assignment["connection_id"].as_str().unwrap().to_owned())
        .collect();
    (revision, ids)
}

#[tokio::test]
async fn dangling_assignments_do_not_take_the_profile_down_and_are_pruned() {
    let app = fixture();
    let addon = store_addon(&app, "sources");
    store_configuration(&app, 1, 3, &[&addon, "iptv:12", "addon:999"]);
    let (status, body) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/profiles/1/source-ranking",
        json!({"ids":[]}),
    )
    .await;
    assert_ne!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(!body.to_string().contains("configuration unavailable"), "{body}");
    assert_eq!(stored(&app, 1), (4, vec![addon.clone()]));
    for path in [
        "/api/search?query=Fixture",
        "/api/profiles/1/live/channels",
        "/api/profiles/1/integrations",
        "/api/discovery-controls",
    ] {
        let (status, body) = request(&app, "member-token-1", "GET", path, Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{path} {body}");
    }
    let (_, body) = request(&app, "member-token-1", "GET", "/api/profiles/1/integrations", Value::Null).await;
    assert_eq!(body["configuration"]["scope"]["revision"], 4);
    assert_eq!(stored(&app, 1), (4, vec![addon]));
}

#[tokio::test]
async fn configuration_projects_presentation_complete_as_setup_complete() {
    let app = fixture();
    let configuration = || async {
        let (status, body) = request(
            &app,
            "member-token-1",
            "GET",
            "/api/profiles/1/integrations",
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["configuration"].clone()
    };
    assert_eq!(configuration().await["setup_complete"], true);
    {
        let db = app.db.lock().unwrap();
        db.execute(
            "INSERT INTO profiles(id,name,avatar_seed,presentation_complete) VALUES(2,'Imported','fixture-two',0)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO profile_owners(profile_id,account_id,created_at) VALUES(2,1,0)",
            [],
        )
        .unwrap();
    }
    store_configuration(&app, 2, 1, &[]);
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
    let leased = app.clone().with_lease(lease);
    let parent = crate::kids::parent_scope::ParentScope::new(&leased, 2).unwrap();
    let setup_complete = |parent: &crate::kids::parent_scope::ParentScope| {
        super::configuration::read_parent(&leased, parent)
            .unwrap()
            .0
            .setup_complete
    };
    assert!(!setup_complete(&parent));
    app.db
        .lock()
        .unwrap()
        .execute("UPDATE profiles SET presentation_complete=1 WHERE id=2", [])
        .unwrap();
    let parent = crate::kids::parent_scope::ParentScope::new(&leased, 2).unwrap();
    assert!(setup_complete(&parent));
}

#[tokio::test]
async fn deleting_an_addon_unassigns_it_in_every_profile_of_the_account() {
    let app = fixture();
    {
        let db = app.db.lock().unwrap();
        db.execute("INSERT INTO profiles(id,name,avatar_seed,presentation_complete) VALUES(2,'Kids','fixture-two',1)", []).unwrap();
        db.execute("INSERT INTO profile_owners(profile_id,account_id,created_at) VALUES(2,1,0)", []).unwrap();
    }
    let kept = store_addon(&app, "kept");
    let removed = store_addon(&app, "removed");
    store_configuration(&app, 1, 2, &[&kept, &removed]);
    store_configuration(&app, 2, 5, &[&removed, &kept]);
    let id = removed.trim_start_matches("addon:");
    let (status, body) = request(&app, "member-token-1", "DELETE", &format!("/api/addons/{id}"), Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(stored(&app, 1), (3, vec![kept.clone()]));
    assert_eq!(stored(&app, 2), (6, vec![kept]));
}
