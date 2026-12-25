use crate::util::{now, validate_url};
use futures::{stream, StreamExt};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, RwLock, Weak},
    time::Duration,
};
use tokio::sync::Semaphore;

pub(crate) mod cinemeta;
#[cfg(test)]
mod cinemeta_tests;
pub(crate) mod credentials_v2;
mod discover;
mod engine;
mod extras;
pub(crate) mod http_v2;
#[cfg(test)]
mod http_v2_tests;
pub(crate) mod logo;
mod public_meta;
mod subtitles;
pub(crate) mod tracking;
pub(crate) mod tracking_http;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tracking_tests;
#[cfg(test)]
mod tracking_library_tests;

#[cfg(test)]
use discover::{enrich_episode_art, episode_art_url};
#[cfg(test)]
use extras::catalog_extra;
pub use extras::supports;
pub(crate) use discover::declares_meta;
pub(crate) use discover::{addon_failures_value, AddonFailure, CatalogRow};
#[cfg(test)]
pub(super) use extras::MAX_EXTRA_OPTION;
use extras::{bounded_exact_text, bounded_text, catalog_extras, CatalogExtra};

type CachedResponses = Arc<Mutex<HashMap<String, (i64, Value, usize)>>>;
type CachedEntriesValue = Arc<(Vec<(i64, String, Value)>, Vec<(i64, String)>)>;
type CachedEntries = Arc<RwLock<HashMap<i64, (String, i64, i64, CachedEntriesValue)>>>;
#[derive(Hash, PartialEq, Eq, Clone)]
struct MetaLookupKey {
    account: i64,
    revision: String,
    selected: bool,
    kind: String,
    id: String,
    scoped: String,
}
type CachedMetaResults = Arc<Mutex<HashMap<MetaLookupKey, (i64, Value, i64)>>>;
type CachedFailures = Arc<Mutex<HashMap<String, (i64, String)>>>;
type FetchFlight = tokio::sync::OnceCell<Result<Value, String>>;
pub use viptv_provider::discover::{DiscoveryPlan, DiscoveryRequest as DiscoverOptions};

const NEGATIVE_TTL: i64 = 60;
const SUBTITLE_NEGATIVE_TTL: i64 = 3;
const META_NOT_FOUND_TTL: i64 = 60;
const SEARCH_AUTH_LIMIT: u32 = 3;
const SEARCH_AUTH_WINDOW: i64 = 10 * 60;
const SEARCH_COOLDOWN: i64 = 15 * 60;

