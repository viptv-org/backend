use super::*;
use crate::{
    test_support::{app_with_vault, encrypt_fixture_sources, eventually, request, vault},
    App,
};
use axum::{http::StatusCode, routing::get, Json, Router};
use serde_json::json;
use std::path::Path;

fn open(dir: &Path) -> Connection {
    Connection::open(dir.join("viptv.sqlite")).unwrap()
}

fn started(dir: &Path) -> App {
    started_with(dir, Some(vault()))
}

fn started_with(dir: &Path, vault: Option<Arc<Vault>>) -> App {
    let mut app = app_with_vault(open(dir), vault);
    app.addons.allow_test_loopback = true;
    assert!(app.read_pool.is_pooled());
    app
}

fn keys(app: &App) -> Vec<String> {
    let db = app.db.lock().unwrap();
    let mut rows = db.prepare("SELECT cache_key FROM api_swr_cache_v1 ORDER BY cache_key").unwrap();
    let keys = rows.query_map([], |row| row.get(0)).unwrap();
    keys.map(Result::unwrap).collect()
}

fn store(app: &App, key: &str, secs: i64) {
    swr_write(&app.db.lock().unwrap(), &app.addons.stored_keys.of(key), &json!([key]), secs, secs);
}

fn stored(app: &App, key: &str) -> Option<Value> {
    swr_read(&app.db.lock().unwrap(), &app.addons.stored_keys.of(key)).map(|(value, _)| value)
}

async fn listed(app: &App) -> Vec<String> {
    let (status, page) = request(app, "member-token-1", "GET", "/api/discover?type=movie", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let cards = page["cards"].as_array().unwrap();
    cards.iter().map(|card| card["identity"]["id"].as_str().unwrap().to_owned()).collect()
}

#[tokio::test]
async fn a_list_is_kept_under_a_digest_and_served_after_a_restart() {
    let reads = Arc::new(AtomicUsize::new(0));
    let counted = reads.clone();
    let films = get(move || {
        counted.fetch_add(1, Ordering::SeqCst);
        async { Json(json!({"metas":[{"id":"tt0000001","type":"movie","name":"One"},{"id":"tt0000002","type":"movie","name":"Two"}]})) }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let routes = Router::new().route("/films/catalog/:kind/:catalog", films);
    let addon = crate::test_support::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let mut app = crate::auth_integration_tests::seeded(app_with_vault(open(dir.path()), Some(vault())));
    app.addons.allow_test_loopback = true;
    let manifest = json!({"id":"films","name":"Films","resources":["catalog"],"types":["movie"],"catalogs":[{"id":"top","type":"movie"}]});
    app.db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO addons(id,name,manifest_url,manifest,account_id)VALUES(4,'Films',?1,?2,1)",
            params![format!("http://{address}/films/manifest.json"), manifest.to_string()],
        )
        .unwrap();
    encrypt_fixture_sources(&app);
    let first = listed(&app).await;
    assert_eq!(first, ["tt0000001", "tt0000002"]);
    let kept = eventually("the list is stored", async || Some(keys(&app)).filter(|keys| !keys.is_empty())).await;
    let app = started(dir.path());
    assert_eq!(listed(&app).await, first);
    assert_eq!(reads.load(Ordering::SeqCst), 1, "the add-on isn't asked again");
    let hex = |text: &str, length: usize| text.len() == length && text.bytes().all(|byte| byte.is_ascii_hexdigit());
    let digest = |key: &String| {
        key.strip_prefix("hmac-sha256:")
            .and_then(|key| key.split_once(':'))
            .is_some_and(|(form, digest)| hex(form, 8) && hex(digest, 64))
    };
    assert!(kept.len() == 1 && kept.iter().all(digest), "{kept:?}");
    addon.abort();
}

#[tokio::test]
async fn entries_under_an_earlier_key_are_removed_at_the_start() {
    let dir = tempfile::tempdir().unwrap();
    let app = started(dir.path());
    store(&app, "kept", 600);
    for key in (0..45).map(|n| format!("addon_swr:{n}")).chain([
        "v4_recs:movie:tt1".into(),
        "simkl_recs:Movie:tt1".into(),
        format!("sha256:{}", "0a".repeat(32)),
    ]) {
        app.db
            .lock()
            .unwrap()
            .execute("INSERT INTO api_swr_cache_v1 VALUES(?1,'[]',?2,?2,0)", params![key, util::now() + 600])
            .unwrap();
    }
    assert_eq!(keys(&app).len(), 49);
    drop(app);
    let app = started(dir.path());
    assert_eq!(stored(&app, "kept"), Some(json!(["kept"])));
    assert_eq!(keys(&app).len(), 1, "{:?}", keys(&app));
}

#[tokio::test]
async fn expired_entries_are_removed_with_the_next_entry_and_at_the_start() {
    let dir = tempfile::tempdir().unwrap();
    let app = started(dir.path());
    store(&app, "expired", -1);
    assert_eq!(keys(&app).len(), 1);
    store(&app, "valid", 600);
    let after_the_next_entry = keys(&app);
    store(&app, "expired later", -1);
    drop(app);
    let app = started(dir.path());
    assert_eq!((after_the_next_entry.len(), keys(&app).len()), (1, 1));
    assert_eq!(stored(&app, "valid"), Some(json!(["valid"])));
}

#[tokio::test]
async fn a_start_with_another_secret_or_without_one_begins_empty() {
    let other = || {
        let keyring = json!({"active":"other","keys":{"other":"CQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQk="}});
        Some(Arc::new(Vault::from_json(&keyring.to_string()).unwrap()))
    };
    let dir = tempfile::tempdir().unwrap();
    let mut started_with_entries = Vec::new();
    for vault in [Some(vault()), Some(vault()), other(), other(), None, None, Some(vault())] {
        let app = started_with(dir.path(), vault);
        started_with_entries.push((keys(&app).len(), stored(&app, "list").is_some()));
        store(&app, "list", 600);
        assert_eq!(stored(&app, "list"), Some(json!(["list"])));
    }
    let (empty, kept) = ((0, false), (1, true));
    assert_eq!(started_with_entries, [empty, kept, empty, kept, empty, empty, empty]);
}
