use crate::{auth, db_error, secret_store::Vault, util, ApiError};
use rand_core::{OsRng, RngCore};
use ring::hmac;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex, RwLock,
    },
    time::{Duration, Instant},
};
use viptv_engine::presentation::Card;

#[cfg(test)]
mod stored_answers_tests;

const READ_POOL_SIZE: usize = 12;

/// Concurrent WAL read-only connection pool for file-backed SQLite databases,
/// with transparent fallback to the primary connection for `:memory:` test DBs.
#[derive(Clone)]
pub(crate) struct DbReadPool {
    inner: Arc<ReadPoolInner>,
}

enum ReadPoolInner {
    Pooled {
        conns: Vec<Mutex<Connection>>,
        next: AtomicUsize,
    },
    Fallback(Arc<Mutex<Connection>>),
}

impl DbReadPool {
    pub(crate) fn open(primary: Arc<Mutex<Connection>>, path: Option<&str>) -> Self {
        let file_path = path.filter(|p| !p.is_empty() && *p != ":memory:");
        if let Some(path) = file_path {
            let mut conns = Vec::with_capacity(READ_POOL_SIZE);
            for _ in 0..READ_POOL_SIZE {
                let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
                match Connection::open_with_flags(path, flags) {
                    Ok(conn) => {
                        if configure_reader(&conn).is_ok() {
                            conns.push(Mutex::new(conn));
                        }
                    }
                    Err(_) => break,
                }
            }
            if !conns.is_empty() {
                return Self {
                    inner: Arc::new(ReadPoolInner::Pooled {
                        conns,
                        next: AtomicUsize::new(0),
                    }),
                };
            }
        }
        Self {
            inner: Arc::new(ReadPoolInner::Fallback(primary)),
        }
    }

    pub(crate) fn is_pooled(&self) -> bool {
        matches!(&*self.inner, ReadPoolInner::Pooled { .. })
    }

    /// Borrow a read-only connection synchronously (must be called from blocking context).
    pub(crate) fn with<T>(&self, f: impl FnOnce(&Connection) -> T) -> Result<T, ApiError> {
        match &*self.inner {
            ReadPoolInner::Pooled { conns, next } => {
                let len = conns.len();
                let start = next.fetch_add(1, Ordering::Relaxed) % len;
                // First pass: grab any uncontended reader connection immediately.
                for offset in 0..len {
                    if let Ok(guard) = conns[(start + offset) % len].try_lock() {
                        return Ok(f(&guard));
                    }
                }
                let guard = conns[start]
                    .lock()
                    .map_err(|_| ApiError::from("Database unavailable"))?;
                Ok(f(&guard))
            }
            ReadPoolInner::Fallback(db) => {
                let guard = db
                    .lock()
                    .map_err(|_| ApiError::from("Database unavailable"))?;
                Ok(f(&guard))
            }
        }
    }

    /// Run a read-only query on a Tokio blocking worker thread using the WAL read pool.
    pub(crate) async fn read<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T, ApiError> + Send + 'static,
    ) -> Result<T, ApiError> {
        let pool = self.clone();
        tokio::task::spawn_blocking(move || pool.with(f)?)
            .await
            .map_err(|_| ApiError::from("Database worker failed"))?
    }
}

fn configure_reader(conn: &Connection) -> rusqlite::Result<()> {
    conn.busy_timeout(Duration::from_secs(5))?;
    conn.execute_batch(
        "PRAGMA query_only = ON;
         PRAGMA foreign_keys = ON;
         PRAGMA cache_size = -32768;
         PRAGMA temp_store = MEMORY;
         PRAGMA mmap_size = 268435456;",
    )
}

/// Apply optimal WAL writer PRAGMAs to the primary connection at startup.
pub(crate) fn tune_writer(db: &Connection) -> rusqlite::Result<()> {
    db.busy_timeout(Duration::from_secs(5))?;
    db.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;
         PRAGMA cache_size = -65536;
         PRAGMA temp_store = MEMORY;
         PRAGMA mmap_size = 268435456;
         PRAGMA wal_autocheckpoint = 2000;
         PRAGMA journal_size_limit = 67108864;",
    )
}

