use super::*;
use crate::auth;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::VecDeque, time::Instant};
use viptv_engine::{
    identity::{ExternalId, MediaIdentity},
    stremio::TrackingEvents,
};

pub(crate) const PROFILE_QUEUE_LIMIT: usize = 32;
pub(crate) const LIBRARY_EVENT_VIDEOS_COUNT: usize = 100;
const COALESCE_DELAY: Duration = Duration::from_millis(200);
const DISPATCH_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(4);
const RESPONSE_LIMIT: usize = 64 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TrackingResourceScope {
    #[serde(default)]
    pub types: Option<Vec<String>>,
    #[serde(default)]
    pub id_prefixes: Option<Vec<String>>,
}

impl TrackingResourceScope {
    pub(crate) fn wants(&self, kind: &str, id: &str) -> bool {
        self.types
            .as_ref()
            .is_none_or(|types| types.iter().any(|t| t == kind))
            && self
                .id_prefixes
                .as_ref()
                .is_none_or(|prefixes| prefixes.iter().any(|p| id.starts_with(p.as_str())))
    }
    pub(crate) fn covers(&self, new: &Self) -> bool {
        let types = match (&self.types, &new.types) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some(old), Some(new)) => new.iter().all(|t| old.contains(t)),
        };
        let prefixes = match (&self.id_prefixes, &new.id_prefixes) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some(old), Some(new)) => new
                .iter()
                .all(|prefix| old.iter().any(|known| prefix.starts_with(known.as_str()))),
        };
        types && prefixes
    }
    fn canonical(&self) -> Self {
        fn sorted(value: &Option<Vec<String>>) -> Option<Vec<String>> {
            let mut items = value.clone()?;
            items.sort();
            items.dedup();
            Some(items)
        }
        Self {
            types: sorted(&self.types),
            id_prefixes: sorted(&self.id_prefixes),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TrackingScope {
    #[serde(default)]
    pub player: Option<TrackingResourceScope>,
    #[serde(default)]
    pub library: Option<TrackingResourceScope>,
}

impl TrackingScope {
    pub(crate) fn is_tracking(&self) -> bool {
        self.player.is_some() || self.library.is_some()
    }
    pub(crate) fn events(&self) -> Vec<&'static str> {
        let mut events = Vec::new();
        if self.player.is_some() {
            events.push("player");
        }
        if self.library.is_some() {
            events.push("library");
        }
        events
    }
    pub(crate) fn resource(&self, events: TrackingEvents) -> Option<&TrackingResourceScope> {
        match events {
            TrackingEvents::Player => self.player.as_ref(),
            TrackingEvents::Library => self.library.as_ref(),
        }
    }
    pub(crate) fn wants(&self, events: TrackingEvents, kind: &str, id: &str) -> bool {
        self.resource(events)
            .is_some_and(|scope| scope.wants(kind, id))
    }
    pub(crate) fn covers(&self, new: &Self) -> bool {
        for events in [TrackingEvents::Player, TrackingEvents::Library] {
            if let Some(new_scope) = new.resource(events) {
                let Some(old_scope) = self.resource(events) else {
                    return false;
                };
                if !old_scope.covers(new_scope) {
                    return false;
                }
            }
        }
        true
    }
    pub(crate) fn canonical(&self) -> Self {
        Self {
            player: self.player.as_ref().map(TrackingResourceScope::canonical),
            library: self.library.as_ref().map(TrackingResourceScope::canonical),
        }
    }
    pub(crate) fn fingerprint(&self) -> String {
        let bytes = serde_json::to_vec(&self.canonical()).unwrap_or_default();
        format!("{:x}", Sha256::digest(bytes))
    }
    pub(crate) fn wire(&self) -> Value {
        json!({
            "player": self.player.as_ref().map(resource_wire),
            "library": self.library.as_ref().map(resource_wire),
        })
    }
    pub(crate) fn resources_wire(&self) -> Value {
        let mut resources = Vec::new();
        if let Some(scope) = &self.player {
            resources.push(json!({"name":"player","resource":"player","types":scope.types,"id_prefixes":scope.id_prefixes,"idPrefixes":scope.id_prefixes}));
        }
        if let Some(scope) = &self.library {
            resources.push(json!({"name":"library","resource":"library","types":scope.types,"id_prefixes":scope.id_prefixes,"idPrefixes":scope.id_prefixes}));
        }
        Value::Array(resources)
    }
}

fn resource_wire(scope: &TrackingResourceScope) -> Value {
    json!({
        "types": scope.types,
        "id_prefixes": scope.id_prefixes,
        "idPrefixes": scope.id_prefixes,
    })
}

fn bounded_list(value: &Value) -> Option<Vec<String>> {
    Some(
        value
            .as_array()?
            .iter()
            .take(64)
            .filter_map(|v| viptv_provider::extras::bounded_exact_text(v, 128))
            .collect(),
    )
}

pub(crate) fn parse_tracking_scope(manifest: &Value) -> TrackingScope {
    let resources = manifest["resources"].as_array();
    let global_types = bounded_list(&manifest["types"]);
    let global_prefixes = bounded_list(&manifest["idPrefixes"]);
    let mut player = None;
    let mut library = None;
    for resource in resources.into_iter().flatten() {
        let (name, own_types, own_prefixes) = match resource {
            Value::String(name) => (name.as_str(), None, None),
            Value::Object(_) => (
                resource["name"].as_str().unwrap_or_default(),
                bounded_list(&resource["types"]),
                bounded_list(&resource["idPrefixes"]),
            ),
            _ => continue,
        };
        let slot = match name {
            "player" => &mut player,
            "library" => &mut library,
            _ => continue,
        };
        if slot.is_some() {
            continue;
        }
        *slot = Some(TrackingResourceScope {
            types: own_types.or_else(|| global_types.clone()),
            id_prefixes: own_prefixes.or_else(|| global_prefixes.clone()),
        });
    }
    TrackingScope { player, library }
}

pub(crate) fn resource_names(manifest: &Value) -> Vec<String> {
    let mut names = Vec::new();
    for resource in manifest["resources"].as_array().into_iter().flatten() {
        let name = resource
            .as_str()
            .or_else(|| resource["name"].as_str())
            .unwrap_or_default();
        if matches!(
            name,
            "catalog" | "meta" | "stream" | "subtitles" | "player" | "library"
        ) && !names.iter().any(|known| known == name)
        {
            names.push(name.to_owned());
        }
    }
    names
}

fn has_token(raw: &str, token: &str) -> bool {
    raw.split(|c: char| !c.is_ascii_alphanumeric())
        .any(|part| part.eq_ignore_ascii_case(token))
}

pub(crate) fn provider_identity(manifest: &Value, manifest_url: &str) -> Option<&'static str> {
    let id = manifest["id"].as_str().unwrap_or_default().to_ascii_lowercase();
    let id_match = has_token(&id, "simkl")
        || id.starts_with("simkl")
        || id.ends_with("simkl");
    if id_match {
        return Some("simkl");
    }
    if let Ok(url) = url::Url::parse(manifest_url) {
        let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
        if has_token(&host, "simkl") {
            return Some("simkl");
        }
        if url
            .path_segments()
            .into_iter()
            .flatten()
            .any(|part| has_token(part, "simkl"))
        {
            return Some("simkl");
        }
    }
    None
}

