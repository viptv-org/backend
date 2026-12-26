use crate::{router, App};
use axum::{
    body::{to_bytes, Body},
    http::{Method, Request, StatusCode},
};
use rusqlite::Connection;
use serde_json::Value;
use tower::ServiceExt;

// Erase each test future before Tokio instantiates the scheduler for it.
#[track_caller]
pub(crate) fn spawn<F>(future: F) -> tokio::task::JoinHandle<F::Output>
where
    F: std::future::Future + Send + 'static,
    F::Output: Send + 'static,
{
    let future: futures::future::BoxFuture<'static, F::Output> = Box::pin(future);
    tokio::spawn(future)
}

pub(crate) async fn stamped<T>(
    action: impl std::future::Future<Output = T>,
) -> (T, std::ops::RangeInclusive<i64>) {
    let before = crate::util::now();
    let output = action.await;
    (output, before..=crate::util::now())
}

pub(crate) async fn eventually<T>(what: &str, mut poll: impl AsyncFnMut() -> Option<T>) -> T {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        if let Some(value) = poll().await {
            return value;
        }
        assert!(std::time::Instant::now() < deadline, "{what} within 60 s");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

pub(crate) struct StoppedClock {
    _held: std::sync::mpsc::Sender<()>,
}

impl StoppedClock {
    // A running blocking task keeps the paused clock from jumping ahead while sockets are busy.
    pub(crate) fn new() -> Self {
        let (held, stopped) = std::sync::mpsc::channel::<()>();
        tokio::time::pause();
        tokio::task::spawn_blocking(move || stopped.recv_timeout(std::time::Duration::from_secs(60)));
        Self { _held: held }
    }

    pub(crate) async fn pass(&self, time: std::time::Duration) {
        tokio::time::advance(time).await;
    }
}

impl Drop for StoppedClock {
    fn drop(&mut self) {
        tokio::time::resume();
    }
}

pub(crate) fn vault() ->std::sync::Arc<crate::secret_store::Vault> {
    use base64::Engine;
    std::sync::Arc::new(crate::secret_store::Vault::from_json(
        &serde_json::json!({"active":"fixture","keys":{"fixture":base64::engine::general_purpose::STANDARD.encode([7u8;32])}}).to_string()
    ).unwrap())
}

pub(crate) fn configure_vault(app: &mut App) {
    let vault = vault();
    app.secret_vault = Some(vault.clone());
    app.providers.vault = Some(vault.clone());
    app.addons.vault = Some(vault);
}

pub(crate) fn encrypt_fixture_sources(app: &App) {
    let db = app.db.lock().unwrap();
    let vault = app.secret_vault.as_ref().unwrap();
    encrypt_fixture_db(&db, vault);
}
pub(crate) fn encrypt_fixture_db(db: &Connection, vault: &crate::secret_store::Vault) {
    use rusqlite::params;
    let providers = db.prepare("SELECT p.id,o.account_id,p.url,p.username,p.password FROM providers p JOIN provider_ownership o ON o.provider_id=p.id WHERE credentials_version=0").unwrap()
        .query_map([], |r| Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,String>(4)?))).unwrap().collect::<Result<Vec<_>,_>>().unwrap();
    for (id, account, url, username, password) in providers {
        let secret = vault
            .seal(
                account,
                "xtream",
                &id.to_string(),
                serde_json::json!({"url":url,"username":username,"password":password})
                    .to_string()
                    .as_bytes(),
            )
            .unwrap();
        db.execute(
            "INSERT INTO provider_credentials_v2 VALUES(?1,?2,?3)",
            params![id, account, secret],
        )
        .unwrap();
        db.execute(
            "UPDATE providers SET url='',username='',password='',credentials_version=1 WHERE id=?1",
            [id],
        )
        .unwrap();
        let cache = db
            .prepare("SELECT cache_key,payload FROM provider_cache WHERE provider_id=?1")
            .unwrap()
            .query_map([id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        use sha2::{Digest, Sha256};
        for (key, payload) in cache {
            let record = format!("{id}:{:x}", Sha256::digest(key.as_bytes()));
            let secret = vault
                .seal(account, "xtream-cache", &record, payload.as_bytes())
                .unwrap();
            db.execute(
                "UPDATE provider_cache SET payload=?3 WHERE provider_id=?1 AND cache_key=?2",
                params![id, key, secret],
            )
            .unwrap();
        }
    }
    let addons = db.prepare("SELECT id,account_id,manifest_url,manifest FROM addons WHERE credentials_version=0 AND account_id>0").unwrap()
        .query_map([], |r| Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?))).unwrap().collect::<Result<Vec<_>,_>>().unwrap();
    for (id, account, url, manifest) in addons {
        let manifest: Value = serde_json::from_str(&manifest).unwrap();
        let secret = vault
            .seal_addon(
                account,
                &id.to_string(),
                serde_json::json!({"url":url,"manifest":manifest})
                    .to_string()
                    .as_bytes(),
            )
            .unwrap();
        db.execute(
            "INSERT INTO addon_credentials_v2 VALUES(?1,?2,?3)",
            params![id, account, secret],
        )
        .unwrap();
        db.execute("UPDATE addons SET manifest_url=?2,manifest='{}',credentials_version=1,credentials_revision='fixture' WHERE id=?1",params![id,format!("sealed:addon:{id}")]).unwrap();
    }
}