/// Create missing hot-path composite indexes after schema init.
pub(crate) fn init_performance_indexes(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_addons_account_enabled_order
            ON addons(account_id, enabled, priority, id);
         CREATE INDEX IF NOT EXISTS idx_profile_owners_account
            ON profile_owners(account_id, profile_id);
         CREATE INDEX IF NOT EXISTS idx_auth_sessions_refresh_expires
            ON auth_sessions(refresh_expires);
         CREATE INDEX IF NOT EXISTS idx_auth_sessions_profile_id
            ON auth_sessions(profile_id);
         CREATE INDEX IF NOT EXISTS idx_continuation_cache_profile_updated
            ON continuation_cache(profile_id, updated_at DESC);
         CREATE INDEX IF NOT EXISTS idx_continuation_releases_profile_next_check
            ON continuation_releases(profile_id, next_check_at);
         CREATE INDEX IF NOT EXISTS idx_engine_profile_config_account
            ON engine_profile_configuration(account_id);
         CREATE INDEX IF NOT EXISTS idx_public_meta_cache_stored_at
            ON public_metadata_cache_v1(stored_at, url);
         CREATE INDEX IF NOT EXISTS idx_public_guide_match_feed_guide
            ON public_guide_match_v2(feed, guide_id);
         CREATE INDEX IF NOT EXISTS idx_provider_live_provider_epg
            ON provider_live(provider_id, epg_channel_id);
         CREATE INDEX IF NOT EXISTS idx_live_custom_categories_account
            ON live_custom_categories(account_id);
         PRAGMA optimize;",
    )
}

#[derive(Clone)]
pub(crate) struct StoredKeys {
    form: String,
    key: hmac::Key,
}
pub(crate) struct StoredKey(String);

impl StoredKeys {
    pub(crate) fn new(vault: Option<&Vault>) -> Self {
        let key = match vault {
            Some(vault) => vault.derived_key("stored-answers"),
            None => {
                let mut random = [0; 32];
                OsRng.fill_bytes(&mut random);
                hmac::Key::new(hmac::HMAC_SHA256, &random)
            }
        };
        let form = format!("hmac-sha256:{}:", &digest(&key, "form")[..8]);
        Self { form, key }
    }
    pub(crate) fn of(&self, request: &str) -> StoredKey {
        StoredKey(format!("{}{}", self.form, digest(&self.key, request)))
    }
}

fn digest(key: &hmac::Key, text: &str) -> String {
    hmac::sign(key, text.as_bytes()).as_ref().iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(crate) fn init_stored_answers(db: &Connection, keys: &StoredKeys) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS api_swr_cache_v1 (
            cache_key TEXT PRIMARY KEY,
            body TEXT NOT NULL,
            fresh_until INTEGER NOT NULL,
            stale_until INTEGER NOT NULL,
            stored_at INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_api_swr_cache_stale_until
            ON api_swr_cache_v1(stale_until);
         PRAGMA secure_delete = ON;",
    )?;
    let mut removed = 0;
    // Small steps: an interrupted start keeps what it removed.
    loop {
        let step = db.execute(
            "DELETE FROM api_swr_cache_v1 WHERE rowid IN(SELECT rowid FROM api_swr_cache_v1 WHERE cache_key NOT GLOB ?1 || '*' LIMIT 20)",
            [&keys.form],
        )?;
        if step == 0 {
            break;
        }
        removed += step;
    }
    db.execute_batch("PRAGMA secure_delete = OFF;")?;
    if removed > 0 {
        db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
    }
    prune_stored_answers(db)
}

fn prune_stored_answers(db: &Connection) -> rusqlite::Result<()> {
    db.prepare_cached("DELETE FROM api_swr_cache_v1 WHERE stale_until<=?1")?
        .execute([util::now()])?;
    Ok(())
}

