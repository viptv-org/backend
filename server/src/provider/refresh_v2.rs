use super::*;
use crate::{
    account_api::{self, Error},
    App, ResourceLease,
};
use axum::{
    extract::{Path, State},
    Extension, Json,
};
use rusqlite::OptionalExtension;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

pub(crate) fn init(db: &Connection) -> rusqlite::Result<()> {
    let tx = db.unchecked_transaction()?;
    tx.execute_batch("CREATE TABLE IF NOT EXISTS provider_refresh_v2(
      provider_id INTEGER PRIMARY KEY REFERENCES providers(id) ON DELETE CASCADE,
      account_id INTEGER NOT NULL,token TEXT NOT NULL,state TEXT NOT NULL,
      requested_at INTEGER NOT NULL,started_at INTEGER,finished_at INTEGER,
      next_at INTEGER,error_code TEXT,counts TEXT);
      CREATE INDEX IF NOT EXISTS provider_refresh_due_v2 ON provider_refresh_v2(state,next_at,requested_at);")?;
    let has_generation: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('provider_refresh_v2') WHERE name='live_generation')",
        [], |row| row.get(0),
    )?;
    if !has_generation {
        tx.execute_batch(
            "ALTER TABLE provider_refresh_v2 ADD COLUMN live_generation INTEGER;
             ALTER TABLE provider_refresh_v2 ADD COLUMN live_configuration BLOB;
             ALTER TABLE provider_refresh_v2 ADD COLUMN live_observed_at INTEGER;",
        )?;
    }
    tx.commit()
}
fn storage(_: rusqlite::Error) -> &'static str {
    "provider_storage_unavailable"
}
fn available(db: &Connection, account: i64, id: i64) -> Result<bool, &'static str> {
    db.query_row("SELECT EXISTS(SELECT 1 FROM providers p JOIN provider_ownership o ON o.provider_id=p.id JOIN auth_accounts a ON a.id=o.account_id WHERE p.id=?1 AND o.account_id=?2 AND a.disabled=0 AND p.enabled=1 AND p.credentials_version=1 AND (p.enable_live=1 OR p.enable_movies=1 OR p.enable_series=1))",params![id,account],|r|r.get(0)).map_err(storage)
}
pub(super) fn enqueue(
    db: &Connection,
    account: i64,
    id: i64,
    replace: bool,
) -> Result<(), &'static str> {
    let token = uuid::Uuid::new_v4().to_string();
    if !available(db, account, id)? {
        db.execute("UPDATE provider_refresh_v2 SET token=?2,state='cancelled',finished_at=?3,next_at=NULL,error_code=NULL WHERE provider_id=?1",params![id,token,crate::util::now()]).map_err(storage)?;
        return Ok(());
    }
    db.execute("INSERT INTO provider_refresh_v2(provider_id,account_id,token,state,requested_at) VALUES(?1,?2,?3,'queued',?4)
      ON CONFLICT(provider_id) DO UPDATE SET account_id=excluded.account_id,token=excluded.token,state='queued',requested_at=excluded.requested_at,started_at=NULL,finished_at=NULL,next_at=NULL,error_code=NULL
      WHERE ?5 OR provider_refresh_v2.state NOT IN ('queued','running')",params![id,account,token,crate::util::now(),replace]).map_err(storage)?;
    Ok(())
}
pub(crate) fn prepare(db: &Connection) -> Result<(), &'static str> {
    db.execute("INSERT OR IGNORE INTO provider_refresh_v2(provider_id,account_id,token,state,requested_at)
      SELECT p.id,o.account_id,'initial','queued',?1 FROM providers p JOIN provider_ownership o ON o.provider_id=p.id JOIN auth_accounts a ON a.id=o.account_id WHERE p.credentials_version=1 AND p.enabled=1 AND a.disabled=0 AND (p.enable_live=1 OR p.enable_movies=1 OR p.enable_series=1)",[crate::util::now()]).map_err(storage)?;
    Ok(())
}
#[derive(Clone)]
pub(super) struct Guard {
    pub provider: i64,
    account: i64,
    token: String,
    configuration: [u8; 32],
    cancelled: Arc<AtomicBool>,
    deadline: Instant,
}
impl Guard {
    pub(super) fn validate(&self, db: &Connection) -> Result<(), String> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err("provider_refresh_cancelled".into());
        }
        if Instant::now() >= self.deadline {
            return Err("provider_refresh_timeout".into());
        }
        let current:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM provider_refresh_v2 WHERE provider_id=?1 AND account_id=?2 AND token=?3 AND state='running')",params![self.provider,self.account,self.token],|r|r.get(0)).map_err(storage)?;
        if !current || !available(db, self.account, self.provider)? {
            return Err("provider_refresh_cancelled".into());
        }
        if crate::sources::source_configuration(db, &format!("iptv:{}", self.provider))
            .map_err(|_| "provider_storage_unavailable")?
            != Some(self.configuration)
        {
            return Err("source_configuration_changed".into());
        }
        Ok(())
    }
    pub(super) fn complete(
        &self,
        db: &Connection,
        counts: &Value,
        refreshed_live: bool,
    ) -> Result<(), String> {
        self.validate(db)?;
        let now = crate::util::now();
        if refreshed_live {
            db.execute(
                "UPDATE provider_refresh_v2 SET
                   live_generation=(SELECT generation FROM provider_live_generations WHERE provider_id=?1),
                   live_configuration=?3,live_observed_at=?4
                 WHERE provider_id=?1 AND token=?2 AND state='running'",
                params![self.provider, self.token, self.configuration, now],
            ).map_err(storage)?;
        }
        db.execute("UPDATE provider_refresh_v2 SET state='succeeded',finished_at=?3,next_at=?3+21600,error_code=NULL,counts=?4 WHERE provider_id=?1 AND token=?2 AND state='running'",params![self.provider,self.token,now,counts.to_string()]).map_err(storage)?;
        Ok(())
    }
}
fn claim(db: &Connection) -> Result<Option<Guard>, &'static str> {
    let tx = db.unchecked_transaction().map_err(storage)?;
    let now = crate::util::now();
    tx.execute("UPDATE provider_refresh_v2 SET state='queued',error_code='provider_refresh_interrupted' WHERE state='running' AND started_at<=?1-245",[now]).map_err(storage)?;
    tx.execute("UPDATE provider_refresh_v2 SET state='queued' WHERE state IN ('succeeded','failed') AND next_at IS NOT NULL AND next_at<=?1",[now]).map_err(storage)?;
    let active: i64 = tx
        .query_row(
            "SELECT count(*) FROM provider_refresh_v2 WHERE state='running'",
            [],
            |r| r.get(0),
        )
        .map_err(storage)?;
    if active >= 2 {
        tx.commit().map_err(storage)?;
        return Ok(None);
    }
    let next:Option<(i64,i64)>=tx.query_row("SELECT r.provider_id,r.account_id FROM provider_refresh_v2 r WHERE r.state='queued'
      ORDER BY EXISTS(SELECT 1 FROM provider_refresh_v2 a WHERE a.account_id=r.account_id AND a.state='running'),
      COALESCE((SELECT MAX(a.started_at) FROM provider_refresh_v2 a WHERE a.account_id=r.account_id),0),r.requested_at,r.provider_id LIMIT 1",[],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(storage)?;
    let Some((provider, account)) = next else {
        tx.commit().map_err(storage)?;
        return Ok(None);
    };
    if !available(&tx, account, provider)? {
        tx.execute("UPDATE provider_refresh_v2 SET state='cancelled',next_at=NULL,finished_at=?2,error_code='source_configuration_changed' WHERE provider_id=?1",params![provider,now]).map_err(storage)?;
        tx.commit().map_err(storage)?;
        return Ok(None);
    }
    let configuration = crate::sources::source_configuration(&tx, &format!("iptv:{provider}"))
        .map_err(|_| "provider_storage_unavailable")?
        .ok_or("source_not_found")?;
    let token = uuid::Uuid::new_v4().to_string();
    tx.execute("UPDATE provider_refresh_v2 SET state='running',token=?2,started_at=?3,finished_at=NULL,error_code=NULL WHERE provider_id=?1",params![provider,token,now]).map_err(storage)?;
    tx.commit().map_err(storage)?;
    Ok(Some(Guard {
        provider,
        account,
        token,
        configuration,
        cancelled: Arc::new(AtomicBool::new(false)),
        deadline: Instant::now() + Duration::from_secs(240),
    }))
}
fn safe_error(raw: &str) -> &'static str {
    crate::service_errors::provider(raw).unwrap_or("provider_refresh_failed")
}
async fn run(service: ProviderService, guard: Guard) {
    struct CancelOnDrop(Arc<AtomicBool>);
    impl Drop for CancelOnDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }
    let _cancel_on_drop = CancelOnDrop(guard.cancelled.clone());
    let result = tokio::time::timeout(
        Duration::from_secs(240),
        service
            .for_account(guard.account)
            .sync_account(guard.provider, guard.clone()),
    )
    .await;
    let code = match result {
        Ok(Ok(_)) => return,
        Ok(Err(error)) => safe_error(&error),
        Err(_) => "provider_refresh_timeout",
    };
    guard.cancelled.store(true, Ordering::Release);
    let _=service.blocking(move |s| {
        s.lock()?.execute("UPDATE provider_refresh_v2 SET state='failed',finished_at=?3,next_at=?3+300,error_code=?4 WHERE provider_id=?1 AND token=?2 AND state='running'",params![guard.provider,guard.token,crate::util::now(),code]).map_err(storage)?;
        Ok(())
    }).await;
}
static REFRESH_WAKE: std::sync::OnceLock<Arc<tokio::sync::Notify>> = std::sync::OnceLock::new();
fn refresh_wake() -> &'static Arc<tokio::sync::Notify> {
    REFRESH_WAKE.get_or_init(|| Arc::new(tokio::sync::Notify::new()))
}