pub(crate) fn provider_name(provider: Option<&str>) -> Option<&'static str> {
    match provider {
        Some("simkl") => Some("Simkl"),
        _ => None,
    }
}

pub(crate) fn profile_of(principal: &auth::Principal) -> Option<i64> {
    match principal {
        auth::Principal::Account { profile_id, .. } => *profile_id,
    }
}

fn table_exists(db: &Connection, name: &str) -> bool {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
        [name],
        |r| r.get::<_, bool>(0),
    )
    .unwrap_or(false)
}

pub(crate) fn init(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS addon_tracking_consents(
            profile_id INTEGER NOT NULL,
            addon_id INTEGER NOT NULL,
            consented INTEGER NOT NULL DEFAULT 0,
            consented_scope TEXT NOT NULL DEFAULT '',
            scope_fingerprint TEXT NOT NULL DEFAULT '',
            native_overlap_opt_in INTEGER NOT NULL DEFAULT 0,
            updated_at INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY(profile_id, addon_id)
        );",
    )?;
    let has_fingerprint: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('addon_tracking_consents') WHERE name='scope_fingerprint')",
        [],
        |r| r.get(0),
    )?;
    if !has_fingerprint {
        db.execute_batch(
            "ALTER TABLE addon_tracking_consents ADD COLUMN scope_fingerprint TEXT NOT NULL DEFAULT '';",
        )?;
    }
    Ok(())
}

pub(crate) fn clear_addon_consents(db: &Connection, addon_id: i64) -> rusqlite::Result<()> {
    if !table_exists(db, "addon_tracking_consents") {
        return Ok(());
    }
    db.execute(
        "DELETE FROM addon_tracking_consents WHERE addon_id=?1",
        [addon_id],
    )?;
    Ok(())
}

#[derive(Clone, Debug)]
pub(crate) struct ConsentRecord {
    pub consented: bool,
    pub scope: Option<TrackingScope>,
    pub native_overlap_opt_in: bool,
    pub updated_at: i64,
}

pub(crate) fn consent_record(
    db: &Connection,
    profile: i64,
    addon: i64,
) -> rusqlite::Result<Option<ConsentRecord>> {
    if !table_exists(db, "addon_tracking_consents") {
        return Ok(None);
    }
    let row: Option<(bool, String, bool, i64)> = db
        .query_row(
            "SELECT consented,consented_scope,native_overlap_opt_in,updated_at FROM addon_tracking_consents WHERE profile_id=?1 AND addon_id=?2",
            params![profile, addon],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    Ok(row.map(|(consented, raw, opt_in, updated_at)| {
        let scope = if raw.is_empty() {
            None
        } else {
            serde_json::from_str::<TrackingScope>(&raw).ok()
        };
        ConsentRecord {
            consented,
            scope,
            native_overlap_opt_in: opt_in,
            updated_at,
        }
    }))
}

pub(crate) fn profile_is_kids(db: &Connection, profile: i64) -> rusqlite::Result<bool> {
    if !table_exists(db, "kids_profiles") {
        return Ok(false);
    }
    db.query_row(
        "SELECT enabled FROM kids_profiles WHERE profile_id=?1",
        [profile],
        |r| r.get::<_, bool>(0),
    )
    .optional()
    .map(|value| value.unwrap_or(false))
}

pub(crate) fn simkl_linked(db: &Connection, account: i64, profile: i64) -> rusqlite::Result<bool> {
    if !table_exists(db, "simkl_links") {
        return Ok(false);
    }
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM simkl_links WHERE account_id=?1 AND profile_id=?2 AND credential IS NOT NULL)",
        params![account, profile],
        |r| r.get(0),
    )
}

pub(crate) fn profile_addon_enabled(
    db: &Connection,
    account: i64,
    profile: i64,
    addon: i64,
) -> rusqlite::Result<bool> {
    if !table_exists(db, "engine_profile_configuration") {
        return Ok(true);
    }
    let saved: Option<String> = db
        .query_row(
            "SELECT value FROM engine_profile_configuration WHERE profile_id=?1 AND account_id=?2",
            params![profile, account],
            |r| r.get(0),
        )
        .optional()?;
    let Some(saved) = saved else {
        return Ok(true);
    };
    let Ok(configuration) =
        serde_json::from_str::<viptv_engine::profile::ProfileConfiguration>(&saved)
    else {
        return Ok(false);
    };
    Ok(configuration.assignments.iter().any(|assignment| {
        assignment.connection_id == format!("addon:{addon}") && !assignment.enabled.is_empty()
    }))
}