/// Lightweight persistent L2 cache (stored in `api_swr_cache_v1`) for recommendations
/// and warm addon catalog snapshots across restarts.
pub(crate) fn swr_read(db: &Connection, key: &StoredKey) -> Option<(Value, bool)> {
    let now = util::now();
    let mut stmt = db
        .prepare_cached(
            "SELECT body, fresh_until FROM api_swr_cache_v1 WHERE cache_key=?1 AND stale_until>?2",
        )
        .ok()?;
    let (body, fresh_until): (String, i64) = stmt
        .query_row(params![key.0, now], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()
        .ok()??;
    let value = serde_json::from_str(&body).ok()?;
    Some((value, fresh_until > now))
}

pub(crate) fn swr_write(
    db: &Connection,
    key: &StoredKey,
    value: &Value,
    fresh_secs: i64,
    stale_secs: i64,
) {
    let Ok(body) = serde_json::to_string(value) else {
        return;
    };
    if body.len() > 2 * 1024 * 1024 {
        return;
    }
    let _ = prune_stored_answers(db);
    let now = util::now();
    let _ = db
        .prepare_cached(
            "INSERT OR REPLACE INTO api_swr_cache_v1(cache_key,body,fresh_until,stale_until,stored_at)
             VALUES(?1,?2,?3,?4,?5)",
        )
        .and_then(|mut s| {
            s.execute(params![key.0, body, now + fresh_secs, now + stale_secs, now])
        });
}

#[allow(dead_code)]
#[derive(Clone)]
pub(crate) struct CachedSession {
    pub(crate) principal: auth::Principal,
    pub(crate) csrf_hash: String,
    pub(crate) kind: String,
    pub(crate) session_id: String,
    pub(crate) device_name: String,
    pub(crate) access_expires: i64,
    pub(crate) refresh_expires: i64,
    pub(crate) policy_revision: i64,
    pub(crate) restricted: bool,
    pub(crate) profile_presentation_complete: bool,
    pub(crate) unused_successor: Option<String>,
    pub(crate) cached_at: Instant,
}

/// Async debounced session activity buffer so normal requests never execute inline
/// `INSERT ... ON CONFLICT DO UPDATE` writes on `auth_session_activity`.
#[derive(Default)]
pub(crate) struct SessionActivityBuffer {
    pending: Mutex<HashMap<String, (String, i64)>>,
    last_recorded: RwLock<HashMap<String, (String, i64)>>,
}

impl SessionActivityBuffer {
    pub(crate) fn note_request(&self, session_id: &str, client: &str) {
        let now = util::now();
        // Fast lock-free-style read check so 1,000 concurrent requests never contend on a Mutex!
        if let Ok(last) = self.last_recorded.read() {
            if let Some((prev_client, prev_ts)) = last.get(session_id) {
                if prev_client == client && now.saturating_sub(*prev_ts) < 60 {
                    return;
                }
            }
        }
        if let Ok(mut last) = self.last_recorded.write() {
            if let Some((prev_client, prev_ts)) = last.get(session_id) {
                if prev_client == client && now.saturating_sub(*prev_ts) < 60 {
                    return;
                }
            }
            if last.len() >= 4096 {
                last.retain(|_, (_, ts)| now.saturating_sub(*ts) < 3600);
            }
            last.insert(session_id.to_owned(), (client.to_owned(), now));
        }
        if let Ok(mut pending) = self.pending.lock() {
            pending.insert(session_id.to_owned(), (client.to_owned(), now));
        }
    }

    pub(crate) fn flush_to(&self, db: &mut Connection) {
        let batch: Vec<(String, String, i64)> = {
            let Ok(mut pending) = self.pending.lock() else {
                return;
            };
            if pending.is_empty() {
                return;
            }
            pending
                .drain()
                .map(|(sid, (client, ts))| (sid, client, ts))
                .collect()
        };
        let Ok(tx) = db.transaction() else {
            return;
        };
        if let Ok(mut stmt) = tx.prepare_cached(
            "INSERT INTO auth_session_activity(session_id,client,last_request)
             SELECT ?1,?2,?3 WHERE EXISTS(SELECT 1 FROM auth_sessions WHERE id=?1)
             ON CONFLICT(session_id) DO UPDATE SET client=excluded.client,last_request=excluded.last_request",
        ) {
            for (sid, client, ts) in batch {
                let _ = stmt.execute(params![sid, client, ts]);
            }
        }
        let _ = tx.commit();
    }
}

pub(crate) type JsonFlight = tokio::sync::OnceCell<Result<Arc<Value>, ApiError>>;

/// Revision-keyed & mutation-invalidated in-memory read-model caches shared across HTTP workers.
#[derive(Default)]
pub(crate) struct ReadModelCaches {
    /// Short-TTL (2s) authenticated session+lease cache for pooled file DBs (0 DB locks steady-state).
    pub(crate) sessions: RwLock<HashMap<String, (Instant, CachedSession)>>,
    /// Short-TTL (2s) revisions cache per (account_id, profile_id) for pooled file DBs (invalidated on writes).
    pub(crate) revisions: RwLock<HashMap<(i64, i64), (Instant, Arc<Value>)>>,
    /// Revision-keyed response caches (v4 boot shell, v3 home, v3 bootstrap, v4 history).
    pub(crate) snapshots: RwLock<HashMap<String, (Instant, Arc<Value>)>>,
    /// Singleflight map coalescing thundering herds (e.g., 1,000 concurrent cold boot/home hits).
    pub(crate) flights: Mutex<HashMap<String, std::sync::Weak<JsonFlight>>>,
    /// Cached `Watched` sets keyed by `(profile_id, library_revision, addon_config_revision)`.
    pub(crate) watched: RwLock<HashMap<(i64, u64, u64), Arc<crate::engine_v3::watched::Watched>>>,
    /// Cached `DiscoveryControls` JSON keyed by `(account_id, profile_id, config_rev, addon_rev, policy_rev, kind_key, genre_key)`.
    pub(crate) controls: RwLock<HashMap<(i64, i64, u64, u64, i64, String, String), Arc<Value>>>,
    /// Simkl's public list for a title keyed like its stored entry; nothing of a profile goes in here.
    pub(crate) recommendations: RwLock<HashMap<String, (Instant, Arc<Vec<Card>>)>>,
}

impl ReadModelCaches {
    const SESSION_TTL: Duration = Duration::from_secs(2);
    const REVISION_TTL: Duration = Duration::from_secs(2);
    const SNAPSHOT_TTL: Duration = Duration::from_secs(60);

    pub(crate) fn get_session(&self, access_hash: &str) -> Option<CachedSession> {
        let guard = self.sessions.read().ok()?;
        let (ts, sess) = guard.get(access_hash)?;
        let now_unix = util::now();
        if ts.elapsed() < Self::SESSION_TTL
            && sess.access_expires > now_unix
            && sess.refresh_expires > now_unix
        {
            Some(sess.clone())
        } else {
            None
        }
    }

    pub(crate) fn put_session(&self, access_hash: String, sess: CachedSession) {
        if sess.policy_revision > 0 {
            return;
        }
        if let Ok(mut guard) = self.sessions.write() {
            if guard.len() >= 4096 {
                guard.retain(|_, (ts, _)| ts.elapsed() < Self::SESSION_TTL);
                if guard.len() >= 4096 {
                    guard.clear();
                }
            }
            guard.insert(access_hash, (Instant::now(), sess));
        }
    }

    pub(crate) fn get_revisions(&self, account_id: i64, profile: i64) -> Option<Arc<Value>> {
        let guard = self.revisions.read().ok()?;
        let (ts, val) = guard.get(&(account_id, profile))?;
        if ts.elapsed() < Self::REVISION_TTL {
            Some(val.clone())
        } else {
            None
        }
    }

    pub(crate) fn put_revisions(&self, account_id: i64, profile: i64, value: Arc<Value>) {
        if let Ok(mut guard) = self.revisions.write() {
            if guard.len() >= 1024 {
                guard.retain(|_, (ts, _)| ts.elapsed() < Self::REVISION_TTL);
            }
            guard.insert((account_id, profile), (Instant::now(), value));
        }
    }

    pub(crate) async fn get_or_compute_revisions<F, Fut>(
        &self,
        account_id: i64,
        profile: i64,
        compute: F,
    ) -> Result<Arc<Value>, ApiError>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<Value, ApiError>>,
    {
        if let Some(hit) = self.get_revisions(account_id, profile) {
            return Ok(hit);
        }
        let key = format!("rev:a{account_id}:p{profile}");
        let flight = {
            let mut flights = self.flights.lock().unwrap();
            flights.retain(|_, f| f.strong_count() > 0);
            match flights.get(&key).and_then(std::sync::Weak::upgrade) {
                Some(f) => f,
                None => {
                    let f = Arc::new(JsonFlight::new());
                    flights.insert(key, Arc::downgrade(&f));
                    f
                }
            }
        };
        let res = flight
            .get_or_init(|| async move {
                if let Some(hit) = self.get_revisions(account_id, profile) {
                    return Ok(hit);
                }
                let val = Arc::new(compute().await?);
                self.put_revisions(account_id, profile, val.clone());
                Ok(val)
            })
            .await;
        match res {
            Ok(v) => Ok(v.clone()),
            Err(e) => Err(ApiError(e.0, e.1.clone())),
        }
    }

    pub(crate) fn get_snapshot(&self, key: &str) -> Option<Arc<Value>> {
        let guard = self.snapshots.read().ok()?;
        let (ts, val) = guard.get(key)?;
        if ts.elapsed() < Self::SNAPSHOT_TTL {
            Some(val.clone())
        } else {
            None
        }
    }

    pub(crate) fn put_snapshot(&self, key: String, value: Arc<Value>) {
        if let Ok(mut guard) = self.snapshots.write() {
            if guard.len() >= 512 {
                guard.retain(|_, (ts, _)| ts.elapsed() < Self::SNAPSHOT_TTL);
                if guard.len() >= 512 {
                    guard.clear();
                }
            }
            guard.insert(key, (Instant::now(), value));
        }
    }

    pub(crate) async fn get_or_compute_snapshot<F, Fut>(
        &self,
        key: String,
        compute: F,
    ) -> Result<Arc<Value>, ApiError>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<Value, ApiError>>,
    {
        if let Some(hit) = self.get_snapshot(&key) {
            return Ok(hit);
        }
        let flight = {
            let mut flights = self.flights.lock().unwrap();
            flights.retain(|_, f| f.strong_count() > 0);
            match flights.get(&key).and_then(std::sync::Weak::upgrade) {
                Some(f) => f,
                None => {
                    let f = Arc::new(JsonFlight::new());
                    flights.insert(key.clone(), Arc::downgrade(&f));
                    f
                }
            }
        };
        let key_store = key.clone();
        let res = flight
            .get_or_init(|| async move {
                if let Some(hit) = self.get_snapshot(&key_store) {
                    return Ok(hit);
                }
                let val = Arc::new(compute().await?);
                self.put_snapshot(key_store, val.clone());
                Ok(val)
            })
            .await;
        match res {
            Ok(v) => Ok(v.clone()),
            Err(e) => Err(ApiError(e.0, e.1.clone())),
        }
    }

    /// Immediately invalidate cached sessions, revisions, and snapshots for an account/profile
    /// after any mutating API call so clients never observe stale data after writes.
    pub(crate) fn invalidate_scope(&self, account_id: Option<i64>, profile_id: Option<i64>) {
        if let Ok(mut guard) = self.sessions.write() {
            if let Some(aid) = account_id {
                guard.retain(|_, (_, s)| s.principal.account_id() != Some(aid));
            } else {
                guard.clear();
            }
        }
        if let Ok(mut guard) = self.revisions.write() {
            if let Some(pid) = profile_id {
                guard.retain(|(_, p), _| *p != pid);
            } else if let Some(aid) = account_id {
                guard.retain(|(a, _), _| *a != aid);
            } else {
                guard.clear();
            }
        }
        if let Ok(mut guard) = self.snapshots.write() {
            if let Some(pid) = profile_id {
                let needle = format!(":p{pid}:");
                guard.retain(|k, _| !k.contains(&needle));
            } else if let Some(aid) = account_id {
                let needle = format!(":a{aid}:");
                guard.retain(|k, _| !k.contains(&needle));
            } else {
                guard.clear();
            }
        }
    }
    pub(crate) fn get_watched(
        &self,
        key: (i64, u64, u64),
    ) -> Option<Arc<crate::engine_v3::watched::Watched>> {
        self.watched.read().ok()?.get(&key).cloned()
    }

    pub(crate) fn put_watched(
        &self,
        key: (i64, u64, u64),
        value: Arc<crate::engine_v3::watched::Watched>,
    ) {
        if let Ok(mut guard) = self.watched.write() {
            // Evict older revisions for this profile so memory stays tightly bounded.
            guard.retain(|&(pid, _, _), _| pid != key.0);
            if guard.len() >= 256 {
                guard.clear();
            }
            guard.insert(key, value);
        }
    }

    pub(crate) fn get_controls(
        &self,
        key: &(i64, i64, u64, u64, i64, String, String),
    ) -> Option<Arc<Value>> {
        self.controls.read().ok()?.get(key).cloned()
    }

    pub(crate) fn put_controls(
        &self,
        key: (i64, i64, u64, u64, i64, String, String),
        value: Arc<Value>,
    ) {
        if let Ok(mut guard) = self.controls.write() {
            guard.retain(|k, _| !(k.0 == key.0 && k.1 == key.1 && k.5 == key.5 && k.6 == key.6));
            if guard.len() >= 512 {
                guard.clear();
            }
            guard.insert(key, value);
        }
    }

    pub(crate) fn get_recs(&self, key: &str) -> Option<Arc<Vec<Card>>> {
        let guard = self.recommendations.read().ok()?;
        let (ts, val) = guard.get(key)?;
        if ts.elapsed() < Duration::from_secs(6 * 3600) {
            Some(val.clone())
        } else {
            None
        }
    }

    pub(crate) fn put_recs(&self, key: String, value: Arc<Vec<Card>>) {
        if let Ok(mut guard) = self.recommendations.write() {
            if guard.len() >= 1024 {
                guard.retain(|_, (ts, _)| ts.elapsed() < Duration::from_secs(6 * 3600));
                if guard.len() >= 1024 {
                    guard.clear();
                }
            }
            guard.insert(key, (Instant::now(), value));
        }
    }
}

/// Perform a single-pass session + profile + kids policy lookup on a read connection.
pub(crate) fn lookup_session_and_lease(
    db: &Connection,
    access_hash: &str,
) -> Result<Option<CachedSession>, ApiError> {
    lookup_session(db, "s.access_hash = ?1 AND s.access_expires > ?2", access_hash)
}

pub(crate) fn lookup_device_by_refresh(
    db: &Connection,
    refresh_hash: &str,
) -> Result<Option<CachedSession>, ApiError> {
    lookup_session(db, "s.refresh_hash = ?1 AND s.kind = 'device'", refresh_hash)
}

fn lookup_session(
    db: &Connection,
    held_by: &str,
    token_hash: &str,
) -> Result<Option<CachedSession>, ApiError> {
    let now = util::now();
    let mut stmt = db
        .prepare_cached(&format!(
            "SELECT a.id, a.role, s.profile_id, s.csrf_hash, s.kind, s.id, s.device_name,
                    s.access_expires, s.refresh_expires,
                    COALESCE((SELECT revision FROM kids_profiles WHERE profile_id = s.profile_id), 0),
                    COALESCE((SELECT enabled FROM kids_profiles WHERE profile_id = s.profile_id), 0),
                    CASE
                        WHEN s.profile_id IS NULL THEN 1
                        ELSE EXISTS(
                            SELECT 1 FROM profile_owners o
                            JOIN profiles p ON p.id = o.profile_id
                            WHERE o.account_id = a.id AND o.profile_id = s.profile_id
                              AND p.presentation_complete = 1
                        )
                    END,
                    CASE WHEN s.successor_hash = s.refresh_hash THEN s.refresh_hash END
             FROM auth_sessions s
             JOIN auth_accounts a ON a.id = s.account_id
             WHERE {held_by} AND s.refresh_expires > ?2
               AND a.disabled = 0",
        ))
        .map_err(db_error)?;
    let row = stmt
        .query_row(params![token_hash, now], |r| {
            let account_id: i64 = r.get(0)?;
            let role: String = r.get(1)?;
            let profile_id: Option<i64> = r.get(2)?;
            let csrf_hash: String = r.get(3)?;
            let kind: String = r.get(4)?;
            let session_id: String = r.get(5)?;
            let device_name: String = r.get(6)?;
            let access_expires: i64 = r.get(7)?;
            let refresh_expires: i64 = r.get(8)?;
            let policy_revision: i64 = r.get(9)?;
            let restricted_flag: i64 = r.get(10)?;
            let profile_complete: i64 = r.get(11)?;
            Ok(CachedSession {
                principal: auth::Principal::Account {
                    account_id,
                    role,
                    profile_id,
                    session_id: Some(session_id.clone()),
                },
                csrf_hash,
                kind,
                session_id,
                device_name,
                access_expires,
                refresh_expires,
                policy_revision,
                restricted: restricted_flag != 0,
                profile_presentation_complete: profile_complete != 0,
                unused_successor: r.get(12)?,
                cached_at: Instant::now(),
            })
        })
        .optional()
        .map_err(db_error)?;
    Ok(row)
}