pub(crate) fn start(service: &ProviderService) {
    if service.vault.is_none() {
        if let Ok(db) = service.db.lock() {
            let _=db.execute("UPDATE provider_refresh_v2 SET state='failed',finished_at=?1,next_at=?1,error_code='secret_store_not_configured' WHERE state<>'cancelled'",[crate::util::now()]);
        }
        return;
    }
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let db = Arc::downgrade(&service.db);
    let client = service.client.clone();
    let vault = service.vault.clone();
    let network = service.semaphore.clone();
    #[cfg(test)]
    let fixture = service.allow_test_loopback;
    runtime.spawn(async move {
        let mut jobs=tokio::task::JoinSet::new();
        loop {
            while jobs.try_join_next().is_some() {}
            if jobs.len()<2 {
                let Some(db)=db.upgrade() else {break;};
                let mut service=ProviderService::new(db,client.clone());service.vault=vault.clone();service.semaphore=network.clone();
                #[cfg(test)] {service.allow_test_loopback=fixture;}
                let next=service.blocking(|s|claim(&*s.lock()?).map_err(str::to_owned)).await;
                if let Ok(Some(guard))=next {jobs.spawn(run(service,guard));continue;}
            }
            if db.strong_count()==0 {break;}
            tokio::select! {
                _ = refresh_wake().notified() => {},
                _ = tokio::time::sleep(Duration::from_secs(2)) => {},
                _ = jobs.join_next(), if !jobs.is_empty() => {}
            }
        }
    });
}
pub(super) fn status(db: &Connection, id: i64) -> Result<Value, &'static str> {
    db.query_row("SELECT state,requested_at,started_at,finished_at,error_code,counts,next_at FROM provider_refresh_v2 WHERE provider_id=?1",[id],|r| {
        let error:Option<String>=r.get(4)?;let counts:Option<String>=r.get(5)?;
        Ok(json!({"state":r.get::<_,String>(0)?,"requested_at":r.get::<_,i64>(1)?,"started_at":r.get::<_,Option<i64>>(2)?,"finished_at":r.get::<_,Option<i64>>(3)?,"error_code":error,"error":error.as_ref().map(|e|account_api::description(e)),"counts":counts.and_then(|s|serde_json::from_str::<Value>(&s).ok()),"next_at":r.get::<_,Option<i64>>(6)?}))
    }).optional().map_err(storage).map(|v|v.unwrap_or(json!({"state":"idle"})))
}
pub(crate) async fn get(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, Error> {
    account_api::work(app, lease, move |db, account| {
        super::connections_v2::managed(db, account, id)?;
        Ok(status(db, id)?)
    })
    .await
}
pub(crate) async fn request(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(id): Path<i64>,
) -> Result<(axum::http::StatusCode, Json<Value>), Error> {
    let configured = app.secret_vault.is_some();
    let result = account_api::work(app, lease, move |db, account| {
        super::connections_v2::managed(db, account, id)?;
        if !configured {
            return Err(Error::Code("secret_store_not_configured"));
        }
        if !available(db, account, id)? {
            return Err(Error::Code("catalog_unavailable"));
        }
        enqueue(db, account, id, false)?;
        refresh_wake().notify_one();
        Ok(status(db, id)?)
    })
    .await?;
    Ok((axum::http::StatusCode::ACCEPTED, result))
}
pub(crate) async fn cancel(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, Error> {
    account_api::work(app,lease,move |db,account| {
        super::connections_v2::managed(db,account,id)?;
        db.execute("UPDATE provider_refresh_v2 SET state='cancelled',token=?2,finished_at=?3,next_at=NULL,error_code=NULL WHERE provider_id=?1",params![id,uuid::Uuid::new_v4().to_string(),crate::util::now()]).map_err(storage)?;
        Ok(status(db,id)?)
    }).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::request as http;
    use axum::{extract::Query, response::IntoResponse, routing::get, Router};
    use base64::Engine;
    use std::sync::atomic::AtomicUsize;

    const REPLAYS_ONLY: usize = 4;
    const FULL_CATALOG: usize = 5;
    const ARCHIVE_DECLARED: usize = 6;

    fn sports_catalog(action: &str, mode: usize) -> Value {
        let groups = if mode == FULL_CATALOG { 200 } else { 300 };
        match action {
            "get_live_categories" => Value::Array((1..=groups).map(|id| {
                let name = if id == 1 {
                    "Sports (Replay)".to_owned()
                } else {
                    format!("Group {id}")
                };
                json!({"category_id":id,"category_name":name})
            }).collect()),
            "get_live_streams" if mode == REPLAYS_ONLY => json!([
                {"stream_id":1,"category_id":1,"name":"Private fixture A","epg_channel_id":" N/A "},
                {"stream_id":2,"category_id":1,"name":"Private fixture B","epg_channel_id":"0"},
                {"stream_id":3,"category_id":1,"name":"Private fixture C","epg_channel_id":null}
            ]),
            "get_live_streams" => Value::Array((1..=200).map(|id| {
                json!({"stream_id":id,"category_id":id,"name":format!("Channel {id}")})
            }).collect()),
            "get_vod_streams" if mode == FULL_CATALOG => json!([{"stream_id":21,"name":"Film"}]),
            "get_vod_streams" => json!([{"stream_id":22,"name":"Replacement"}]),
            "get_series" if mode == FULL_CATALOG => json!([{"series_id":31,"name":"Show"}]),
            _ => json!([]),
        }
    }

    struct Fixture {
        app: App,
        base: String,
        server: tokio::task::JoinHandle<()>,
        mode: Arc<AtomicUsize>,
        entered: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            self.server.abort();
        }
    }
    async fn fixture() -> Fixture {
        let mut app = crate::auth_integration_tests::fixture();
        let vault=Arc::new(crate::secret_store::Vault::from_json(&json!({"active":"fixture","keys":{"fixture":base64::engine::general_purpose::STANDARD.encode([7u8;32])}}).to_string()).unwrap());
        app.secret_vault = Some(vault.clone());
        app.providers.vault = Some(vault);
        app.providers.allow_test_loopback = true;
        let mode = Arc::new(AtomicUsize::new(0));
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let changing = mode.clone();
        let entering = entered.clone();
        let releasing = release.clone();
        let server = tokio::spawn(async move {
            axum::serve(listener,Router::new().route("/player_api.php",get(move |Query(q):Query<HashMap<String,String>>| {
                let mode=changing.load(Ordering::Acquire);let entered=entering.clone();let release=releasing.clone();
                async move {
                    let Some(action)=q.get("action") else {return Json(json!({"user_info":{"auth":1,"status":"Active","max_connections":3}})).into_response();};
                    if mode==1 {return (axum::http::StatusCode::SERVICE_UNAVAILABLE,"private upstream diagnostic").into_response();}
                    if mode==2 {return Json(json!([])).into_response();}
                    if mode==3 && action=="get_live_streams" {entered.notify_one();release.notified().await;}
                    if matches!(mode, REPLAYS_ONLY | FULL_CATALOG) {return Json(sports_catalog(action, mode)).into_response();}
                    Json(match action.as_str() {
                        "get_live_categories"=>json!([{"category_id":"9","category_name":"Zulu"},{"category_id":"1","category_name":"Alpha"}]),
                        "get_live_streams"=>json!([
                            {"stream_id":9,"num":2,"name":"Z first","category_id":"9",
                             "stream_icon":"http://art.invalid/logo.png",
                             "tv_archive":u8::from(mode == ARCHIVE_DECLARED),
                             "tv_archive_duration":if mode == ARCHIVE_DECLARED { 3 } else { 0 }},
                            {"stream_id":1,"name":"A second","category_id":"1"}
                        ]),
                        "get_vod_streams"=>json!([{"stream_id":21,"name":"Film (2020)","imdb_id":"tt1234567","container_extension":"mp4"}]),
                        "get_series"=>json!([{"series_id":31,"name":"Show (2021)","imdb_id":"tt7654321"}]),
                        _=>json!({}),
                    }).into_response()
                }
            }))).await.unwrap();
        });
        Fixture {
            app,
            base,
            server,
            mode,
            entered,
            release,
        }
    }
    async fn create(f: &Fixture) -> i64 {
        let (status,value)=http(&f.app,"member-token-1","POST","/api/iptv/connections",json!({"name":"Background fixture","url":f.base,"username":"private-user","password":"private-password"})).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{value}");
        value["id"].as_i64().unwrap()
    }
    async fn wait(f: &Fixture, id: i64, state: &str) -> Value {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let (code, value) = http(
                    &f.app,
                    "member-token-1",
                    "GET",
                    &format!("/api/iptv/connections/{id}/refresh"),
                    Value::Null,
                )
                .await;
                assert_eq!(code, axum::http::StatusCode::OK, "{value}");
                if value["state"] == state {
                    break value;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn only_a_successful_live_refresh_replaces_the_archive_observation() {
        let f = fixture().await;
        let id = create(&f).await;
        let guard = claim(&f.app.db.lock().unwrap()).unwrap().unwrap();
        let account = guard.account;
        let configuration = guard.configuration;
        let snapshot = || {
            f.app.db.lock().unwrap().query_row(
                "SELECT r.live_generation,r.live_configuration,r.live_observed_at,l.archive_status,l.archive_days
                 FROM provider_refresh_v2 r JOIN provider_live l ON l.provider_id=r.provider_id
                 JOIN provider_live_generations g ON g.provider_id=r.provider_id AND g.generation=r.live_generation
                 WHERE r.account_id=?1 AND r.provider_id=?2 AND l.stream_id='9'",
                params![account,id],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?, r.get::<_, i64>(2)?,
                        r.get::<_, String>(3)?, r.get::<_, Option<u32>>(4)?)),
            ).unwrap()
        };
        let refresh = async |mode| {
            f.mode.store(mode, Ordering::Release);
            let guard = {
                let db = f.app.db.lock().unwrap();
                enqueue(&db, account, id, true).unwrap();
                claim(&db).unwrap().unwrap()
            };
            run(f.app.providers.clone(), guard).await;
        };
        f.mode.store(ARCHIVE_DECLARED, Ordering::Release);
        run(f.app.providers.clone(), guard).await;
        let before = snapshot();
        assert_eq!(before.0, 1);
        assert_eq!(before.1, configuration);
        assert!(before.2 > 0);
        assert_eq!((before.3.as_str(), before.4), ("declared", Some(3)));
        let channels = || http(&f.app, "member-token-1", "GET", "/api/iptv/live/channels", Value::Null);
        let (_, live) = channels().await;
        refresh(REPLAYS_ONLY).await;
        assert_eq!(snapshot(), before);
        let enable_live = |enabled| {
            f.app.db.lock().unwrap().execute(
                "UPDATE providers SET enable_live=?2 WHERE id=?1", params![id, enabled],
            ).unwrap();
        };
        enable_live(false);
        refresh(0).await;
        assert_eq!(snapshot(), before);
        enable_live(true);
        refresh(0).await;
        let denied = snapshot();
        assert_eq!(denied.0, 2);
        assert_eq!((denied.3.as_str(), denied.4), ("disabled", None));
        let (_, after) = channels().await;
        assert_eq!(live["items"], after["items"]);
        assert!(!live.to_string().contains("archive"));
        refresh(2).await;
        assert_eq!(channels().await.1["items"], json!([]));
    }

    #[tokio::test]
    async fn incomplete_live_catalog_fails_first_refresh_and_preserves_last_success() {
        async fn refresh(f: &Fixture, id: i64, mode: usize) -> Value {
            f.mode.store(mode, Ordering::Release);
            let path = format!("/api/iptv/connections/{id}/refresh");
            let (code, _) = http(&f.app, "member-token-1", "POST", &path, Value::Null).await;
            assert_eq!(code, axum::http::StatusCode::ACCEPTED);
            let guard = claim(&f.app.db.lock().unwrap()).unwrap().unwrap();
            run(f.app.providers.clone(), guard).await;
            let (code, result) = http(&f.app, "member-token-1", "GET", &path, Value::Null).await;
            assert_eq!(code, axum::http::StatusCode::OK);
            result
        }

        async fn channels(f: &Fixture) -> Value {
            let (code, page) = http(
                &f.app, "member-token-1", "GET", "/api/iptv/live/channels", Value::Null,
            ).await;
            assert_eq!(code, axum::http::StatusCode::OK);
            page
        }

        let f = fixture().await;
        let id = create(&f).await;
        let first = refresh(&f, id, REPLAYS_ONLY).await;
        assert_eq!(first["state"], "failed");
        assert_eq!(first["error_code"], "provider_refresh_incomplete");
        assert_eq!(
            first["error"],
            "The live channel list looks incomplete. Try syncing again later."
        );
        assert!(first["counts"].is_null());
        assert_eq!(channels(&f).await["generation"], 0);

        let success = refresh(&f, id, FULL_CATALOG).await;
        assert_eq!(success["state"], "succeeded");
        assert_eq!(success["counts"]["live"], 200);
        assert!(success["error_code"].is_null());
        let before = channels(&f).await;
        assert_eq!(before["generation"], 1);
        f.app.db.lock().unwrap().execute(
            "INSERT INTO provider_cache(provider_id,cache_key,expires_at,payload) VALUES(?1,'get_short_epg:1',?2,'listing')",
            params![id, crate::util::now() + 300],
        ).unwrap();

        let failed = refresh(&f, id, REPLAYS_ONLY).await;
        assert_eq!(failed["state"], "failed");
        assert_eq!(failed["error_code"], "provider_refresh_incomplete");
        assert_eq!(failed["counts"], success["counts"]);
        assert_eq!(channels(&f).await, before);
        let db = f.app.db.lock().unwrap();
        let retained = db.query_row(
            "SELECT (SELECT count(*) FROM provider_vod WHERE provider_id=?1 AND stream_id IN ('21','31')),
                    (SELECT count(*) FROM provider_live_categories_v2 WHERE provider_id=?1),
                    (SELECT payload FROM provider_cache WHERE provider_id=?1 AND cache_key='get_short_epg:1')",
            [id],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?)),
        ).unwrap();
        assert_eq!(retained, (2, 200, "listing".to_string()));
    }

    #[tokio::test]
    async fn initial_background_refresh_is_atomic_and_failed_refresh_retains_snapshot() {
        let f = fixture().await;
        start(&f.app.providers);
        let id = create(&f).await;
        let success = wait(&f, id, "succeeded").await;
        assert_eq!(success["counts"]["live"], 2);
        assert_eq!(success["counts"]["vod"], 1);
        assert_eq!(success["counts"]["series"], 1);
        assert!(success["next_at"].as_i64().unwrap() > crate::util::now() + 21000);
        let path = format!("/api/iptv/connections/{id}/refresh");
        assert_eq!(
            http(&f.app, "member-token-2", "GET", &path, Value::Null)
                .await
                .0,
            axum::http::StatusCode::NOT_FOUND
        );
        for method in ["POST", "DELETE"] {
            let (status, error) = http(&f.app, "member-token-2", method, &path, Value::Null).await;
            assert_eq!(status, axum::http::StatusCode::NOT_FOUND);
            assert_eq!(error["error_code"], "provider_not_found");
        }
        let (_, before) = http(
            &f.app,
            "member-token-1",
            "GET",
            "/api/iptv/live/channels",
            Value::Null,
        )
        .await;
        assert_eq!(before["items"][0]["name"], "Z first");
        assert_eq!(before["items"][1]["name"], "A second");
        f.app
            .db
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO favorites(profile_id,id,type,name) VALUES(1,?1,'live','Saved')",
                [format!("iptv:{id}:9")],
            )
            .unwrap();
        f.mode.store(1, Ordering::Release);
        assert_eq!(
            http(&f.app, "member-token-1", "POST", &path, Value::Null)
                .await
                .0,
            axum::http::StatusCode::ACCEPTED
        );
        let failed = wait(&f, id, "failed").await;
        assert_eq!(failed["error_code"], "provider_unavailable");
        assert!(!failed.to_string().contains("private upstream"));
        let (_, after) = http(
            &f.app,
            "member-token-1",
            "GET",
            "/api/iptv/live/channels",
            Value::Null,
        )
        .await;
        assert_eq!(before, after);
        f.mode.store(2, Ordering::Release);
        http(&f.app, "member-token-1", "POST", &path, Value::Null).await;
        wait(&f, id, "succeeded").await;
        let (_, empty) = http(
            &f.app,
            "member-token-1",
            "GET",
            "/api/iptv/live/channels",
            Value::Null,
        )
        .await;
        assert!(empty["items"].as_array().unwrap().is_empty());
        assert_ne!(empty["generation"], before["generation"]);
        assert_eq!(
            f.app
                .db
                .lock()
                .unwrap()
                .query_row("SELECT count(*) FROM favorites", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
    }
    #[tokio::test]
    async fn live_channels_keep_unique_provider_or_fallback_numbers_across_resyncs() {
        let f = fixture().await;
        start(&f.app.providers);
        let id = create(&f).await;
        wait(&f, id, "succeeded").await;
        async fn numbers(f: &Fixture) -> Vec<(String, u64)> {
            let (_, page) = http(&f.app, "member-token-1", "GET", "/api/iptv/live/channels", Value::Null).await;
            page["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| (item["name"].as_str().unwrap().to_owned(), item["number"].as_u64().unwrap()))
                .collect()
        }
        let first = numbers(&f).await;
        assert_eq!(first, vec![("Z first".into(), 2), ("A second".into(), 3)]);
        let stored: (Option<i64>, i64) = f.app.db.lock().unwrap().query_row("SELECT provider_number,number FROM provider_live WHERE id=?1", [format!("iptv:{id}:1")], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!(stored, (None, 3));
        let path = format!("/api/iptv/connections/{id}/refresh");
        f.mode.store(1, Ordering::Release);
        http(&f.app, "member-token-1", "POST", &path, Value::Null).await;
        wait(&f, id, "failed").await;
        f.mode.store(0, Ordering::Release);
        http(&f.app, "member-token-1", "POST", &path, Value::Null).await;
        wait(&f, id, "succeeded").await;
        assert_eq!(numbers(&f).await, first);
    }
    #[tokio::test]
    async fn cancelled_inflight_refresh_cannot_publish_late_catalog() {
        let f = fixture().await;
        let id = create(&f).await;
        f.app.db.lock().unwrap().execute("INSERT INTO provider_live(id,provider_id,stream_id,name) VALUES(?1,?2,'77','Previous')",params![format!("iptv:{id}:77"),id]).unwrap();
        f.mode.store(3, Ordering::Release);
        let guard = claim(&f.app.db.lock().unwrap()).unwrap().unwrap();
        let job = tokio::spawn(run(f.app.providers.clone(), guard));
        tokio::time::timeout(Duration::from_secs(3), f.entered.notified())
            .await
            .unwrap();
        let (_, cancelled) = http(
            &f.app,
            "member-token-1",
            "DELETE",
            &format!("/api/iptv/connections/{id}/refresh"),
            Value::Null,
        )
        .await;
        assert_eq!(cancelled["state"], "cancelled");
        f.release.notify_one();
        tokio::time::timeout(Duration::from_secs(3), job)
            .await
            .unwrap()
            .unwrap();
        let db = f.app.db.lock().unwrap();
        assert_eq!(status(&db, id).unwrap()["state"], "cancelled");
        assert_eq!(
            db.query_row(
                "SELECT name FROM provider_live WHERE provider_id=?1",
                [id],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            "Previous"
        );
    }
    #[tokio::test]
    async fn expired_claims_and_configuration_changes_invalidate_old_workers() {
        let f = fixture().await;
        let id = create(&f).await;
        let db = f.app.db.lock().unwrap();
        let first = claim(&db).unwrap().unwrap();
        assert!(claim(&db).unwrap().is_none());
        db.execute(
            "UPDATE provider_refresh_v2 SET started_at=?2 WHERE provider_id=?1",
            params![id, crate::util::now() - 246],
        )
        .unwrap();
        let second = claim(&db).unwrap().unwrap();
        assert_ne!(first.token, second.token);
        assert!(first.validate(&db).is_err());
        second.validate(&db).unwrap();
        db.execute("UPDATE providers SET enable_movies=0 WHERE id=?1", [id])
            .unwrap();
        assert!(second.complete(&db, &json!({}), true).is_err());
        let unobserved: bool = db.query_row(
            "SELECT live_configuration IS NULL AND live_observed_at IS NULL
             FROM provider_refresh_v2 WHERE provider_id=?1",
            [id], |row| row.get(0),
        ).unwrap();
        assert!(unobserved);
        enqueue(&db, 1, id, true).unwrap();
        assert_eq!(status(&db, id).unwrap()["state"], "queued");
    }
    #[tokio::test]
    async fn queue_bounds_claims_and_gives_another_account_the_next_slot() {
        let f = fixture().await;
        let first = create(&f).await;
        let (status, _) = http(
            &f.app,
            "member-token-1",
            "POST",
            "/api/iptv/connections",
            json!({"name":"Second","url":f.base,"username":"second","password":"password"}),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK);
        f.app.db.lock().unwrap().execute_batch("UPDATE auth_accounts SET role='member' WHERE id=1; UPDATE auth_accounts SET role='owner' WHERE id=2;").unwrap();
        let (status,other)=http(&f.app,"member-token-2","POST","/api/iptv/connections",json!({"name":"Other account","url":f.base,"username":"private-user","password":"private-password"})).await;
        assert_eq!(status, axum::http::StatusCode::OK);
        f.app.db.lock().unwrap().execute_batch("UPDATE auth_accounts SET role='member' WHERE id=2; UPDATE auth_accounts SET role='owner' WHERE id=1;").unwrap();
        let db = f.app.db.lock().unwrap();
        assert_eq!(claim(&db).unwrap().unwrap().provider, first);
        assert_eq!(
            claim(&db).unwrap().unwrap().provider,
            other["id"].as_i64().unwrap()
        );
        assert!(claim(&db).unwrap().is_none());
    }
    #[tokio::test]
    async fn missing_keyring_reports_failure_instead_of_queueing_forever() {
        let mut f = fixture().await;
        let id = create(&f).await;
        f.app.secret_vault = None;
        f.app.providers.vault = None;
        start(&f.app.providers);
        assert_eq!(
            status(&f.app.db.lock().unwrap(), id).unwrap()["error_code"],
            "secret_store_not_configured"
        );
        let (status, error) = http(
            &f.app,
            "member-token-1",
            "POST",
            &format!("/api/iptv/connections/{id}/refresh"),
            Value::Null,
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(error["error_code"], "secret_store_not_configured");
    }
}