fn profile_owned(
    db: &Connection,
    account: i64,
    profile: i64,
) -> rusqlite::Result<bool> {
    if !table_exists(db, "profile_owners") {
        return Ok(true);
    }
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM profile_owners WHERE account_id=?1 AND profile_id=?2)",
        params![account, profile],
        |r| r.get(0),
    )
}

fn state_for(
    db: &Connection,
    account: i64,
    profile: i64,
    addon: i64,
    scope: &TrackingScope,
    provider: Option<&str>,
    addon_enabled: bool,
) -> rusqlite::Result<(Option<&'static str>, ConsentRecord, bool)> {
    let kids_blocked = profile_is_kids(db, profile)?;
    let profile_enabled = addon_enabled
        && profile_owned(db, account, profile)?
        && profile_addon_enabled(db, account, profile, addon)?;
    let consent = consent_record(db, profile, addon)?.unwrap_or(ConsentRecord {
        consented: false,
        scope: None,
        native_overlap_opt_in: false,
        updated_at: 0,
    });
    let overlay_linked = provider == Some("simkl") && simkl_linked(db, account, profile)?;
    let covers = consent.consented
        && consent
            .scope
            .as_ref()
            .is_some_and(|stored| stored.covers(scope));
    let state = if !scope.is_tracking() {
        None
    } else if kids_blocked {
        Some("kids_blocked")
    } else if !profile_enabled {
        Some("profile_disabled")
    } else if consent.consented && !covers {
        Some("needs_reconsent")
    } else if overlay_linked && !consent.native_overlap_opt_in {
        Some("native_overlap_paused")
    } else if !consent.consented {
        Some("not_sharing")
    } else {
        Some("active")
    };
    Ok((state, consent, overlay_linked))
}

pub(crate) fn status(
    db: &Connection,
    account: i64,
    profile: Option<i64>,
    addon: i64,
    addon_enabled: bool,
    manifest_url: &str,
    manifest: &Value,
) -> rusqlite::Result<Value> {
    let scope = parse_tracking_scope(manifest);
    let provider = provider_identity(manifest, manifest_url);
    let tracking = scope.is_tracking();
    let fingerprint = if tracking {
        Some(scope.fingerprint())
    } else {
        None
    };
    let mut value = json!({
        "tracking": tracking,
        "capability": if tracking { json!("Tracking") } else { Value::Null },
        "events": scope.events(),
        "resources": scope.resources_wire(),
        "scope": scope.wire(),
        "scope_fingerprint": fingerprint,
        "state": Value::Null,
        "dispatch": false,
        "profile_id": profile,
        "kids": false,
        "profile_enabled": false,
        "consented": false,
        "native_overlap_opt_in": false,
        "consent": {
            "granted": false,
            "stored": false,
            "needs_reconsent": false,
            "covers_current_scope": false,
            "scope_fingerprint": Value::Null,
            "native_overlap_opt_in": false,
            "updated_at": Value::Null,
        },
        "overlap": {
            "provider": provider,
            "provider_name": provider_name(provider),
            "linked": false,
            "opt_in": false,
            "dispatch_allowed": true,
        },
        "provider": provider,
        "provider_name": provider_name(provider),
    });
    if let Some(profile) = profile {
        let (state, consent, overlay_linked) =
            state_for(db, account, profile, addon, &scope, provider, addon_enabled)?;
        let kids_blocked = profile_is_kids(db, profile)?;
        let profile_enabled = addon_enabled
            && profile_owned(db, account, profile)?
            && profile_addon_enabled(db, account, profile, addon)?;
        let covers = consent.consented
            && consent
                .scope
                .as_ref()
                .is_some_and(|stored| stored.covers(&scope));
        let opt_in = consent.native_overlap_opt_in;
        let stored_fingerprint = consent.scope.as_ref().map(TrackingScope::fingerprint);
        value["state"] = json!(state);
        value["dispatch"] = json!(state == Some("active"));
        value["kids"] = json!(kids_blocked);
        value["profile_enabled"] = json!(profile_enabled);
        value["consented"] = json!(consent.consented && covers);
        value["native_overlap_opt_in"] = json!(opt_in);
        value["consent"] = json!({
            "granted": consent.consented && covers,
            "stored": consent.consented,
            "needs_reconsent": consent.consented && !covers,
            "covers_current_scope": covers,
            "scope_fingerprint": stored_fingerprint,
            "native_overlap_opt_in": opt_in,
            "updated_at": if consent.updated_at > 0 { json!(consent.updated_at) } else { Value::Null },
        });
        value["overlap"] = json!({
            "provider": provider,
            "provider_name": provider_name(provider),
            "linked": overlay_linked,
            "opt_in": opt_in,
            "dispatch_allowed": !overlay_linked || opt_in,
        });
    }
    Ok(value)
}

pub(crate) fn scope_preview(
    scope: &TrackingScope,
    manifest: &Value,
    manifest_url: &str,
    profile: Option<i64>,
    db: Option<&Connection>,
    account: Option<i64>,
) -> Value {
    let provider = provider_identity(manifest, manifest_url);
    let mut value = json!({
        "tracking": scope.is_tracking(),
        "capability": if scope.is_tracking() { json!("Tracking") } else { Value::Null },
        "events": scope.events(),
        "resources": scope.resources_wire(),
        "resource_names": resource_names(manifest),
        "scope": scope.wire(),
        "scope_fingerprint": scope.is_tracking().then(|| scope.fingerprint()),
        "provider": provider,
        "provider_name": provider_name(provider),
        "overlap": {
            "provider": provider,
            "provider_name": provider_name(provider),
            "linked": false,
            "opt_in": false,
            "dispatch_allowed": true,
        },
        "kids": false,
        "consent_required": scope.is_tracking(),
        "can_install": true,
    });
    if let (Some(db), Some(account), Some(profile)) = (db, account, profile) {
        let kids_blocked = profile_is_kids(db, profile).unwrap_or(false);
        let linked = provider == Some("simkl") && simkl_linked(db, account, profile).unwrap_or(false);
        value["kids"] = json!(kids_blocked);
        value["overlap"]["linked"] = json!(linked);
        value["overlap"]["dispatch_allowed"] = json!(!linked);
        value["can_install"] = json!(!(scope.is_tracking() && kids_blocked));
    }
    value
}