pub(crate) fn app_with_db(db: Connection) -> App {
    app_with_vault(db, None)
}

pub(crate) fn app_with_vault(db: Connection, vault: Option<std::sync::Arc<crate::secret_store::Vault>>) -> App {
    let mut app = App::with_vault(db, reqwest::Client::new(), vault).unwrap();
    app.direct_probe = std::sync::Arc::new(crate::gateway::direct_probe::Probe::protocol_fixture());
    app
}

pub(crate) fn app() -> App {
    app_with_db(Connection::open_in_memory().unwrap())
}

pub(crate) fn request<'a>(
    app: &'a App,
    token: &'a str,
    method: &'a str,
    path: &'a str,
    body: Value,
) -> futures::future::BoxFuture<'a, (StatusCode, Value)> {
    Box::pin(async move {
        let response = router(app.clone())
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header("authorization", format!("Bearer {token}"))
                    .header("content-type", "application/json")
                    .body(
                        if body.is_null()
                            && (method == "GET" || method == "DELETE" || path.ends_with("/heartbeat"))
                        {
                            Body::empty()
                        } else {
                            Body::from(body.to_string())
                        },
                    )
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    })
}

pub(crate) fn sync_path(profile: i64, revisions: &Value) -> String {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    for (key, value) in revisions.as_object().unwrap() {
        query.append_pair(key, value.as_str().unwrap());
    }
    format!("/api/v4/profiles/{profile}/sync?{}", query.finish())
}

pub(crate) fn is_port_probe(method: &Method, path: &str) -> bool {
    // The host probes every new loopback listener with safe requests to /.
    path == "/" && method.is_safe()
}

pub(crate) async fn send_port_probe(address: std::net::SocketAddr) {
    reqwest::Client::new()
        .head(format!("http://{address}/"))
        .send()
        .await
        .expect("HEAD / port probe")
        .error_for_status()
        .expect("fake server answers the host port probe");
}

#[derive(Clone, Default)]
pub(crate) struct CapturedLogs(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl CapturedLogs {
    pub(crate) fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

impl std::io::Write for CapturedLogs {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub(crate) fn capture_logs(level: tracing::Level) -> (tracing::Dispatch, CapturedLogs) {
    // Parallel tests' scoped subscribers otherwise cache INFO callsites as disabled.
    let _ = tracing::subscriber::set_global_default(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_writer(std::io::sink)
            .finish(),
    );
    let logs = CapturedLogs::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(level)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    (tracing::Dispatch::new(subscriber), logs)
}
