use super::*;
use crate::secret_store::Vault;
use base64::Engine;

fn vault() -> Vault {
    Vault::from_json(
        &json!({"active":"fixture","keys":{"fixture":base64::engine::general_purpose::STANDARD.encode([7u8;32])}})
            .to_string(),
    )
    .unwrap()
}

#[test]
fn private_xtream_connections_migrate_into_owned_providers_and_reseal() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(
        "PRAGMA foreign_keys=ON;
         CREATE TABLE auth_accounts(id INTEGER PRIMARY KEY,disabled INTEGER NOT NULL);
         INSERT INTO auth_accounts VALUES(1,0);
         CREATE TABLE profiles(id INTEGER PRIMARY KEY,name TEXT NOT NULL);
         INSERT INTO profiles VALUES(1,'Profile');
         CREATE TABLE engine_xtream_connections(
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            account_id INTEGER NOT NULL,
            profile_id INTEGER NOT NULL REFERENCES profiles(id) ON DELETE CASCADE,
            revision INTEGER NOT NULL,
            enabled INTEGER NOT NULL,
            secret TEXT NOT NULL,
            UNIQUE(account_id,profile_id));
         CREATE TABLE engine_profile_configuration(
            profile_id INTEGER PRIMARY KEY REFERENCES profiles(id) ON DELETE CASCADE,
            account_id INTEGER NOT NULL,
            revision INTEGER NOT NULL,
            value TEXT NOT NULL);",
    )
    .unwrap();
    init(&db).unwrap();
    let vault = vault();
    let sealed = vault
        .seal(
            1,
            "xtream-profile",
            "1:5",
            json!({
                "server_url":"https://provider.example",
                "username":"fixture-user",
                "password":"fixture-password"
            })
            .to_string()
            .as_bytes(),
        )
        .unwrap();
    db.execute(
        "INSERT INTO engine_xtream_connections(id,account_id,profile_id,revision,enabled,secret) VALUES(5,1,1,2,1,?1)",
        [&sealed],
    )
    .unwrap();
    let configuration = json!({
        "scope":{"connection_id":"server","account_id":"1","profile_id":"1","revision":3},
        "mode":"Server",
        "name":"Profile",
        "avatar_id":null,
        "browsing_plugin":"stremio",
        "assignments":[{
            "connection_id":"xtream:5",
            "enabled":["LiveTv","Sources"]
        }]
    });
    db.execute(
        "INSERT INTO engine_profile_configuration VALUES(1,1,3,?1)",
        [configuration.to_string()],
    )
    .unwrap();

    migrate_xtream_connections(&db, &vault).unwrap();

    let provider: i64 = db
        .query_row("SELECT id FROM providers", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        db.query_row(
            "SELECT account_id FROM provider_ownership WHERE provider_id=?1",
            [provider],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
    assert_eq!(
        db.query_row(
            "SELECT enable_live,enable_movies,enable_series,credentials_version,filter_adult FROM providers WHERE id=?1",
            [provider],
            |r| Ok((r.get::<_, bool>(0)?, r.get::<_, bool>(1)?, r.get::<_, bool>(2)?, r.get::<_, i64>(3)?, r.get::<_, bool>(4)?))
        )
        .unwrap(),
        (true, false, false, 1, true)
    );
    let secret: String = db
        .query_row(
            "SELECT secret FROM provider_credentials_v2 WHERE provider_id=?1",
            [provider],
            |r| r.get(0),
        )
        .unwrap();
    let opened = vault
        .open(1, "xtream", &provider.to_string(), &secret)
        .unwrap();
    let credentials: Value = serde_json::from_slice(opened.expose()).unwrap();
    assert_eq!(credentials["url"], "https://provider.example");
    assert_eq!(credentials["username"], "fixture-user");
    assert_eq!(credentials["password"], "fixture-password");
    assert_eq!(
        db.query_row("SELECT count(*) FROM engine_xtream_connections", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap(),
        0
    );
    let (revision, value): (i64, String) = db
        .query_row(
            "SELECT revision,value FROM engine_profile_configuration WHERE profile_id=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(revision, 4);
    let configuration: viptv_engine::profile::ProfileConfiguration =
        serde_json::from_str(&value).unwrap();
    assert_eq!(configuration.scope.revision, 4);
    assert!(
        configuration
            .assignments
            .iter()
            .all(|assignment| assignment.connection_id != "xtream:5")
    );
    let assignment = configuration
        .assignments
        .iter()
        .find(|assignment| assignment.connection_id == format!("iptv:{provider}"))
        .unwrap();
    assert!(assignment
        .enabled
        .contains(&viptv_engine::capabilities::Capability::LiveTv));
    assert!(assignment
        .enabled
        .contains(&viptv_engine::capabilities::Capability::Sources));

    migrate_xtream_connections(&db, &vault).unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM providers", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
}