pub(crate) fn grant_consent(
    db: &Connection,
    profile: i64,
    addon: i64,
    scope: &TrackingScope,
    native_overlap_opt_in: Option<bool>,
    now: i64,
) -> rusqlite::Result<()> {
    let existing = consent_record(db, profile, addon)?.unwrap_or(ConsentRecord {
        consented: false,
        scope: None,
        native_overlap_opt_in: false,
        updated_at: 0,
    });
    let opt_in = native_overlap_opt_in.unwrap_or(existing.native_overlap_opt_in);
    let canonical = scope.canonical();
    let stored = serde_json::to_string(&canonical).unwrap_or_default();
    let fingerprint = scope.fingerprint();
    db.execute(
        "INSERT INTO addon_tracking_consents(profile_id,addon_id,consented,consented_scope,scope_fingerprint,native_overlap_opt_in,updated_at)
         VALUES(?1,?2,1,?3,?4,?5,?6)
         ON CONFLICT(profile_id,addon_id) DO UPDATE SET consented=1,consented_scope=excluded.consented_scope,scope_fingerprint=excluded.scope_fingerprint,native_overlap_opt_in=excluded.native_overlap_opt_in,updated_at=excluded.updated_at",
        params![profile, addon, stored, fingerprint, opt_in, now],
    )?;
    Ok(())
}

pub(crate) fn revoke_consent(db: &Connection, profile: i64, addon: i64, now: i64) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO addon_tracking_consents(profile_id,addon_id,consented,consented_scope,scope_fingerprint,native_overlap_opt_in,updated_at)
         VALUES(?1,?2,0,'','',0,?3)
         ON CONFLICT(profile_id,addon_id) DO UPDATE SET consented=0,consented_scope='',scope_fingerprint='',native_overlap_opt_in=0,updated_at=excluded.updated_at",
        params![profile, addon, now],
    )?;
    Ok(())
}

pub(crate) fn set_overlap_opt_in(
    db: &Connection,
    profile: i64,
    addon: i64,
    opt_in: bool,
    now: i64,
) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE addon_tracking_consents SET native_overlap_opt_in=?3,updated_at=?4 WHERE profile_id=?1 AND addon_id=?2",
        params![profile, addon, opt_in, now],
    )?;
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LibraryVideo {
    pub id: String,
    pub season: Option<u32>,
    pub episode: Option<u32>,
}

#[derive(Clone, Debug)]
pub(crate) enum TrackingEvent {
    Player {
        action: String,
        position_millis: u64,
        duration_millis: u64,
    },
    Library {
        action: String,
        videos: Vec<LibraryVideo>,
    },
}

impl TrackingEvent {
    pub(crate) fn resource(&self) -> TrackingEvents {
        match self {
            Self::Player { .. } => TrackingEvents::Player,
            Self::Library { .. } => TrackingEvents::Library,
        }
    }
    fn coalesce_action(&self) -> Option<&str> {
        match self {
            Self::Player { action, .. } if matches!(action.as_str(), "start" | "pause") => {
                Some(action.as_str())
            }
            _ => None,
        }
    }
}

#[derive(Clone)]
struct Job {
    account_id: i64,
    profile_id: i64,
    addon_id: i64,
    event: TrackingEvent,
    identity: MediaIdentity,
    parent_identity: Option<MediaIdentity>,
    scope_fingerprint: String,
    provider_id: Option<String>,
    fixture: bool,
    vault: Option<Arc<crate::secret_store::Vault>>,
    simkl: Arc<crate::simkl::Service>,
    db: Arc<Mutex<Connection>>,
    cross_ids: Arc<crate::engine_v3::cross_ids::Service>,
    coalesce_key: Option<String>,
    ready_at: Instant,
}

#[derive(Default)]
struct ProfileQueue {
    jobs: VecDeque<Job>,
    worker_active: bool,
}

pub(crate) struct Queue {
    db: Arc<Mutex<Connection>>,
    queues: Mutex<HashMap<i64, ProfileQueue>>,
    #[cfg(test)]
    held: Arc<tokio::sync::Mutex<()>>,
}