#[derive(Default)]
struct SearchHealth {
    failures: u32,
    last_failure: i64,
    cooldown_until: i64,
}
#[derive(Clone)]
pub struct Addons {
    db: Arc<Mutex<Connection>>,
    pub(crate) read_pool: Option<crate::db_pool::DbReadPool>,
    cache: CachedResponses,
    entries_cache: CachedEntries,
    flights: Arc<Mutex<HashMap<String, Weak<FetchFlight>>>>,
    gate: Arc<Semaphore>,
    manifest_gate: Arc<Semaphore>,
    subtitle_gate: Arc<Semaphore>,
    negative_ttl: i64,
    account_id: i64,
    engine_ids: Option<Arc<std::collections::HashSet<i64>>>,
    pub(crate) vault: Option<Arc<crate::secret_store::Vault>>,
    pub(crate) stored_keys: crate::db_pool::StoredKeys,
    pub(crate) logos: Arc<logo::Cache>,
    public_meta: Arc<public_meta::Cache>,
    protected_fetch: bool,
    meta_results: CachedMetaResults,
    fetch_failures: CachedFailures,
    search_health: Arc<Mutex<HashMap<i64, SearchHealth>>>,
    pub(crate) tracking_queue: Arc<tracking::Queue>,
    pub(crate) page_deadline: Duration,
    #[cfg(test)]
    pub(crate) allow_test_loopback: bool,
}
impl Addons {
    pub fn new(db: Arc<Mutex<Connection>>) -> Result<Self, String> {
        {
            let mut db = db.lock().map_err(|_| "Database unavailable")?;
            let tx = db
                .transaction()
                .map_err(|_| "Database initialization failed")?;
            tx.execute_batch("CREATE TABLE IF NOT EXISTS addons(id INTEGER PRIMARY KEY,name TEXT NOT NULL,manifest_url TEXT UNIQUE NOT NULL,enabled INTEGER NOT NULL DEFAULT 1,manifest TEXT NOT NULL,priority INTEGER NOT NULL DEFAULT 0);").map_err(|_| "Database initialization failed")?;
            let has_priority = {
                let mut stmt = tx
                    .prepare("PRAGMA table_info(addons)")
                    .map_err(|_| "Database initialization failed")?;
                let columns = stmt
                    .query_map([], |r| r.get::<_, String>(1))
                    .map_err(|_| "Database initialization failed")?;
                columns
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|_| "Database initialization failed")?
                    .iter()
                    .any(|c| c == "priority")
            };
            if !has_priority {
                tx.execute_batch(
                    "ALTER TABLE addons ADD COLUMN priority INTEGER NOT NULL DEFAULT 0",
                )
                .map_err(|_| "Database initialization failed")?;
            }
            let scoped: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('addons') WHERE name='account_id')", [], |r| r.get(0)).map_err(|_| "Database initialization failed")?;
            if !scoped {
                credentials_v2::scope_legacy(&tx)?;
            }
            credentials_v2::init(&tx)?;
            tracking::init(&tx).map_err(|_| "Tracking consent initialization failed")?;
            public_meta::init(&tx).map_err(|_| "Metadata cache initialization failed")?;
            crate::engine_v3::origins::init(&tx).map_err(|_| "Metadata origin initialization failed")?;
            tx.commit().map_err(|_| "Database initialization failed")?;
        }
        let tracking_queue = Arc::new(tracking::Queue::new(db.clone()));
        Ok(Self {
            public_meta: Arc::new(public_meta::Cache::new(db.clone())),
            db,
            read_pool: None,
            cache: Default::default(),
            entries_cache: Default::default(),
            flights: Default::default(),
            gate: Arc::new(Semaphore::new(12)),
            manifest_gate: Arc::new(Semaphore::new(2)),
            subtitle_gate: Arc::new(Semaphore::new(12)),
            negative_ttl: NEGATIVE_TTL,
            account_id: 0,
            engine_ids: None,
            vault: None,
            stored_keys: crate::db_pool::StoredKeys::new(None),
            logos: Arc::new(logo::Cache::new()),
            protected_fetch: false,
            meta_results: Default::default(),
            fetch_failures: Default::default(),
            search_health: Default::default(),
            tracking_queue,
            page_deadline: discover::PAGE_DEADLINE,
            #[cfg(test)]
            allow_test_loopback: false,
        })
    }
    pub fn for_account(mut self, account_id: i64) -> Self {
        self.account_id = account_id;
        self
    }
    pub(crate) fn account(&self) -> i64 {
        self.account_id
    }
    pub(crate) fn with_protected_fetch(mut self) -> Self {
        self.protected_fetch = true;
        self
    }
    fn protected(&self) -> bool {
        self.protected_fetch || self.vault.is_some()
    }
    pub(crate) fn search_in_cooldown(&self, addon: i64) -> bool {
        match self.search_health.lock() {
            Ok(health) => health
                .get(&addon)
                .is_some_and(|health| health.cooldown_until > now()),
            Err(_) => false,
        }
    }
    fn record_search_auth_failure(&self, addon: i64) {
        let now = now();
        let Some(mut health) = self.search_health.lock().ok() else {
            return;
        };
        let entry = health.entry(addon).or_default();
        if entry.cooldown_until > now {
            return;
        }
        if now.saturating_sub(entry.last_failure) > SEARCH_AUTH_WINDOW {
            entry.failures = 0;
        }
        entry.last_failure = now;
        entry.failures = entry.failures.saturating_add(1);
        if entry.failures >= SEARCH_AUTH_LIMIT {
            entry.cooldown_until = now + SEARCH_COOLDOWN;
            entry.failures = 0;
        }
    }
    fn record_search_success(&self, addon: i64) {
        if let Ok(mut health) = self.search_health.lock() {
            health.remove(&addon);
        }
    }
    pub(crate) fn fixture_transport(&self) -> bool {
        #[cfg(test)]
        {
            self.allow_test_loopback
        }
        #[cfg(not(test))]
        {
            false
        }
    }
    #[cfg(test)]
    pub(crate) fn forget_responses(&self) {
        self.cache.lock().unwrap().clear();
        self.meta_results.lock().unwrap().clear();
        self.fetch_failures.lock().unwrap().clear();
        if let Ok(mut guard) = self.entries_cache.write() {
            guard.clear();
        }
    }
    pub(crate) fn revision(&self) -> Result<String, String> {
        if let Some(pool) = &self.read_pool {
            pool.with(|db| self.revision_db(db))
                .map_err(|_| "Database unavailable".to_owned())?
        } else {
            let db = self.db.lock().map_err(|_| "Database unavailable")?;
            self.revision_db(&db)
        }
    }
    pub(crate) fn revision_db(&self, db: &Connection) -> Result<String, String> {
        let revision: String = db
            .prepare_cached(
                "SELECT COALESCE((SELECT revision FROM addon_config_revisions WHERE account_id=?1),'00000000000000000000000000000000')",
            )
            .and_then(|mut s| s.query_row([self.account_id], |row| row.get(0)))
            .map_err(|_| "Database query failed")?;
        Ok(revision)
    }
    fn cache_key(&self, url: &str) -> Result<String, String> {
        if self.protected() {
            Ok(format!(
                "secure:{}:{}:{url}",
                self.account_id,
                self.revision()?
            ))
        } else {
            Ok(url.to_owned())
        }
    }
    fn checked_url(&self, raw: &str) -> Result<url::Url, String> {
        if raw.chars().any(char::is_control) {
            return Err("invalid_addon_endpoint".into());
        }
        let url = validate_url(raw).map_err(|_| "invalid_addon_endpoint")?;
        crate::source_http::validate(&url, self.fixture_transport())
            .map_err(|e| e.addon_code())?;
        Ok(url)
    }
    fn manifest_url(&self, url: &str) -> Result<url::Url, String> {
        if url.len() > 4096 {
            return Err("invalid_addon_endpoint".into());
        }
        let url = self.checked_url(url)?;
        if !url.path().ends_with("/manifest.json") || url.fragment().is_some() {
            return Err("invalid_addon_endpoint".into());
        }
        Ok(url)
    }
    pub(crate) async fn prepare_manifest(&self, url: &str) -> Result<(String, Value), String> {
        let url = self.manifest_url(url)?;
        let _permit = self
            .manifest_gate
            .clone()
            .try_acquire_owned()
            .map_err(|_| "addon_checks_busy")?;
        self.fetch_manifest(url).await
    }
    pub(crate) async fn prepare_manifest_within(
        &self,
        url: &str,
        deadline: tokio::time::Instant,
    ) -> Result<(String, Value), String> {
        let url = self.manifest_url(url)?;
        let _permit = tokio::time::timeout_at(deadline, self.manifest_gate.clone().acquire_owned())
            .await
            .map_err(|_| "addon_checks_busy")?
            .map_err(|_| "addon_checks_busy")?;
        tokio::time::timeout_at(deadline, self.fetch_manifest(url))
            .await
            .map_err(|_| "addon_timeout")?
    }
    async fn fetch_manifest(&self, url: url::Url) -> Result<(String, Value), String> {
        let manifest = crate::source_http::json(
            url.clone(),
            32 * 1024 * 1024,
            Duration::from_secs(25),
            self.fixture_transport(),
            true,
        )
        .await
        .map_err(|e| e.addon_code().to_owned())?;
        if !manifest["name"]
            .as_str()
            .is_some_and(|n| !n.trim().is_empty() && n.len() <= 256)
            || !manifest["id"]
                .as_str()
                .is_some_and(|id| !id.is_empty() && id.len() <= 256)
            || !manifest["resources"].is_array()
        {
            return Err("Invalid addon manifest".into());
        }
        Ok((url.to_string(), manifest))
    }
    pub fn entries(&self) -> Result<Vec<(i64, String, Value)>, String> {
        let (entries, errors) = self.entries_with_errors()?;
        if entries.is_empty() {
            if let Some((_, error)) = errors.into_iter().next() {
                return Err(error);
            }
        }
        Ok(entries)
    }
    #[allow(clippy::type_complexity)]
    pub(crate) fn entries_with_errors(
        &self,
    ) -> Result<(Vec<(i64, String, Value)>, Vec<(i64, String)>), String> {
        let load = |db: &Connection| -> Result<CachedEntriesValue, String> {
            let (rev, count, checksum): (String, i64, i64) = db
                .prepare_cached(
                    "SELECT COALESCE((SELECT revision FROM addon_config_revisions WHERE account_id=?1),'00000000000000000000000000000000'),
                            COUNT(*),
                            COALESCE(SUM(id*31 + enabled*7 + priority*13 + length(manifest) + length(manifest_url)*5 + credentials_version*3), 0)
                     FROM addons WHERE account_id=?1",
                )
                .and_then(|mut s| {
                    s.query_row([self.account_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                })
                .map_err(|_| "Database query failed")?;
            if let Ok(guard) = self.entries_cache.read() {
                if let Some((cached_rev, cached_count, cached_sum, cached)) =
                    guard.get(&self.account_id)
                {
                    if *cached_rev == rev && *cached_count == count && *cached_sum == checksum {
                        return Ok(cached.clone());
                    }
                }
            }
            let mut q = db
                .prepare_cached(
                    "SELECT id,manifest_url,manifest,credentials_version FROM addons WHERE enabled=1 AND account_id=?1 ORDER BY priority,id",
                )
                .map_err(|_| "Database query failed")?;
            let rows = q
                .query_map([self.account_id], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?,
                    ))
                })
                .map_err(|_| "Database query failed")?;
            let mut entries = vec![];
            let mut errors = vec![];
            for r in rows {
                let (i, u, m, version) = r.map_err(|_| "Database query failed")?;
                match credentials_v2::read(
                    db,
                    self.vault.as_deref(),
                    self.account_id,
                    i,
                    u,
                    m,
                    version,
                ) {
                    Ok((u, m)) => entries.push((i, u, m)),
                    Err(error) => errors.push((i, error.into())),
                }
            }
            let arc = Arc::new((entries, errors));
            if let Ok(mut guard) = self.entries_cache.write() {
                if guard.len() >= 128 {
                    guard.clear();
                }
                guard.insert(self.account_id, (rev, count, checksum, arc.clone()));
            }
            Ok(arc)
        };
        let all = if let Some(pool) = &self.read_pool {
            pool.with(load)
                .map_err(|_| "Database unavailable".to_owned())??
        } else {
            let db = self.db.lock().map_err(|_| "Database unavailable")?;
            load(&db)?
        };
        if let Some(ids) = &self.engine_ids {
            let entries = all
                .0
                .iter()
                .filter(|(i, _, _)| ids.contains(i))
                .cloned()
                .collect();
            let errors = all
                .1
                .iter()
                .filter(|(i, _)| ids.contains(i))
                .cloned()
                .collect();
            Ok((entries, errors))
        } else {
            Ok((all.0.clone(), all.1.clone()))
        }
    }
    async fn async_entries(&self) -> Result<Vec<(i64, String, Value)>, String> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || this.entries())
            .await
            .map_err(|_| "Database task failed")?
    }
    pub fn catalogs(&self) -> Result<Value, String> {
        let mut out = vec![];
        'addons: for (id, _, m) in self.entries()? {
            for c in m["catalogs"].as_array().into_iter().flatten().take(256) {
                if out.len() == 2048 {
                    break 'addons;
                }
                let Some(catalog_id) = bounded_exact_text(&c["id"], 256) else {
                    continue;
                };
                let Some(kind) = bounded_exact_text(&c["type"], 64) else {
                    continue;
                };
                let name = bounded_text(&c["name"], 256).unwrap_or_else(|| catalog_id.clone());
                let extras = catalog_extras(c);
                let normalized = extras.iter().map(CatalogExtra::wire).collect::<Vec<_>>();
                let genres = extras
                    .iter()
                    .find(|extra| extra.name == "genre")
                    .map(|extra| extra.options.clone())
                    .unwrap_or_default();
                out.push(json!({
                    "addon_id":id,
                    "addon_name":m["name"],
                    "id":catalog_id,
                    "type":kind,
                    "name":name,
                    "extra":normalized,
                    "supports_search":extras.iter().any(|extra| extra.name == "search"),
                    "supports_skip":extras.iter().any(|extra| extra.name == "skip"),
                    "genres":genres,
                }));
            }
        }
        Ok(Value::Array(out))
    }
    pub(crate) fn available(db: &Connection, account: i64, id: i64) -> bool {
        db.prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM addons WHERE id=?1 AND account_id=?2 AND enabled=1)",
        )
        .and_then(|mut s| s.query_row(params![id, account], |r| r.get::<_, bool>(0)))
        .unwrap_or(false)
    }
    async fn fetch(&self, url: &str, ttl: i64) -> Result<Value, String> {
        self.fetch_with_swr(url, ttl, ttl).await
    }
    pub(crate) async fn fetch_swr(
        &self,
        url: &str,
        fresh_ttl: i64,
        stale_ttl: i64,
    ) -> Result<Value, String> {
        self.fetch_with_swr(url, fresh_ttl, stale_ttl.max(fresh_ttl)).await
    }
    async fn fetch_with_swr(
        &self,
        url: &str,
        fresh_ttl: i64,
        stale_ttl: i64,
    ) -> Result<Value, String> {
        self.checked_url(url)?;
        if public_meta::identity(url).is_some() {
            let this = self.clone();
            let endpoint = url.to_owned();
            return self.public_meta.load(url.to_owned(), move || async move {
                let _permit = this.gate.acquire().await.map_err(|_| "Service stopping")?;
                crate::source_http::json(this.checked_url(&endpoint)?, 8 * 1024 * 1024,
                    Duration::from_secs(12), this.fixture_transport(), true)
                    .await.map_err(|e| e.addon_code().to_owned())
            }).await;
        }
        let key = self.cache_key(url)?;
        let ts = now();
        let stale_extra = stale_ttl.saturating_sub(fresh_ttl);
        let mut stale_hit: Option<Value> = None;
        if let Some((fresh_until, v, _)) = self.cache.lock().unwrap().get(&key) {
            if *fresh_until > ts {
                return Ok(v.clone());
            }
            if fresh_until.saturating_add(stale_extra) > ts {
                stale_hit = Some(v.clone());
            }
        }
        // L2 persistent SWR cache for file-backed production DBs (warm across server restarts).
        if stale_hit.is_none() && stale_extra > 0 {
            if let Some(pool) = self.read_pool.clone().filter(|p| p.is_pooled()) {
                let l2_key = self.stored_keys.of(&format!("addon_swr:{key}"));
                if let Ok(Some((val, is_fresh))) = pool
                    .read(move |db| Ok(crate::db_pool::swr_read(db, &l2_key)))
                    .await
                {
                    let size = val.to_string().len();
                    self.cache.lock().unwrap().insert(
                        key.clone(),
                        (
                            if is_fresh { ts + 60 } else { ts },
                            val.clone(),
                            size,
                        ),
                    );
                    if is_fresh {
                        return Ok(val);
                    }
                    stale_hit = Some(val);
                }
            }
        }
        if let Some(stale) = stale_hit {
            let neg_cooldown = self
                .fetch_failures
                .lock()
                .unwrap()
                .get(&key)
                .is_some_and(|(retry, _)| *retry > ts);
            if !neg_cooldown {
                let flight = self.get_flight(&key);
                let this = self.clone();
                let url_owned = url.to_owned();
                let key_owned = key.clone();
                tokio::spawn(async move {
                    let _ = flight
                        .get_or_init(|| this.fetch_uncached(&url_owned, fresh_ttl, stale_ttl, &key_owned))
                        .await;
                });
            }
            return Ok(stale);
        }
        if let Some((retry, error)) = self.fetch_failures.lock().unwrap().get(&key) {
            if *retry > ts {
                return Err(error.clone());
            }
        }
        let flight = self.get_flight(&key);
        flight
            .get_or_init(|| self.fetch_uncached(url, fresh_ttl, stale_ttl, &key))
            .await
            .clone()
    }
    #[cfg(test)]
    pub(crate) fn fetches_in_flight(&self) -> usize {
        self.flights.lock().unwrap().values().filter(|flight| flight.strong_count() > 0).count()
    }
    fn for_subtitles(&self) -> Self {
        Self {
            gate: self.subtitle_gate.clone(),
            negative_ttl: SUBTITLE_NEGATIVE_TTL,
            ..self.clone()
        }
    }
    #[cfg(test)]
    pub(crate) fn free_requests(&self) -> usize {
        self.gate.available_permits()
    }
    fn get_flight(&self, key: &str) -> Arc<FetchFlight> {
        let mut flights = self.flights.lock().unwrap();
        flights.retain(|_, flight| flight.strong_count() > 0);
        match flights.get(key).and_then(Weak::upgrade) {
            Some(flight) => flight,
            None => {
                let flight = Arc::new(FetchFlight::new());
                flights.insert(key.to_owned(), Arc::downgrade(&flight));
                flight
            }
        }
    }
    async fn fetch_uncached(
        &self,
        url: &str,
        fresh_ttl: i64,
        stale_ttl: i64,
        key: &str,
    ) -> Result<Value, String> {
        let _permit = self.gate.acquire().await.map_err(|_| "Service stopping")?;
        let ts = now();
        if let Some((fresh_until, value, _)) = self.cache.lock().unwrap().get(key) {
            if *fresh_until > ts {
                return Ok(value.clone());
            }
        }
        let v = crate::source_http::json(
            self.checked_url(url)?,
            32 * 1024 * 1024,
            Duration::from_secs(25),
            self.fixture_transport(),
            true,
        )
        .await
        .map_err(|e| e.addon_code().to_owned());
        let v = match v {
            Err(error) => {
                let mut failures = self.fetch_failures.lock().unwrap();
                failures.retain(|_, (retry, _)| *retry > now());
                failures.insert(key.to_owned(), (now() + self.negative_ttl, error.clone()));
                return Err(error);
            }
            Ok(v) => v,
        };
        let ts = now();
        let stale_extra = stale_ttl.saturating_sub(fresh_ttl);
        let mut cache = self.cache.lock().unwrap();
        cache.retain(|_, (e, _, _)| e.saturating_add(stale_extra) > ts);
        let size = v.to_string().len();
        let mut bytes = cache.values().map(|(_, _, size)| *size).sum::<usize>();
        while cache.len() >= 256 || bytes + size > 64 * 1024 * 1024 {
            let Some(oldest) = cache
                .iter()
                .min_by_key(|(_, (expiry, _, _))| *expiry)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            if let Some((_, _, removed)) = cache.remove(&oldest) {
                bytes -= removed;
            }
        }
        cache.insert(key.into(), (ts + fresh_ttl, v.clone(), size));
        drop(cache);
        if stale_extra > 0 && self.read_pool.as_ref().is_some_and(|p| p.is_pooled()) {
            let db_arc = self.db.clone();
            let l2_key = self.stored_keys.of(&format!("addon_swr:{key}"));
            let val_clone = v.clone();
            tokio::spawn(async move {
                let _ = tokio::task::spawn_blocking(move || {
                    if let Ok(db) = db_arc.lock() {
                        crate::db_pool::swr_write(&db, &l2_key, &val_clone, fresh_ttl, stale_ttl);
                    }
                })
                .await;
            });
        }
        Ok(v)
    }
    pub(crate) async fn metadata_from(
        &self,
        manifest_url: &str,
        kind: &str,
        id: &str,
    ) -> Result<Value, String> {
        let endpoint = Self::endpoint(manifest_url, &["meta", kind, &format!("{id}.json")])?;
        self.fetch(&endpoint, 0).await
    }
    pub fn endpoint(base: &str, parts: &[&str]) -> Result<String, String> {
        viptv_provider::discover::addon_endpoint(base, parts)
    }
}