impl Queue {
    pub(crate) fn new(db: Arc<Mutex<Connection>>) -> Self {
        Self {
            db,
            queues: Mutex::new(HashMap::new()),
            #[cfg(test)]
            held: Arc::default(),
        }
    }
    #[cfg(test)]
    pub(crate) async fn hold_dispatch(&self) -> tokio::sync::OwnedMutexGuard<()> {
        self.held.clone().lock_owned().await
    }
    #[cfg(test)]
    pub(crate) async fn drained(&self) {
        tokio::time::timeout(Duration::from_secs(30), async {
            while self.queues.lock().is_ok_and(|queues| !queues.is_empty()) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("tracking queue drains");
    }
    fn enqueue(self: &Arc<Self>, profile: i64, mut job: Job) {
        job.ready_at = if job.coalesce_key.is_some() {
            Instant::now() + COALESCE_DELAY
        } else {
            Instant::now()
        };
        let Ok(mut queues) = self.queues.lock() else {
            return;
        };
        let state = queues.entry(profile).or_default();
        if let Some(key) = job.coalesce_key.clone() {
            if let Some(position) = state
                .jobs
                .iter()
                .position(|existing| existing.coalesce_key.as_deref() == Some(key.as_str()))
            {
                state.jobs.remove(position);
            }
        }
        if state.jobs.len() >= PROFILE_QUEUE_LIMIT {
            state.jobs.pop_front();
        }
        state.jobs.push_back(job);
        if !state.worker_active {
            state.worker_active = true;
            let queue = self.clone();
            tokio::spawn(async move { queue.drain(profile).await });
        }
    }
    async fn drain(self: Arc<Self>, profile: i64) {
        loop {
            let job = loop {
                let wait = {
                    let Ok(mut queues) = self.queues.lock() else {
                        return;
                    };
                    let Some(state) = queues.get_mut(&profile) else {
                        return;
                    };
                    let Some(front) = state.jobs.front() else {
                        state.worker_active = false;
                        queues.remove(&profile);
                        return;
                    };
                    let now = Instant::now();
                    if front.ready_at > now {
                        Some(front.ready_at.duration_since(now))
                    } else {
                        None
                    }
                };
                if let Some(wait) = wait {
                    tokio::time::sleep(wait.min(Duration::from_millis(25))).await;
                    continue;
                }
                #[cfg(test)]
                if self.held.try_lock().is_err() {
                    drop(self.held.lock().await);
                    continue;
                }
                let Ok(mut queues) = self.queues.lock() else {
                    return;
                };
                let Some(state) = queues.get_mut(&profile) else {
                    return;
                };
                match state.jobs.pop_front() {
                    Some(job) => break job,
                    None => {
                        state.worker_active = false;
                        queues.remove(&profile);
                        return;
                    }
                }
            };
            self.dispatch(job).await;
        }
    }
    async fn dispatch(&self, job: Job) {
        let Some(event_type) = event_type(&job.identity).map(str::to_owned) else {
            return;
        };
        let (target_id, resolved_videos) = match &job.event {
            TrackingEvent::Player { .. } => {
                let Some(video_id) = resolve_video_id(&job, &event_type).await else {
                    return;
                };
                (video_id, Vec::new())
            }
            TrackingEvent::Library { videos, .. } => {
                let Some(resolved) = resolve_library_target(&job, videos).await else {
                    return;
                };
                resolved
            }
        };
        let Some(url) = (|| {
            let db = self.db.lock().ok()?;
            let target = check_fence(&db, &job, &event_type, &target_id)?;
            build_url(
                &target.manifest_url,
                &job.event,
                &event_type,
                &target_id,
                &resolved_videos,
            )
        })() else {
            return;
        };
        if let Ok(target) = url::Url::parse(&url) {
            let _ = tokio::time::timeout(
                DISPATCH_TIMEOUT,
                crate::source_http::bytes(
                    target,
                    RESPONSE_LIMIT,
                    REQUEST_TIMEOUT,
                    job.fixture,
                    true,
                ),
            )
            .await;
        }
    }
    pub(crate) fn purge_profile(&self, profile: i64) {
        if let Ok(mut queues) = self.queues.lock() {
            if let Some(state) = queues.get_mut(&profile) {
                state.jobs.clear();
            }
        }
    }
    pub(crate) fn purge_profile_addon(&self, profile: i64, addon: i64) {
        if let Ok(mut queues) = self.queues.lock() {
            if let Some(state) = queues.get_mut(&profile) {
                state.jobs.retain(|job| job.addon_id != addon);
            }
        }
    }
    pub(crate) fn purge_addon(&self, addon: i64) {
        if let Ok(mut queues) = self.queues.lock() {
            for state in queues.values_mut() {
                state.jobs.retain(|job| job.addon_id != addon);
            }
        }
    }
    pub(crate) fn purge_profile_provider(&self, profile: i64, provider: &str) {
        if let Ok(mut queues) = self.queues.lock() {
            if let Some(state) = queues.get_mut(&profile) {
                state
                    .jobs
                    .retain(|job| job.provider_id.as_deref() != Some(provider));
            }
        }
    }
    #[cfg(test)]
    pub(crate) fn pending_len(&self, profile: i64) -> usize {
        self.queues
            .lock()
            .ok()
            .and_then(|queues| queues.get(&profile).map(|state| state.jobs.len()))
            .unwrap_or(0)
    }
}

struct DispatchTarget {
    manifest_url: String,
}

fn check_fence(
    db: &Connection,
    job: &Job,
    event_type: &str,
    video_id: &str,
) -> Option<DispatchTarget> {
    let row: Option<(bool, String, String, i64)> = db
        .query_row(
            "SELECT enabled,manifest_url,manifest,credentials_version FROM addons WHERE id=?1 AND account_id=?2",
            params![job.addon_id, job.account_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .ok()?;
    let (enabled, manifest_url, manifest, version) = row?;
    if !enabled
        || !profile_owned(db, job.account_id, job.profile_id).ok()?
        || profile_is_kids(db, job.profile_id).ok()?
    {
        return None;
    }
    let (manifest_url, manifest) = credentials_v2::read(
        db,
        job.vault.as_deref(),
        job.account_id,
        job.addon_id,
        manifest_url,
        manifest,
        version,
    )
    .ok()?;
    let scope = parse_tracking_scope(&manifest);
    if !scope.is_tracking() || scope.fingerprint() != job.scope_fingerprint {
        return None;
    }
    if !profile_addon_enabled(db, job.account_id, job.profile_id, job.addon_id).ok()? {
        return None;
    }
    let provider = provider_identity(&manifest, &manifest_url);
    let (state, consent, overlay_linked) = state_for(
        db,
        job.account_id,
        job.profile_id,
        job.addon_id,
        &scope,
        provider,
        true,
    )
    .ok()?;
    if state != Some("active") {
        return None;
    }
    if overlay_linked
        && provider == Some("simkl")
        && !consent.native_overlap_opt_in
    {
        return None;
    }
    if !scope.wants(job.event.resource(), event_type, video_id) {
        return None;
    }
    Some(DispatchTarget { manifest_url })
}

fn event_type(identity: &MediaIdentity) -> Option<&'static str> {
    match identity.kind.as_str() {
        "movie" => Some("movie"),
        "series" => Some("series"),
        "live" => Some("tv"),
        _ => None,
    }
}

fn valid_imdb(raw: &str) -> bool {
    raw.len() <= 16
        && raw.len() > 2
        && raw
            .strip_prefix("tt")
            .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
}

fn valid_video_id(raw: &str) -> bool {
    !raw.is_empty() && raw.len() <= 512 && !raw.chars().any(char::is_control)
}

fn own_video_id(identity: &MediaIdentity, parent: Option<&MediaIdentity>) -> Option<String> {
    let id = identity.id.as_str();
    if !valid_video_id(id) {
        return None;
    }
    if id.starts_with("tt") {
        if identity.kind == "movie" && identity.episode.is_none() {
            return Some(id.to_owned());
        }
        let coords = identity
            .episode
            .as_ref()
            .map(|episode| (episode.season_number(), episode.episode));
        let title = id
            .split(':')
            .next()
            .filter(|title| valid_imdb(title))
            .or_else(|| {
                parent.and_then(|parent| {
                    parent
                        .id
                        .split(':')
                        .next()
                        .filter(|title| valid_imdb(title))
                })
            })
            .or_else(|| valid_imdb(id).then_some(id));
        if let Some(title) = title {
            if let Some((season, episode)) = coords {
                return Some(format!("{title}:{season}:{episode}"));
            }
            if id.contains(':') {
                return Some(id.to_owned());
            }
            return Some(title.to_owned());
        }
    }
    Some(id.to_owned())
}

fn own_meta_id(identity: &MediaIdentity) -> Option<String> {
    let id = identity.id.as_str();
    if !valid_video_id(id) {
        return None;
    }
    if id.starts_with("tt") {
        if let Some(title) = id.split(':').next().filter(|title| valid_imdb(title)) {
            return Some(title.to_owned());
        }
    }
    Some(id.to_owned())
}

fn identity_imdb(identity: &MediaIdentity, parent: Option<&MediaIdentity>) -> Option<String> {
    let mut found: Vec<String> = Vec::new();
    for id in identity
        .ids
        .iter()
        .chain(parent.into_iter().flat_map(|parent| parent.ids.iter()))
    {
        if id.namespace == "imdb" && valid_imdb(&id.value) && !found.contains(&id.value) {
            found.push(id.value.clone());
        }
    }
    (found.len() == 1).then(|| found.remove(0))
}

fn parse_simkl_raw(
    raw: &str,
    coords: Option<(u32, u32)>,
) -> Option<(String, u64, Option<(u32, u32)>)> {
    let parts: Vec<&str> = raw.split(':').collect();
    if parts.len() != 3 && parts.len() != 5 {
        return None;
    }
    if parts[0] != "simkl" {
        return None;
    }
    let category = match parts[1] {
        "movie" | "movies" => "movie".to_owned(),
        "tv" | "shows" | "tv_shows" => "tv".to_owned(),
        "anime" => "anime".to_owned(),
        _ => return None,
    };
    let id: u64 = parts[2].parse().ok().filter(|id| *id > 0)?;
    let parsed = if parts.len() == 5 {
        let season: u32 = parts[3].parse().ok()?;
        let episode: u32 = parts[4].parse().ok()?;
        Some((season, episode))
    } else {
        None
    };
    Some((category, id, coords.or(parsed)))
}

fn parse_simkl_identity(
    identity: &MediaIdentity,
) -> Option<(String, u64, Option<(u32, u32)>)> {
    let coords = identity
        .episode
        .as_ref()
        .map(|episode| (episode.season_number(), episode.episode));
    parse_simkl_raw(&identity.id, coords)
}

async fn resolve_library_target(
    job: &Job,
    videos: &[LibraryVideo],
) -> Option<(String, Vec<String>)> {
    let mut resolved = Vec::new();
    let mut push_unique = |value: String| {
        if valid_video_id(&value) && !resolved.contains(&value) {
            resolved.push(value);
        }
    };
    if job.identity.id.starts_with("simkl:") {
        let (category, id, _) = parse_simkl_identity(&job.identity)?;
        let imdb = resolve_simkl_imdb(job, &category, id).await?;
        if !valid_imdb(&imdb) {
            return None;
        }
        if videos.is_empty() {
            return Some((imdb, Vec::new()));
        }
        for video in videos {
            let coords = video
                .season
                .zip(video.episode)
                .or_else(|| parse_simkl_raw(&video.id, None).and_then(|(_, _, coords)| coords));
            if let Some((season, episode)) = coords {
                push_unique(format!("{imdb}:{season}:{episode}"));
            }
        }
        // Never downgrade an unmappable episode mark into a whole-title mark.
        if resolved.is_empty() {
            return None;
        }
        return Some((imdb, resolved));
    }
    let meta_id = own_meta_id(&job.identity)?;
    if videos.is_empty() {
        return Some((meta_id, Vec::new()));
    }
    for video in videos {
        if !valid_video_id(&video.id) {
            continue;
        }
        let formatted = if video.id.starts_with("tt") && valid_imdb(&meta_id) {
            match video.season.zip(video.episode) {
                Some((season, episode)) => format!("{meta_id}:{season}:{episode}"),
                None => video.id.clone(),
            }
        } else {
            video.id.clone()
        };
        push_unique(formatted);
    }
    if resolved.is_empty() {
        return None;
    }
    Some((meta_id, resolved))
}

async fn resolve_video_id(job: &Job, event_type: &str) -> Option<String> {
    let _ = event_type;
    let identity = &job.identity;
    if identity.id.starts_with("simkl:") {
        let (category, id, coords) = parse_simkl_identity(identity)?;
        let imdb = resolve_simkl_imdb(job, &category, id).await?;
        if identity.kind == "movie" || category == "movie" {
            return valid_imdb(&imdb).then_some(imdb);
        }
        if let Some((season, episode)) = coords {
            return Some(format!("{imdb}:{season}:{episode}"));
        }
        return valid_imdb(&imdb).then_some(imdb);
    }
    own_video_id(identity, job.parent_identity.as_ref())
}

async fn resolve_simkl_imdb(job: &Job, category: &str, id: u64) -> Option<String> {
    if job.simkl.public_configured() {
        match crate::simkl::verified_imdb_id(&job.db, &job.simkl, category, id).await {
            crate::simkl::VerifiedImdb::Mapped(imdb) => return Some(imdb),
            crate::simkl::VerifiedImdb::Unmappable => {}
            crate::simkl::VerifiedImdb::Unavailable => {}
        }
    }
    if category == "anime" || job.cross_ids.is_loopback_fixture() {
        let ids = [ExternalId {
            namespace: "simkl".into(),
            value: id.to_string(),
        }];
        if let Ok(cross) = tokio::time::timeout(
            Duration::from_millis(1500),
            job.cross_ids.resolve(&ids),
        )
        .await
        {
            if let Some(imdb) = cross.imdb.filter(|imdb| valid_imdb(imdb)) {
                return Some(imdb);
            }
        }
    }
    identity_imdb(&job.identity, job.parent_identity.as_ref())
}

fn build_url(
    manifest_url: &str,
    event: &TrackingEvent,
    event_type: &str,
    target_id: &str,
    resolved_videos: &[String],
) -> Option<String> {
    match event {
        TrackingEvent::Player {
            action,
            position_millis,
            duration_millis,
        } => {
            if !matches!(action.as_str(), "start" | "pause" | "stop") {
                return None;
            }
            let endpoint = Addons::endpoint(manifest_url, &["player", event_type, target_id]).ok()?;
            let mut url = url::Url::parse(&endpoint).ok()?;
            let path = format!(
                "{}/action={}&currentTime={}&duration={}.json",
                url.path().trim_end_matches('/'),
                action,
                position_millis,
                duration_millis
            );
            url.set_path(&path);
            Some(url.to_string())
        }
        TrackingEvent::Library { action, .. } => {
            if !matches!(
                action.as_str(),
                "libraryAdd" | "libraryRemove" | "watched" | "unwatched"
            ) {
                return None;
            }
            let endpoint =
                Addons::endpoint(manifest_url, &["library", event_type, target_id]).ok()?;
            let mut url = url::Url::parse(&endpoint).ok()?;
            let mut path = format!(
                "{}/action={}",
                url.path().trim_end_matches('/'),
                action
            );
            if !resolved_videos.is_empty() {
                let encoded = resolved_videos
                    .iter()
                    .take(LIBRARY_EVENT_VIDEOS_COUNT)
                    .map(|value| {
                        url::form_urlencoded::byte_serialize(value.as_bytes()).collect::<String>()
                    })
                    .collect::<Vec<_>>()
                    .join(",");
                path.push_str(&format!("&videoId={encoded}"));
            }
            path.push_str(".json");
            url.set_path(&path);
            Some(url.to_string())
        }
    }
}

struct Candidate {
    addon_id: i64,
    scope: TrackingScope,
    provider: Option<String>,
}

fn candidates(
    db: &Connection,
    vault: Option<&crate::secret_store::Vault>,
    account: i64,
    profile: i64,
    addon_enabled: bool,
) -> rusqlite::Result<Vec<Candidate>> {
    if profile_is_kids(db, profile)? || !profile_owned(db, account, profile)? {
        return Ok(Vec::new());
    }
    let rows: Vec<(i64, bool, String, String, i64)> = db
        .prepare(
            "SELECT id,enabled,manifest_url,manifest,credentials_version FROM addons WHERE account_id=?1 ORDER BY priority,id",
        )?
        .query_map([account], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut out = Vec::new();
    for (addon_id, enabled, manifest_url, manifest, version) in rows {
        if !addon_enabled || !enabled {
            continue;
        }
        let Ok((manifest_url, manifest)) = credentials_v2::read(
            db,
            vault,
            account,
            addon_id,
            manifest_url,
            manifest,
            version,
        ) else {
            continue;
        };
        let scope = parse_tracking_scope(&manifest);
        if !scope.is_tracking() {
            continue;
        }
        if !profile_addon_enabled(db, account, profile, addon_id)? {
            continue;
        }
        let provider = provider_identity(&manifest, &manifest_url);
        let (state, _, _) =
            state_for(db, account, profile, addon_id, &scope, provider, true)?;
        if state != Some("active") {
            continue;
        }
        out.push(Candidate {
            addon_id,
            scope,
            provider: provider.map(str::to_owned),
        });
    }
    Ok(out)
}

pub(crate) fn has_eligible_player(
    app: &crate::App,
    profile: i64,
    identity: &MediaIdentity,
    parent: Option<&MediaIdentity>,
) -> bool {
    let Some(account) = app.identity().account_id() else {
        return false;
    };
    let Some(event_type) = event_type(identity) else {
        return false;
    };
    let Ok(db) = app.db.lock() else {
        return false;
    };
    let Ok(list) = candidates(
        &db,
        app.addons.vault.as_deref(),
        account,
        profile,
        true,
    ) else {
        return false;
    };
    if list.is_empty() {
        return false;
    }
    let own_id = if identity.id.starts_with("simkl:") {
        None
    } else {
        own_video_id(identity, parent)
    };
    list.iter().any(|candidate| {
        let Some(player) = candidate.scope.player.as_ref() else {
            return false;
        };
        if !player
            .types
            .as_ref()
            .is_none_or(|types| types.iter().any(|t| t == event_type))
        {
            return false;
        }
        if identity.id.starts_with("simkl:") {
            return true;
        }
        own_id
            .as_ref()
            .is_some_and(|id| candidate.scope.wants(TrackingEvents::Player, event_type, id))
    })
}

pub(crate) fn enqueue_player_event(
    app: &crate::App,
    profile: i64,
    identity: &MediaIdentity,
    parent: Option<&MediaIdentity>,
    attempt_id: &str,
    action: &str,
    position_millis: u64,
    duration_millis: u64,
) -> usize {
    let Some(account) = app.identity().account_id() else {
        return 0;
    };
    let Some(event_type) = event_type(identity) else {
        return 0;
    };
    let Ok(db) = app.db.lock() else {
        return 0;
    };
    let Ok(list) = candidates(
        &db,
        app.addons.vault.as_deref(),
        account,
        profile,
        true,
    ) else {
        return 0;
    };
    let own_id = if identity.id.starts_with("simkl:") {
        None
    } else {
        own_video_id(identity, parent)
    };
    let fixture = app.addons.fixture_transport();
    let vault = app.addons.vault.clone();
    let simkl = app.simkl.clone();
    let cross_ids = app.cross_ids.clone();
    let mut queued = 0;
    for candidate in list {
        let Some(scope) = candidate.scope.player.as_ref() else {
            continue;
        };
        if !scope
            .types
            .as_ref()
            .is_none_or(|types| types.iter().any(|t| t == event_type))
        {
            continue;
        }
        if !identity.id.starts_with("simkl:") {
            let Some(video_id) = own_id.as_deref() else {
                continue;
            };
            if !candidate
                .scope
                .wants(TrackingEvents::Player, event_type, video_id)
            {
                continue;
            }
        }
        let event = TrackingEvent::Player {
            action: action.to_owned(),
            position_millis,
            duration_millis,
        };
        let coalesce_key = event
            .coalesce_action()
            .map(|kind| format!("player:{}:{attempt_id}:{kind}", candidate.addon_id));
        let job = Job {
            account_id: account,
            profile_id: profile,
            addon_id: candidate.addon_id,
            event,
            identity: identity.clone(),
            parent_identity: parent.cloned(),
            scope_fingerprint: candidate.scope.fingerprint(),
            provider_id: candidate.provider,
            fixture,
            vault: vault.clone(),
            simkl: simkl.clone(),
            db: app.db.clone(),
            cross_ids: cross_ids.clone(),
            coalesce_key,
            ready_at: Instant::now(),
        };
        app.addons.tracking_queue.enqueue(profile, job);
        queued += 1;
    }
    queued
}

pub(crate) fn enqueue_library_event(
    app: &crate::App,
    profile: i64,
    identity: &MediaIdentity,
    action: &str,
    videos: &[LibraryVideo],
) -> usize {
    if !matches!(
        action,
        "libraryAdd" | "libraryRemove" | "watched" | "unwatched"
    ) {
        return 0;
    }
    let Some(account) = app.identity().account_id() else {
        return 0;
    };
    let Some(event_type) = event_type(identity) else {
        return 0;
    };
    let mut meta_identity = identity.clone();
    meta_identity.episode = None;
    let batches: Vec<Vec<LibraryVideo>> = if videos.is_empty() {
        vec![Vec::new()]
    } else {
        let mut deduped: Vec<LibraryVideo> = Vec::with_capacity(videos.len());
        let mut seen = std::collections::HashSet::with_capacity(videos.len());
        for video in videos {
            if valid_video_id(&video.id) && seen.insert(video.id.clone()) {
                deduped.push(video.clone());
            }
        }
        if deduped.is_empty() {
            return 0;
        }
        deduped
            .chunks(LIBRARY_EVENT_VIDEOS_COUNT)
            .map(|chunk| chunk.to_vec())
            .collect()
    };
    let list = {
        let Ok(db) = app.db.lock() else {
            return 0;
        };
        let Ok(list) = candidates(
            &db,
            app.addons.vault.as_deref(),
            account,
            profile,
            true,
        ) else {
            return 0;
        };
        list
    };
    if list.is_empty() {
        return 0;
    }
    let is_simkl = meta_identity.id.starts_with("simkl:");
    let own_id = if is_simkl {
        None
    } else {
        own_meta_id(&meta_identity)
    };
    let fixture = app.addons.fixture_transport();
    let vault = app.addons.vault.clone();
    let simkl = app.simkl.clone();
    let cross_ids = app.cross_ids.clone();
    let mut queued = 0;
    for candidate in list {
        let Some(scope) = candidate.scope.library.as_ref() else {
            continue;
        };
        if !scope
            .types
            .as_ref()
            .is_none_or(|types| types.iter().any(|t| t == event_type))
        {
            continue;
        }
        if is_simkl {
            if !scope.id_prefixes.as_ref().is_none_or(|prefixes| {
                prefixes
                    .iter()
                    .any(|p| p.is_empty() || "tt".starts_with(p.as_str()) || p.starts_with("tt"))
            }) {
                continue;
            }
        } else {
            let Some(meta_id) = own_id.as_deref() else {
                continue;
            };
            if !candidate
                .scope
                .wants(TrackingEvents::Library, event_type, meta_id)
            {
                continue;
            }
        }
        let fingerprint = candidate.scope.fingerprint();
        for batch in &batches {
            let job = Job {
                account_id: account,
                profile_id: profile,
                addon_id: candidate.addon_id,
                event: TrackingEvent::Library {
                    action: action.to_owned(),
                    videos: batch.clone(),
                },
                identity: meta_identity.clone(),
                parent_identity: None,
                scope_fingerprint: fingerprint.clone(),
                provider_id: candidate.provider.clone(),
                fixture,
                vault: vault.clone(),
                simkl: simkl.clone(),
                db: app.db.clone(),
                cross_ids: cross_ids.clone(),
                coalesce_key: None,
                ready_at: Instant::now(),
            };
            app.addons.tracking_queue.enqueue(profile, job);
            queued += 1;
        }
    }
    queued
}
