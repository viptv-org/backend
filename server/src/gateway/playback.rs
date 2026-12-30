use rusqlite::OptionalExtension;
use super::{
    client::Client,
    protocol,
    registry::{self, AuthorizedGateway},
};
use crate::{
    account_api::Error,
    app_state::{App, ResourceLease},
    util, ApiError,
};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    Extension, Json,
};
use futures::{stream, FutureExt, StreamExt};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

#[path = "playback_captions.rs"]
mod captions;
#[path = "playback_subtitle_sync.rs"]
mod subtitle_sync;
#[path = "playback_preferences.rs"]
mod profile_preferences;
#[path = "playback_view.rs"]
mod viewing;
#[path = "playback_buffering.rs"]
mod buffering;
#[path = "playback_segments.rs"]
pub(crate) mod playback_segments;
#[path = "playback_handover.rs"]
mod handover;
#[path = "playback_failures.rs"]
pub(crate) mod failures;
#[path = "playback_rate.rs"]
pub(crate) mod rate;
#[path = "playback_downloads.rs"]
pub(crate) mod downloads;
#[path = "playback_android_tv.rs"]
mod android_tv;
#[path = "playback_cast.rs"]
pub(crate) mod cast;
pub(crate) use cast::CastAccess;
pub(crate) use captions::attach as attach_subtitle;
pub(crate) use subtitle_sync::{start as start_subtitle_sync, get as get_subtitle_sync, policy as subtitle_sync_policy, stop as stop_subtitle_sync};
pub(crate) use playback_segments::{by_title as segments_by_title, segments as skip_segments};

const LEASE: Duration = Duration::from_secs(60);
const RENEW_AFTER: u64 = 20;

#[derive(Clone, Copy)]
struct ViewerLease {
    window: Duration,
    renew_after: u64,
}
impl ViewerLease {
    const DEFAULT: Self = Self {
        window: LEASE,
        renew_after: RENEW_AFTER,
    };
    fn from_gateway(capabilities: &super::client::Capabilities) -> Self {
        Self {
            window: capabilities
                .viewer_lease_seconds
                .filter(|seconds| (1..=600).contains(seconds))
                .map_or(LEASE, Duration::from_secs),
            renew_after: capabilities.renew_after_seconds.unwrap_or(RENEW_AFTER),
        }
        .bounded()
    }
    fn renewing(self, renew_after: Option<u64>) -> Self {
        Self {
            renew_after: renew_after.unwrap_or(self.renew_after),
            ..self
        }
        .bounded()
    }
    fn bounded(self) -> Self {
        let inside = (self.window.as_secs() * 2 / 3).max(1);
        Self {
            renew_after: self.renew_after.clamp(1, inside),
            ..self
        }
    }
}
const REQUEST_QUOTA: usize = 4096;
const MAX_NATIVE_GRANTS_PER_SESSION: usize = 2;
const MAX_PREPARED_PER_SESSION: usize = 4;
pub(crate) fn init(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS playback_request_authority(
      session_id TEXT NOT NULL REFERENCES auth_sessions(id) ON DELETE CASCADE,
      request_id TEXT NOT NULL, scope TEXT NOT NULL, request_hash BLOB,
      playback_id TEXT, cancelled INTEGER NOT NULL DEFAULT 0,
      PRIMARY KEY(session_id,request_id));",
    )
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct NativeCapability {
    version: u32,
    network_policy: String,
}
fn native_capability<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<NativeCapability>, D::Error> {
    NativeCapability::deserialize(d).map(Some)
}

#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Conversion {
    #[default]
    Auto,
    Audio,
    Video,
    AudioVideo,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Platform {
    Android,
    AndroidTv,
    Desktop,
    Ios,
    Web,
    Tizen,
    Webos,
    Roku,
    Vizio,
    CastReceiver,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Facts {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kind: Option<cast::ClientKind>,
    #[serde(default = "cast::default_platform")]
    platform: Platform,
    #[serde(default)]
    can_play_direct: bool,
    #[serde(default)]
    supports_required_audio_index: bool,
    #[serde(default)]
    max_width: u32,
    #[serde(default)]
    max_height: u32,
    #[serde(default)]
    video_codecs: Vec<String>,
    audio_codecs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    containers: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    video: Vec<cast::VideoFact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hdr_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    eac3_channels: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    text_formats: Vec<String>,
    #[serde(
        default,
        deserialize_with = "native_capability",
        skip_serializing_if = "Option::is_none"
    )]
    native_torrent: Option<NativeCapability>,
}
#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Purpose {
    #[default]
    Playback,
    Download,
}
impl Purpose {
    fn is_playback(&self) -> bool {
        *self == Self::Playback
    }
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Start {
    #[serde(default, skip_serializing_if = "Purpose::is_playback")]
    purpose: Purpose,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    replace_source: Option<viewing::ReplaceSource>,
    #[serde(skip)]
    subtitle_appearance: Option<Value>,
    #[serde(skip)]
    profile_subtitles_off: bool,
    #[serde(skip)]
    foreign_subtitles: bool,
    #[serde(skip)]
    foreign_subtitle_language: Option<String>,
    #[serde(skip)]
    decoder_start: bool,
    #[serde(skip)]
    legacy_android_tv: bool,
    #[serde(default)]
    conversion: Conversion,
    request_id: String,
    stream_id: String,
    client: Facts,
    #[serde(default)]
    position: f64,
    #[serde(default)]
    resume: bool,
    #[serde(default)]
    force_gateway: bool,
    #[serde(default)]
    prepare: bool,
    audio_track: Option<u32>,
    subtitle_track: Option<u32>,
    audio_language: Option<String>,
    preferred_audio_language: Option<String>,
    preferred_subtitle_language: Option<String>,
    #[serde(default)]
    subtitles_off: bool,
}
impl Start {
    fn local_desktop(&self) -> bool {
        self.purpose == Purpose::Playback && matches!(self.client.platform, Platform::Desktop)
    }

    fn android_tv(&self) -> bool {
        self.purpose == Purpose::Playback
            && (self.legacy_android_tv || matches!(self.client.platform, Platform::AndroidTv))
    }

    fn inspected_tv_delivery(&self) -> bool {
        self.android_tv()
            || self.purpose == Purpose::Playback
                && matches!(
                    self.client.platform,
                    Platform::Tizen | Platform::Webos | Platform::Roku | Platform::Vizio
                )
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Direct {
    Never,
    First,
    UnlessInspected,
}
enum Preparation {
    Ready,
    Uninspected(Error),
}
#[derive(Clone)]
struct Proof {
    metadata_proof:Option<crate::engine_v3::origins::MetadataProof>,
    profile_revision:Option<(i64,u64)>,
    media_id: Option<String>,
    live_channel_id: Option<String>,
    lease: ResourceLease,
    producer: String,
    configuration: [u8; 32],
    kind: String,
    exact_vod: Option<crate::app_state::ExactVod>,
}
#[derive(Clone)]
struct Source {
    proof: Proof,
    url: String,
    file_index: Option<u32>,
    info_hash: Option<String>,
    trackers: Vec<String>,
    requires_torrent_gateway: bool,
    headers: BTreeMap<String, String>,
    required_audio_index: Option<u32>,
    media_facts: crate::app_state::StreamMediaFacts,
    live: bool,
    provider_id: Option<i64>,
    identity: [u8; 32],
}
#[derive(Clone)]
struct Remote {
    output: handover::Output,
    client_frame_ack: bool,
    target: Arc<AuthorizedGateway>,
    viewer: String,
    client: Client,
    expires_at: u64,
}
struct NativeState {
    expires_at: u64,
    last_server_time: u64,
    audio_telemetry: buffering::NativeAudioTelemetry,
    grant: Option<NativeGrant>,
    position: f64,
    preferences: viptv_core::native_torrent::NativeTorrentPreferences,
}

#[derive(Clone)]
enum NativeGrant {
    Legacy(viptv_core::native_torrent::NativeTorrentGrant),
    Runtime(viptv_core::torrent_runtime::TorrentRuntimeGrant),
}
impl NativeGrant {
    fn observe_time(&mut self, now: u64) {
        match self {
            Self::Legacy(g) => g.server_time = now,
            Self::Runtime(g) => g.server_time = now,
        }
    }
    fn ready(
        &self,
        id: &str,
        position: f64,
        preferences: &viptv_core::native_torrent::NativeTorrentPreferences,
    ) -> Result<String, viptv_core::CoreError> {
        match self {
            Self::Legacy(g) => {
                viptv_core::native_torrent::native_ready_response(id, position, preferences, g)
            }
            Self::Runtime(g) => {
                viptv_core::torrent_runtime::ready_response(id, position, preferences, g)
            }
        }
    }
    fn renew(
        &mut self,
        now: u64,
        expiry: u64,
        scope: &viptv_core::native_torrent_policy::NativeTorrentScope,
    ) -> Result<(), Error> {
        use viptv_core::native_torrent::NativeTorrentControlOperation::Heartbeat;
        match self {
            Self::Legacy(g) => {
                let mut next = g.clone();
                next.server_time = now;
                next.expires_at = expiry;
                viptv_core::native_torrent_policy::validate_native_transition(
                    g, &next, Heartbeat, scope, scope,
                )
                .map_err(|_| Error::Code("playback_expired"))?;
                *g = next;
            }
            Self::Runtime(g) => {
                let mut next = g.clone();
                next.server_time = now;
                next.expires_at = expiry;
                viptv_core::torrent_runtime::validate_transition(g, &next, Heartbeat)
                    .map_err(|_| Error::Code("playback_expired"))?;
                *g = next;
            }
        }
        Ok(())
    }
}
#[derive(Clone)]
struct GatewayPreparation {
    target: Arc<AuthorizedGateway>,
    client: Client,
}
struct Prepared {
    source: Source,
    request: Start,
    direct: Direct,
    native_candidate: bool,
}
impl Prepared {
    fn plan(&self) -> Value {
        let kind = if self.direct == Direct::First {
            "direct"
        } else if self.native_candidate {
            "native_torrent"
        } else {
            "gateway"
        };
        json!({"kind":kind,"position":self.request.position,"live":self.source.live})
    }
}
struct StateData {
    retained_subtitles: Vec<String>,
    subtitle_sync: Option<subtitle_sync::Binding>,
    native: Option<NativeState>,
    status: &'static str,
    delivery: Option<Value>,
    prepared: Option<Prepared>,
    error: Option<&'static str>,
    failure: Option<Error>,
    touched: Instant,
    local_expires_at: u64,
    viewer_lease: ViewerLease,
    remote: Option<Remote>,
    preparing_gateway: Option<GatewayPreparation>,
}
impl StateData {
    fn touch(&mut self) {
        self.touched = Instant::now();
        self.local_expires_at = util::now() as u64 + self.viewer_lease.window.as_secs();
    }
}
struct Entry {
    live: bool,
    local_desktop: bool,
    caption_style: bool,
    next_episode_button: bool,
    id: String,
    scope: String,
    request_id: String,
    request_hash: [u8; 32],
    request_identity: viptv_core::native_torrent_policy::NativeTorrentRequestIdentity,
    lease: ResourceLease,
    proof: Proof,
    stream_id: String,
    identity: [u8; 32],
    cancelled: AtomicBool,
    cancel_signal: tokio::sync::Notify,
    subtitle_sync_gate: tokio::sync::Mutex<()>,
    output: handover::Output,
    cast_token: Option<String>,
    cast_hls_fmp4: bool,
    requested_position: f64,
    state: Mutex<StateData>,
    permit: Mutex<Option<tokio::sync::OwnedSemaphorePermit>>,
}
pub(crate) struct Registry {
    entries: Mutex<HashMap<String, Arc<Entry>>>,
    request_gate: Mutex<()>,
    negotiated: Mutex<HashSet<(String, String)>>,
    runtime_negotiated: Mutex<HashSet<(String, String)>>,
    casts: Mutex<HashMap<[u8; 32], String>>,
    #[cfg(test)]
    sweeps: Arc<tokio::sync::Mutex<()>>,
}
impl Registry {
    #[cfg(test)]
    pub(super) async fn pause_sweeps(&self) -> tokio::sync::OwnedMutexGuard<()> {
        self.sweeps.clone().lock_owned().await
    }
    #[cfg(test)]
    pub(super) fn frame_authority_facts(&self, id: &str) -> (Instant, u64, bool) {
        let entries = self.entries.lock().unwrap();
        let state = entries[id].state.lock().unwrap();
        let remote = state.remote.as_ref().unwrap();
        (state.touched, remote.expires_at, remote.client_frame_ack)
    }
    #[cfg(test)]
    pub(super) fn lapse_lease(&self, id: &str) {
        let entries = self.entries.lock().unwrap();
        entries[id].state.lock().unwrap().touched =
            Instant::now().checked_sub(LEASE + Duration::from_secs(1)).unwrap();
    }
    #[cfg(test)]
    pub(super) async fn swept(&self, id: &str) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while self.prepared_state(id).map(|(status, _)| status) != Some("expired") {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the sweeper ends the playback");
    }
    #[cfg(test)]
    pub(super) fn prepared_state(&self, id: &str) -> Option<(&'static str, bool)> {
        let entries = self.entries.lock().unwrap();
        let entry = entries.get(id)?;
        let state = entry.state.lock().unwrap();
        Some((state.status, state.prepared.is_some()))
    }
    pub(crate) fn new(db: Arc<Mutex<Connection>>) -> Arc<Self> {
        let registry = Arc::new(Self {
            entries: Mutex::new(HashMap::new()),
            request_gate: Mutex::new(()),
            negotiated: Mutex::new(HashSet::new()),
            runtime_negotiated: Mutex::new(HashSet::new()),
            casts: Mutex::new(HashMap::new()),
            #[cfg(test)]
            sweeps: Arc::default(),
        });
        let weak = Arc::downgrade(&registry);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let Some(registry) = weak.upgrade() else {
                    break;
                };
                #[cfg(test)]
                let _sweep = registry.sweeps.clone().lock_owned().await;
                let facts = registry
                    .entries
                    .lock()
                    .unwrap()
                    .values()
                    .map(|entry| {
                        let state = entry.state.lock().unwrap();
                        (
                            entry.id.clone(),
                            entry.lease.clone(),
                            entry.proof.clone(),
                            expired(&state),
                            state.status,
                            state.remote.as_ref().map(|remote| {
                                (
                                    remote.target.gateway.id.clone(),
                                    remote.target.gateway.revision,
                                )
                            }),
                        )
                    })
                    .collect::<Vec<_>>();
                let database = db.clone();
                let failed_checks = facts
                    .iter()
                    .filter(|(_, _, _, _, status, _)| holds_lease(status))
                    .map(|(id, ..)| (id.clone(), Error::Code("authorization_expired")))
                    .collect::<Vec<_>>();
                let stale = tokio::task::spawn_blocking(move || {
                    let database = database.lock();
                    facts
                        .into_iter()
                        .filter_map(|(id, lease, proof, expired, status, remote)| {
                            if !holds_lease(status) {
                                return None;
                            }
                            if expired {
                                return Some((id, Error::Code("playback_expired")));
                            }
                            let Ok(db) = database.as_ref() else {
                                return Some((id, Error::Code("gateway_storage_unavailable")));
                            };
                            if let Err(error) = lease.validate(db) {
                                return Some((id, Error::from(error)));
                            }
                            if let Err(error) = validate_source(db, &proof) {
                                return Some((id, error));
                            }
                            if remote.is_some_and(|(gateway, revision)| {
                                !gateway_current(db, &lease, &gateway, revision)
                            }) {
                                return Some((id, Error::Code("gateway_not_found")));
                            }
                            None
                        })
                        .collect::<Vec<_>>()
                })
                .await
                .unwrap_or(failed_checks);
                let mut releases = Vec::new();
                let mut preparations = Vec::new();
                for (id, reason) in stale {
                    if let Some(entry) = registry.entries.lock().unwrap().get(&id).cloned() {
                        if let Some(remote) = end(&entry, "expired", Some(reason)) {
                            releases.push(remote);
                        }
                        preparations.push(entry);
                    }
                }
                for entry in preparations {
                    cancel_gateway_preparation(&entry).await;
                }
                registry.entries.lock().unwrap().retain(|_, entry| {
                    let state = entry.state.lock().unwrap();
                    holds_lease(state.status) || state.touched.elapsed() < Duration::from_secs(300)
                });
                cast::forget_stale(&registry);
                drop(registry);
                stream::iter(releases)
                    .for_each_concurrent(4, |remote| async move {
                        release_remote(&remote).await;
                    })
                    .await;
            }
        });
        registry
    }
    fn snapshot(&self, id: &str, lease: &ResourceLease) -> Result<Arc<Entry>, Error> {
        self.entries
            .lock()
            .unwrap()
            .get(id)
            .filter(|entry| {
                entry.scope == App::scoped_key(&lease.principal)
                    && entry.lease.session_id == lease.session_id
            })
            .cloned()
            .ok_or(Error::Code("playback_not_found"))
    }
    fn affinity(&self, account: i64, identity: [u8; 32]) -> Option<(String, i64)> {
        self.entries.lock().unwrap().values().find_map(|entry| {
            if entry.identity != identity || entry.lease.principal.account_id() != Some(account) {
                return None;
            }
            let state = entry.state.lock().unwrap();
            if state.status != "ready" || expired(&state) {
                return None;
            }
            state.remote.as_ref().map(|remote| {
                (
                    remote.target.gateway.id.clone(),
                    remote.target.gateway.revision,
                )
            })
        })
    }
}
fn account(lease: &ResourceLease) -> i64 {
    lease.principal.account_id().expect("authenticated account")
}
fn failure_code(error: Error) -> &'static str {
    failure_code_ref(&error)
}
fn failure_code_ref(error: &Error) -> &'static str {
    match error {
        Error::Code(code) => code,
        Error::Auth(error) => error.api_error_code().unwrap_or("authorization_expired"),
    }
}
fn gateway_current(db: &Connection, lease: &ResourceLease, id: &str, revision: i64) -> bool {
    registry::list(db, account(lease)).is_ok_and(|gateways| {
        gateways
            .iter()
            .any(|gateway| gateway.id == id && gateway.revision == revision && gateway.enabled)
    })
}
fn validate_source(db: &Connection, proof: &Proof) -> Result<(), Error> {
    proof.lease.validate(db)?;
    let profile_revision_changed = proof.profile_revision.is_some_and(|(profile, expected)| {
        db.query_row(
            "SELECT revision FROM engine_profile_configuration WHERE profile_id=?1",
            [profile],
            |r| r.get::<_, u64>(0),
        )
        .optional()
        .ok()
        .flatten()
        .unwrap_or(0)
            != expected
    });
    if let Some(metadata)=&proof.metadata_proof {metadata.validate(db,&proof.lease)?;}
    else if let Some(media) = proof.media_id.as_deref().or_else(|| proof.exact_vod.as_ref().map(|exact| exact.title.as_str())) {
        crate::kids::require_item(db, &proof.lease.principal, &proof.kind, media)?;
    }
    let Some((kind, id)) = proof.producer.split_once(':') else {
        return Err(Error::Code("source_not_found"));
    };
    let id = id
        .parse::<i64>()
        .map_err(|_| Error::Code("source_not_found"))?;
    let allowed:bool=match kind {
        "iptv"=>db.query_row("SELECT EXISTS(SELECT 1 FROM providers p JOIN provider_ownership o ON o.provider_id=p.id WHERE p.id=?1 AND o.account_id=?2 AND p.enabled=1 AND ((?3='live' AND p.enable_live=1) OR (?3='movie' AND p.enable_movies=1) OR (?3='series' AND p.enable_series=1)))",params![id,account(&proof.lease),proof.kind],|row|row.get(0)),
        "m3u"=>Ok(proof.kind=="live" && crate::engine_v3::live::available_m3u(db,&proof.lease,id)),
        "xtream"=>Ok(proof.kind=="live" && crate::engine_v3::live::available_xtream(db,&proof.lease,id)),
        "vsources"=>Ok(crate::engine_v3::source_integrations::available_db(db,&proof.lease,id)),
        "addon"=>db.query_row("SELECT EXISTS(SELECT 1 FROM addons WHERE id=?1 AND account_id=?2 AND enabled=1)",params![id,account(&proof.lease)],|row|row.get(0)),
        _=>return Err(Error::Code("source_not_found")),
    }.map_err(|_|Error::Code("provider_storage_unavailable"))?;
    if !allowed {
        return Err(Error::Code(if profile_revision_changed {
            "source_configuration_changed"
        } else {
            "source_not_found"
        }));
    }
    if let Some((profile, _)) = proof.profile_revision {
        if profile_revision_changed && matches!(kind, "addon" | "vsources" | "m3u" | "xtream") {
            let still_assigned = db
                .query_row(
                    "SELECT value FROM engine_profile_configuration WHERE profile_id=?1",
                    [profile],
                    |r| r.get::<_, String>(0),
                )
                .optional()
                .map_err(|_| Error::Code("provider_storage_unavailable"))?
                .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                .and_then(|cfg| cfg["assignments"].as_array().cloned())
                .is_none_or(|assignments| {
                    assignments.iter().any(|entry| {
                        entry["connection_id"].as_str() == Some(proof.producer.as_str())
                            && entry["enabled"].as_bool() != Some(false)
                    })
                });
            if !still_assigned {
                return Err(Error::Code("source_configuration_changed"));
            }
        }
    }
    if let Some(channel) = &proof.live_channel_id {
        let exists: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM provider_live WHERE id=?1 AND provider_id=?2)",
                params![channel, id],
                |row| row.get(0),
            )
            .map_err(|_| Error::Code("provider_storage_unavailable"))?;
        if kind != "iptv" || proof.kind != "live" || !exists {
            return Err(Error::Code("source_not_found"));
        }
    }
    if crate::sources::source_configuration(db, &proof.producer)? != Some(proof.configuration) {
        return Err(Error::Code("source_configuration_changed"));
    }
    Ok(())
}
async fn source(app: &App, lease: &ResourceLease, id: String) -> Result<Source, Error> {
    let app = app.clone().with_lease(lease.clone());
    tokio::task::spawn_blocking(move || {
        app.check_resource(&app.identity(), "stream", &id)?;
        let source_lease = app
            .resource_lease("stream", &id)
            .ok_or(Error::Code("source_not_found"))?;
        let (
            proof,
            url,
            file_index,
            info_hash,
            trackers,
            requires_torrent_gateway,
            headers,
            required_audio_index,
            media_facts,
            live,
            provider_id,
        ) = {
            let streams = app.streams.lock().unwrap();
            let entry = streams
                .get(&id)
                .filter(|entry| entry.created.elapsed() < crate::app_state::STREAM_GRANT_WINDOW)
                .ok_or(Error::Code("source_not_found"))?;
            (
                Proof {
                    metadata_proof:entry.metadata_proof.clone(),
                    profile_revision:entry.profile_revision,
                    media_id: entry.media_id.clone(),
                    live_channel_id: entry.live_channel_id.clone(),
                    lease: source_lease,
                    producer: entry.producer.clone(),
                    configuration: entry.configuration.ok_or(Error::Code("source_not_found"))?,
                    kind: entry.kind.clone(),
                    exact_vod: entry.exact_vod.clone(),
                },
                entry.url.clone(),
                entry.file_index,
                entry.info_hash.clone(),
                entry.discovery_trackers.clone(),
                entry.requires_torrent_gateway,
                entry
                    .headers
                    .iter()
                    .map(|(k, v)| (k.to_ascii_lowercase(), v.clone()))
                    .collect::<BTreeMap<_, _>>(),
                entry.required_audio_index,
                entry.media_facts.clone(),
                entry.live,
                entry.provider_id,
            )
        };
        let db = app.db.lock().unwrap();
        app.require_media(&db)?;
        validate_source(&db, &proof)?;
        if headers
            .keys()
            .any(|key| key == "x-viptv-egress-proxy" || key == "x-playback-egress-proxy")
        {
            return Err(Error::Code("source_route_migration_required"));
        }
        let identity = Sha256::digest(
            json!([
                account(&proof.lease),
                url,
                headers,
                required_audio_index,
                live,
                file_index,
                info_hash,
                trackers,
                proof
                    .exact_vod
                    .as_ref()
                    .map(|v| (&v.title, &v.series, v.season, v.episode))
            ])
            .to_string()
            .as_bytes(),
        )
        .into();
        Ok(Source {
            proof,
            url,
            file_index,
            info_hash,
            trackers,
            requires_torrent_gateway,
            headers,
            required_audio_index,
            media_facts,
            live,
            provider_id,
            identity,
        })
    })
    .await
    .map_err(|_| Error::Code("provider_storage_unavailable"))?
}
fn timing_release(
    app: &App,
    entry: &Entry,
    source: &Source,
    observed_input: Option<(&str, &BTreeMap<String, String>)>,
) -> Option<String> {
    if entry.live
        || entry.cast_token.is_some()
        || (source.requires_torrent_gateway
            && (source.file_index.is_none() || source.info_hash.is_none()))
    {
        return None;
    }
    let redirected = observed_input
        .filter(|(url, headers)| *url != source.url || *headers != &source.headers);
    if is_addon_resolver_url(&source.url) && !redirected.is_some_and(|(url, _)| url != source.url) {
        return None;
    }
    let scope = &entry.lease.principal;
    let key = app.secret_vault.as_ref()?.derived_key("playback-timing-release-v1");
    let evidence = serde_json::to_vec(&(
        scope.account_id()?,
        scope.profile_id()?,
        &source.proof.producer,
        source.proof.configuration,
        &source.proof.kind,
        &source.proof.media_id,
        source.identity,
        redirected,
    )).ok()?;
    Some(ring::hmac::sign(&key, &evidence).as_ref().iter().map(|byte| format!("{byte:02x}")).collect())
}

fn response(entry: &Entry) -> Value {
    response_with(entry, None).0
}
fn response_with(
    entry: &Entry,
    stats: Option<&buffering::BufferingStats>,
) -> (Value, Option<buffering::NativeAudioCodec>) {
    let (value, audio_codec) = lease_body(entry, stats);
    let value = if value["status"].as_str().is_some_and(holds_lease) {
        cast::admission(entry, value)
    } else {
        value
    };
    (value, audio_codec)
}
fn lease_body(
    entry: &Entry,
    stats: Option<&buffering::BufferingStats>,
) -> (Value, Option<buffering::NativeAudioCodec>) {
    let mut state = entry.state.lock().unwrap();
    if state.status == "ready" {
        if let Some(native) = state.native.as_mut() {
            let now = util::now() as u64;
            if let Some(grant) = native
                .grant
                .as_mut()
                .filter(|_| now >= native.last_server_time)
            {
                grant.observe_time(now);
                native.last_server_time = now;
                if let Ok(body) = grant.ready(&entry.id, native.position, &native.preferences) {
                    if let Ok(value) = serde_json::from_str::<Value>(&body) {
                        return (value, stats.and_then(|stats| native.audio_telemetry.record(stats)));
                    }
                }
            }
            state.status = "expired";
            state.error = Some("playback_expired");
            state.delivery = None;
            state.retained_subtitles.clear();
            state.subtitle_sync = None;
            state.native.as_mut().unwrap().grant = None;
            entry.cancelled.store(true, Ordering::Release);
        }
    }
    let stats = stats.unwrap_or(&buffering::BufferingStats::EMPTY);
    let decoder_stats = if state.native.is_none() { stats } else { &buffering::BufferingStats::EMPTY };
    let error = state.error.map(crate::account_api::description);
    let local_expiry = state.local_expires_at;
    let expires_at = if holds_lease(state.status) {
        state.native.as_ref().map_or_else(
            || {
                state
                    .remote
                    .as_ref()
                    .map_or(local_expiry, |remote| remote.expires_at.min(local_expiry))
            },
            |native| native.expires_at,
        )
    } else {
        util::now() as u64
    };
    tracing::info!(session_tag = %super::diagnostics::tag(&entry.id), status = state.status, expires_at, error_code = state.error.unwrap_or("none"), gateway_session_tag = %state.remote.as_ref().map(|remote| super::diagnostics::tag(&remote.viewer)).unwrap_or_default(), rebuffer_count = stats.rebuffer_count, rebuffer_ms = stats.rebuffer_ms, buffered_ahead_seconds = stats.buffered_ahead_seconds, throughput_kbps = stats.throughput_kbps, source_bitrate_kbps = stats.source_bitrate_kbps, video_decoder = decoder_stats.video_decoder.as_deref(), audio_decoder = decoder_stats.audio_decoder.as_deref(), subtitle_renderer = stats.subtitle_renderer, subtitle_failure = decoder_stats.subtitle_failure.as_deref(), dropped_frames = stats.dropped_frames, "Playback lease state");
    let renew_after = state.viewer_lease.renew_after;
    let mut value = json!({"id":entry.id,"status":state.status,"delivery":state.delivery,"live":entry.live,"error_code":state.error,"error":error,"expires_at":expires_at,"renew_after_seconds":renew_after});
    if entry.cast_token.is_some()
        && value["delivery"]["kind"] == "gateway"
        && value["delivery"]["format"] == "hls"
    {
        let segment_format = cast::hls_segment_format(entry, &value);
        value["delivery"]["hls_segment_format"] = json!(segment_format);
    }
    if let Some(prepared) = state.prepared.as_ref() { value["plan"] = prepared.plan(); }
    if state.native.is_none() { value["actions"] = viewing::actions(entry,&state); }
    (value, None)
}
fn holds_lease(status: &str) -> bool {
    matches!(status, "prepared" | "starting" | "ready")
}
fn expired(state: &StateData) -> bool {
    state.touched.elapsed() >= state.viewer_lease.window
        || state
            .native
            .as_ref()
            .is_some_and(|native| native.expires_at <= util::now() as u64)
        || state
            .remote
            .as_ref()
            .is_some_and(|remote| remote.expires_at <= util::now() as u64)
}
fn terminate(entry: &Entry, status: &'static str, error: Option<&'static str>) -> Option<Remote> {
    end(entry, status, error.map(Error::Code))
}
fn end(entry: &Entry, status: &'static str, failure: Option<Error>) -> Option<Remote> {
    let error = failure.as_ref().map(failure_code_ref);
    entry.cancelled.store(true, Ordering::Release);
    entry.cancel_signal.notify_one();
    entry.permit.lock().unwrap().take();
    let mut state = entry.state.lock().unwrap();
    if !holds_lease(state.status) {
        return None;
    }
    tracing::warn!(session_tag = %super::diagnostics::tag(&entry.id), previous_status = state.status, terminal_status = status, error_code = error.unwrap_or("none"), "Playback session terminated");
    state.status = status;
    state.error = error;
    state.failure = failure;
    state.delivery = None;
    state.prepared = None;
    state.retained_subtitles.clear();
            state.subtitle_sync = None;
    if let Some(native) = state.native.as_mut() {
        native.grant = None;
    }
    state.touch();
    state.remote.take()
}
async fn release_remote(remote: &Remote) {
    if protocol::identifier(&remote.viewer) {
        let _ = remote
            .client
            .request(
                &remote.target.gateway.endpoint,
                remote.target.key.expose(),
                reqwest::Method::DELETE,
                &format!("v1/sessions/{}", remote.viewer),
                None,
                None,
                Duration::from_secs(5),
            )
            .await;
    }
    remote.output.released();
}
/// The reason a viewer the gateway refuses to renew has already ended, read from the session the
/// gateway keeps for it. `None` when the session is still live, so a transient renewal failure
/// never terminates playback.
async fn ended_session_reason(
    app: &App,
    target: &AuthorizedGateway,
    viewer: &str,
) -> Option<&'static str> {
    let value = app
        .gateway_client
        .request(
            &target.gateway.endpoint,
            target.key.expose(),
            reqwest::Method::GET,
            &format!("v1/sessions/{viewer}"),
            None,
            None,
            Duration::from_secs(5),
        )
        .await
        .ok()?;
    let session = protocol::Session::parse(value).ok()?;
    if session.id != viewer || session.live() {
        return None;
    }
    Some(session.failure())
}
async fn cancel_gateway_preparation(entry: &Arc<Entry>) {
    let target = entry.state.lock().unwrap().preparing_gateway.take();
    if let Some(preparation) = target {
        let target = preparation.target;
        let body = json!({"namespace":target.gateway.namespace});
        let _ = preparation
            .client
            .request(
                &target.gateway.endpoint,
                target.key.expose(),
                reqwest::Method::DELETE,
                &format!("v1/preparations/{}", entry.id),
                Some(&body),
                None,
                Duration::from_secs(1),
            )
            .await;
    }
}
struct Cleanup(Option<Remote>);

async fn control_body(
    request: axum::extract::Request,
    limit: usize,
) -> Result<axum::body::Bytes, Error> {
    if request.uri().query().is_some() || request.uri().path().contains('%') {
        return Err(Error::Code("invalid_playback_request"));
    }
    if request
        .headers()
        .get_all("content-encoding")
        .iter()
        .any(|v| v != "identity")
    {
        return Err(Error::Code("invalid_playback_request"));
    }
    tokio::time::timeout(
        Duration::from_secs(10),
        axum::body::to_bytes(request.into_body(), limit),
    )
    .await
    .map_err(|_| Error::Code("invalid_playback_request"))?
    .map_err(|_| Error::Code("invalid_playback_request"))
}
fn native_scope(
    lease: &ResourceLease,
) -> Result<viptv_core::native_torrent_policy::NativeTorrentScope, Error> {
    Ok(viptv_core::native_torrent_policy::NativeTorrentScope {
        scope_key: App::scoped_key(&lease.principal),
        session_id: lease
            .session_id
            .clone()
            .ok_or(Error::Code("playback_expired"))?,
    })
}
fn core_request(request: &Start) -> Result<viptv_core::dto::PlaybackV2Request, Error> {
    fn camel(value: Value) -> Value {
        match value {
            Value::Object(values) => Value::Object(
                values
                    .into_iter()
                    .map(|(key, value)| {
                        let mut name = String::new();
                        let mut upper = false;
                        for character in key.chars() {
                            if character == '_' {
                                upper = true;
                            } else if upper {
                                name.push(character.to_ascii_uppercase());
                                upper = false;
                            } else {
                                name.push(character);
                            }
                        }
                        (name, camel(value))
                    })
                    .collect(),
            ),
            Value::Array(values) => Value::Array(values.into_iter().map(camel).collect()),
            value => value,
        }
    }
    serde_json::to_value(request)
        .and_then(|mut v| {
            if let Some(fields) = v.as_object_mut() { fields.remove("resume"); fields.remove("replace_source"); fields.remove("prepare"); fields.remove("purpose"); }
            if let Some(fields) = v["client"].as_object_mut() {
                fields.remove("supports_required_audio_index");
                cast::core_facts(fields);
            }
            serde_json::from_value(camel(v))
        })
        .map_err(|_| Error::Code("invalid_playback_request"))
}
fn previous_request(
    app: &App,
    lease: &ResourceLease,
    scope: &str,
    request_id: &str,
    hash: &[u8; 32],
    incoming: &viptv_core::native_torrent_policy::NativeTorrentRequestIdentity,
) -> Result<Option<Arc<Entry>>, Error> {
    let _gate = app.gateway_playbacks.request_gate.lock().unwrap();
    previous_request_locked(app, lease, scope, request_id, hash, incoming)
}
fn previous_request_locked(
    app: &App,
    lease: &ResourceLease,
    scope: &str,
    request_id: &str,
    hash: &[u8; 32],
    incoming: &viptv_core::native_torrent_policy::NativeTorrentRequestIdentity,
) -> Result<Option<Arc<Entry>>, Error> {
    use rusqlite::OptionalExtension;
    let session = lease
        .session_id
        .as_ref()
        .ok_or(Error::Code("playback_expired"))?;
    let db = app.db.lock().unwrap();
    lease.validate(&db)?;
    let record = db.query_row("SELECT scope,request_hash,playback_id,cancelled FROM playback_request_authority WHERE session_id=?1 AND request_id=?2",
        params![session,request_id], |r| Ok((r.get::<_,String>(0)?,r.get::<_,Option<Vec<u8>>>(1)?,r.get::<_,Option<String>>(2)?,r.get::<_,bool>(3)?)))
        .optional().map_err(|_| Error::Code("provider_storage_unavailable"))?;
    drop(db);
    let Some((previous_scope, previous_hash, playback_id, cancelled)) = record else {
        return Ok(None);
    };
    if cancelled {
        return Err(Error::Code("playback_expired"));
    }
    if previous_scope != scope || previous_hash.as_deref() != Some(hash.as_slice()) {
        return Err(Error::Code("playback_conflict"));
    }
    let entry = playback_id.and_then(|id| {
        app.gateway_playbacks
            .entries
            .lock()
            .unwrap()
            .get(&id)
            .cloned()
    });
    if let Some(entry) = &entry {
        if viptv_core::native_torrent_policy::native_request_transition(
            Some(&entry.request_identity),
            incoming,
            false,
        ) != viptv_core::native_torrent_policy::NativeTorrentRequestDecision::Idempotent
        {
            return Err(Error::Code("playback_conflict"));
        }
    }
    entry.map(Some).ok_or(Error::Code("playback_expired"))
}
fn magnet_hash(source: &Source) -> Option<String> {
    let url = url::Url::parse(&source.url).ok()?;
    if url.scheme() != "magnet" {
        return None;
    }
    let mut hashes = url
        .query_pairs()
        .filter(|(k, _)| k == "xt")
        .map(|(_, v)| v.into_owned());
    let hash = hashes
        .next()?
        .strip_prefix("urn:btih:")?
        .to_ascii_lowercase();
    (hashes.next().is_none() && viptv_core::native_torrent_policy::canonical_v1_hash(&hash))
        .then_some(hash)
}
fn native_candidate(app: &App, lease: &ResourceLease, source: &Source, request: &Start) -> bool {
    let Ok(request) = core_request(request) else {
        return false;
    };
    let Ok(scope) = native_scope(lease) else {
        return false;
    };
    let runtime = request
        .client
        .native_torrent
        .as_ref()
        .is_some_and(|cap| cap.version == 2);
    let negotiated = if runtime {
        &app.gateway_playbacks.runtime_negotiated
    } else {
        &app.gateway_playbacks.negotiated
    }
    .lock()
    .unwrap()
    .contains(&(scope.scope_key.clone(), scope.session_id.clone()));
    negotiated
        && request.client.native_torrent.is_some()
        && (if runtime {
            viptv_core::torrent_runtime::request_eligible(&request)
        } else {
            matches!(
                request.client.platform,
                viptv_core::dto::PlaybackPlatform::Android
                    | viptv_core::dto::PlaybackPlatform::AndroidTv
            ) && request
                .client
                .native_torrent
                .as_ref()
                .is_some_and(|cap| cap.version == 1)
                && viptv_core::native_torrent_policy::native_request_eligible(&request)
        })
        && !source.live
        && source.provider_id.is_none()
        && source.proof.exact_vod.is_some()
        && (runtime || source.file_index.is_some())
        && source.requires_torrent_gateway
        && (magnet_hash(source).is_some()
            || url::Url::parse(&source.url).is_ok_and(|u| {
                matches!(u.scheme(), "http" | "https")
                    && u.path().to_ascii_lowercase().ends_with(".torrent")
            }))
}
async fn prepare_native(
    app: &App,
    entry: &Entry,
    source: &Source,
    request: &Start,
) -> Result<(), Error> {
    if request
        .client
        .native_torrent
        .as_ref()
        .is_some_and(|cap| cap.version == 2)
    {
        return prepare_runtime(app, entry, source).await;
    }
    use base64::Engine;
    use viptv_core::{native_torrent::*, native_torrent_policy::*};
    let index = source
        .file_index
        .ok_or(Error::Code("source_format_unsupported"))?;
    let (hash, input, size) = if let Some(hash) = magnet_hash(source) {
        let uri = format!("magnet:?xt=urn:btih:{hash}");
        (
            hash,
            NativeTorrentInput {
                kind: "magnet".into(),
                value: uri,
            },
            None,
        )
    } else {
        let bytes = super::native_fetch::fetch(&source.url, &source.headers).await?;
        let metadata = torrent_policy::metainfo::vet_native_metainfo(&bytes)
            .map_err(|_| Error::Code("native_metainfo_invalid"))?;
        metadata
            .verify_selection(source.info_hash.as_deref(), index, None)
            .map_err(|_| Error::Code("source_not_found"))?;
        let size = metadata.file_sizes()[index as usize];
        (
            metadata.info_hash_hex(),
            NativeTorrentInput {
                kind: "metainfo".into(),
                value: base64::engine::general_purpose::STANDARD.encode(metadata.canonical_bytes()),
            },
            Some(size),
        )
    };
    validate_entry(app, entry).await?;
    let request_core = core_request(request)?;
    let scope = native_scope(&entry.lease)?;
    let source_scope = native_scope(&source.proof.lease)?;
    let facts = NativeTorrentAdmissionFacts {
        caller_scope: &scope,
        source_scope: &source_scope,
        request_scope: &scope,
        request: &request_core,
        backend_policy_enabled: true,
        qualified: true,
        negotiated: app
            .gateway_playbacks
            .negotiated
            .lock()
            .unwrap()
            .contains(&(scope.scope_key.clone(), scope.session_id.clone())),
        resource_authorized: true,
        source_proof_current: true,
        exact_vod: source.proof.exact_vod.is_some(),
        info_hash: Some(&hash),
        file_index: Some(index),
    };
    if native_admission(&facts) != NativeTorrentAdmissionDecision::Native {
        return Err(Error::Code("source_not_found"));
    }
    let db = app.db.lock().unwrap();
    entry.lease.validate(&db)?;
    validate_source(&db, &entry.proof)?;
    let mut state = entry.state.lock().unwrap();
    if entry.cancelled.load(Ordering::Acquire) || expired(&state) {
        return Err(Error::Code("playback_expired"));
    }
    let native = state
        .native
        .as_mut()
        .ok_or(Error::Code("playback_expired"))?;
    let grant = NativeTorrentGrant {
        version: 1,
        network_policy: "public_dht_tcp_v1".into(),
        id: uuid::Uuid::new_v4().to_string(),
        server_time: util::now() as u64,
        expires_at: native.expires_at,
        info_hash: hash,
        file_index: index,
        input,
        expected_file_size: size,
    };
    native_ready_response(&entry.id, native.position, &native.preferences, &grant)
        .map_err(|_| Error::Code("native_metainfo_invalid"))?;
    native.last_server_time = grant.server_time;
    native.grant = Some(NativeGrant::Legacy(grant));
    state.status = "ready";
    Ok(())
}

struct RuntimeInput {
    info_hash: String,
    input: viptv_core::native_torrent::NativeTorrentInput,
    expected_file_size: Option<u64>,
    trackers: Vec<String>,
}
impl RuntimeInput {
    fn grant(self, file_index: Option<u32>, issued_at: u64, expires_at: u64) -> viptv_core::torrent_runtime::TorrentRuntimeGrant {
        viptv_core::torrent_runtime::TorrentRuntimeGrant {
            id: uuid::Uuid::new_v4().to_string(),
            server_time: issued_at,
            expires_at,
            info_hash: self.info_hash,
            file_index,
            archive_index: None,
            input: self.input,
            trackers: self.trackers,
            expected_file_size: self.expected_file_size,
        }
    }
}
fn runtime_scope_current(app: &App, caller: &ResourceLease, source: &Source) -> Result<(), Error> {
    let caller = native_scope(caller)?;
    let source_scope = native_scope(&source.proof.lease)?;
    if !viptv_core::native_torrent_policy::same_native_scope(&caller, &source_scope)
        || !app
            .gateway_playbacks
            .runtime_negotiated
            .lock()
            .unwrap()
            .contains(&(caller.scope_key, caller.session_id))
    {
        return Err(Error::Code("source_not_found"));
    }
    Ok(())
}
async fn runtime_input(source: &Source) -> Result<RuntimeInput, Error> {
    use base64::Engine;
    use viptv_core::native_torrent::NativeTorrentInput;
    let mut trackers = source.trackers.clone();
    let (hash, input, size) = if let Some(hash) = magnet_hash(source) {
        let input = NativeTorrentInput {
            kind: "magnet".into(),
            value: format!("magnet:?xt=urn:btih:{hash}"),
        };
        (hash, input, None)
    } else {
        let bytes = super::native_fetch::fetch(&source.url, &source.headers).await?;
        let metadata = torrent_policy::metainfo::vet_native_metainfo(&bytes)
            .map_err(|_| Error::Code("native_metainfo_invalid"))?;
        if source
            .info_hash
            .as_ref()
            .is_some_and(|hash| metadata.info_hash_hex() != *hash)
        {
            return Err(Error::Code("source_not_found"));
        }
        let size = source
            .file_index
            .map(|index| {
                metadata
                    .file_sizes()
                    .get(index as usize)
                    .copied()
                    .ok_or(Error::Code("source_not_found"))
            })
            .transpose()?;
        for tracker in metadata.trackers() {
            if !trackers.contains(tracker) {
                trackers.push(tracker.clone())
            }
        }
        let input = NativeTorrentInput {
            kind: "metainfo".into(),
            value: base64::engine::general_purpose::STANDARD.encode(metadata.canonical_bytes()),
        };
        (metadata.info_hash_hex(), input, size)
    };
    Ok(RuntimeInput { info_hash: hash, input, expected_file_size: size, trackers })
}
async fn prepare_runtime(app: &App, entry: &Entry, source: &Source) -> Result<(), Error> {
    let runtime = runtime_input(source).await?;
    validate_entry(app, entry).await?;
    runtime_scope_current(app, &entry.lease, source)?;
    let db = app.db.lock().unwrap();
    entry.lease.validate(&db)?;
    validate_source(&db, &entry.proof)?;
    let mut state = entry.state.lock().unwrap();
    if entry.cancelled.load(Ordering::Acquire) || expired(&state) {
        return Err(Error::Code("playback_expired"));
    }
    let native = state
        .native
        .as_mut()
        .ok_or(Error::Code("playback_expired"))?;
    let grant = runtime.grant(source.file_index, util::now() as u64, native.expires_at);
    viptv_core::torrent_runtime::ready_response(
        &entry.id,
        native.position,
        &native.preferences,
        &grant,
    )
    .map_err(|_| Error::Code("native_metainfo_invalid"))?;
    native.last_server_time = grant.server_time;
    native.grant = Some(NativeGrant::Runtime(grant));
    state.status = "ready";
    Ok(())
}

pub(crate) async fn cancel_request(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(request_id): Path<String>,
    request: axum::extract::Request,
) -> Result<Json<Value>, Error> {
    control_body(request, 0).await?;
    if !protocol::identifier(&request_id) {
        return Err(Error::Code("invalid_playback_request"));
    }
    let (remote, entry) = {
        let _gate = app.gateway_playbacks.request_gate.lock().unwrap();
        let db = app.db.lock().unwrap();
        lease.validate(&db)?;
        let session = lease
            .session_id
            .as_ref()
            .ok_or(Error::Code("playback_expired"))?;
        let scope = App::scoped_key(&lease.principal);
        db.execute("INSERT INTO playback_request_authority(session_id,request_id,scope,cancelled) VALUES(?1,?2,?3,1) ON CONFLICT(session_id,request_id) DO UPDATE SET cancelled=1 WHERE playback_request_authority.scope=excluded.scope",params![session,request_id,scope])
            .map_err(|_| Error::Code("provider_storage_unavailable"))?;
        let entry = app
            .gateway_playbacks
            .entries
            .lock()
            .unwrap()
            .values()
            .find(|entry| {
                entry.scope == scope
                    && entry.lease.session_id == lease.session_id
                    && entry.request_id == request_id
            })
            .cloned();
        let remote = entry
            .as_ref()
            .and_then(|entry| terminate(entry, "released", None));
        (remote, entry)
    };
    if let Some(remote) = remote {
        release_remote(&remote).await;
    }
    if let Some(entry) = entry {
        cancel_gateway_preparation(&entry).await;
    }
    Ok(Json(json!({"ok":true})))
}
impl Drop for Cleanup {
    fn drop(&mut self) {
        if let Some(remote) = self.0.take() {
            tokio::spawn(async move {
                release_remote(&remote).await;
            });
        }
    }
}

async fn choose(
    app: App,
    lease: ResourceLease,
    identity: [u8; 32],
    requires_torrent: bool,
    client_frame_ack: bool,
) -> Result<(Arc<AuthorizedGateway>, ViewerLease), Error> {
    let actor = account(&lease);
    let vault = app
        .secret_vault
        .clone()
        .ok_or(Error::Code("gateway_required"))?;
    let database = app.db.clone();
    let lease = lease.clone();
    let candidates = tokio::task::spawn_blocking(move || {
        let db = database.lock().unwrap();
        lease.validate(&db)?;
        let candidates = registry::list(&db, actor)?
            .into_iter()
            .filter(|gateway| gateway.enabled)
            .map(|gateway| registry::authorized(&db, &vault, actor, &gateway.id).map(Arc::new))
            .collect::<Vec<_>>();
        Ok::<_, Error>(candidates)
    })
    .await
    .map_err(|_| Error::Code("gateway_storage_unavailable"))??;
    if candidates.is_empty() {
        return Err(Error::Code("gateway_required"));
    }
    let mut affinity_error = None;
    if let Some((id, revision)) = app.gateway_playbacks.affinity(actor, identity) {
        if let Some(target) = candidates
            .iter()
            .filter_map(|candidate| candidate.as_ref().ok())
            .find(|candidate| candidate.gateway.id == id && candidate.gateway.revision == revision)
        {
            match app
                .gateway_client
                .capabilities(
                    &target.gateway.endpoint,
                    target.key.expose(),
                    &target.gateway.namespace,
                )
                .await
            {
                Ok(capabilities) if !requires_torrent || capabilities.torrent => {
                    let viewer_lease = ViewerLease::from_gateway(&capabilities);
                    if client_frame_ack {
                        match app
                            .gateway_client
                            .torrent_startup(&target.gateway.endpoint, target.key.expose())
                            .await
                        {
                            Ok(()) => return Ok((target.clone(), viewer_lease)),
                            Err(reason) => affinity_error = Some(reason),
                        }
                    } else {
                        return Ok((target.clone(), viewer_lease));
                    }
                }
                Ok(_) => affinity_error = Some("delivery_unsupported"),
                Err(reason) => affinity_error = Some(reason),
            }
        }
    }
    let client = app.gateway_client.clone();
    let mut valid = Vec::new();
    let mut prior_error = affinity_error.unwrap_or("gateway_unavailable");
    for candidate in candidates {
        match candidate {
            Ok(candidate) => valid.push(candidate),
            Err(error) => prior_error = error,
        }
    }
    tokio::time::timeout(Duration::from_secs(8), async move {
        let mut candidates = stream::iter(valid)
            .map(|candidate: Arc<AuthorizedGateway>| {
                let client = client.clone();
                async move {
                    let capabilities = client
                        .capabilities(
                            &candidate.gateway.endpoint,
                            candidate.key.expose(),
                            &candidate.gateway.namespace,
                        )
                        .await?;
                    if requires_torrent && !capabilities.torrent {
                        return Err("delivery_unsupported");
                    }
                    if client_frame_ack {
                        client
                            .torrent_startup(&candidate.gateway.endpoint, candidate.key.expose())
                            .await?;
                    }
                    let viewer_lease = ViewerLease::from_gateway(&capabilities);
                    let available = capabilities.available.ok_or("gateway_protocol_invalid")?;
                    let room =
                        available.inputs > 0 && available.outputs > 0 && available.viewers > 0;
                    Ok::<_, &'static str>((candidate, room, viewer_lease))
                }
                .boxed()
            })
            .buffered(4);
        let mut error = prior_error;
        let mut roomless = None;
        while let Some(result) = candidates.next().await {
            match result {
                Ok((candidate, true, viewer_lease)) => return Ok((candidate, viewer_lease)),
                Ok((candidate, false, viewer_lease)) => {
                    if roomless.is_none() {
                        roomless = Some((candidate, viewer_lease));
                    }
                }
                Err(reason) => error = reason,
            }
        }
        roomless.ok_or(Error::Code(error))
    })
    .await
    .map_err(|_| Error::Code("gateway_unavailable"))?
}
fn validate(request: &Start) -> Result<(), Error> {
    if request.local_desktop()
        && (request.force_gateway
            || request.conversion != Conversion::Auto
            || request.audio_track.is_some()
            || request.subtitle_track.is_some())
    {
        return Err(Error::Code("invalid_playback_request"));
    }
    if request.prepare && (request.replace_source.is_some() || request.decoder_start) {
        return Err(Error::Code("invalid_playback_request"));
    }
    if request
        .client
        .native_torrent
        .as_ref()
        .is_some_and(|native| {
            let v1 = native.version == 1
                && native.network_policy == "public_dht_tcp_v1"
                && matches!(
                    request.client.platform,
                    Platform::Android | Platform::AndroidTv
                );
            let v2 = native.version == 2
                && native.network_policy == viptv_core::torrent_runtime::NETWORK_POLICY
                && matches!(
                    request.client.platform,
                    Platform::Android | Platform::AndroidTv | Platform::Desktop
                );
            !v1 && !v2
        })
        || !protocol::identifier(&request.request_id)
        || request.replace_source.as_ref().is_some_and(|intent| !intent.valid() || request.position != 0.0 || request.client.native_torrent.is_some())
        || request.stream_id.is_empty()
        || request.stream_id.len() > 128
        || !request.position.is_finite()
        || !(0.0..=604800.0).contains(&request.position)
        || !(2..=16384).contains(&request.client.max_width)
        || !(2..=16384).contains(&request.client.max_height)
        || request.audio_track.is_some_and(|index| index > 65535)
        || request.subtitle_track.is_some_and(|index| index > 65535)
        || (request.subtitles_off
            && (request.subtitle_track.is_some() || request.preferred_subtitle_language.is_some()))
        || [
            &request.audio_language,
            &request.preferred_audio_language,
            &request.preferred_subtitle_language,
        ]
        .into_iter()
        .flatten()
        .any(|language| {
            language.is_empty()
                || language.len() > 35
                || !language
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
        || [&request.client.video_codecs, &request.client.audio_codecs]
            .iter()
            .any(|values| {
                values.is_empty()
                    || values.len() > 16
                    || values.iter().any(|value| {
                        value.is_empty()
                            || value.len() > 32
                            || !value
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    })
            })
    {
        return Err(Error::Code("invalid_playback_request"));
    }
    Ok(())
}
fn canonical_video_codec(codec: &str) -> String {
    match codec.trim().to_ascii_lowercase().as_str() {
        "avc" | "h264" | "x264" => "h264".into(),
        "hevc" | "h265" | "x265" => "hevc".into(),
        other => other.to_owned(),
    }
}

fn direct_codecs_compatible(facts: &crate::app_state::StreamMediaFacts, client: &Facts) -> bool {
    if let Some(stream_codec) = facts.audio_codecs.first() {
        if !client
            .audio_codecs
            .iter()
            .any(|client_codec| client_codec.eq_ignore_ascii_case(stream_codec))
        {
            return false;
        }
    }
    direct_video_compatible(facts, client)
}

fn direct_video_compatible(facts: &crate::app_state::StreamMediaFacts, client: &Facts) -> bool {
    if let Some(height) = facts.height.filter(|height| *height > 0) {
        if client.max_height > 0 && height > client.max_height {
            return false;
        }
    }
    let hdr_off = client
        .hdr_mode
        .as_deref()
        .is_some_and(|mode| matches!(mode.trim().to_ascii_lowercase().as_str(), "off" | "sdr" | "none"));
    if hdr_off && !facts.hdr_formats.is_empty() {
        return false;
    }
    if let Some(video_codec) = facts.video_codec.as_deref() {
        let stream_video = canonical_video_codec(video_codec);
        if stream_video == "h264" && facts.video_ten_bit {
            return false;
        }
        let video_match = client
            .video_codecs
            .iter()
            .any(|client_codec| canonical_video_codec(client_codec) == stream_video);
        if !video_match {
            return false;
        }
        if stream_video == "hevc" && facts.video_ten_bit && !client.video.is_empty() {
            let Some(fact) = client
                .video
                .iter()
                .find(|fact| canonical_video_codec(fact.codec()) == stream_video)
            else {
                return false;
            };
            if !fact.ten_bit() {
                return false;
            }
        }
        if !facts.hdr_formats.is_empty() && !client.video.is_empty() {
            let Some(fact) = client
                .video
                .iter()
                .find(|fact| canonical_video_codec(fact.codec()) == stream_video)
            else {
                return false;
            };
            for format in &facts.hdr_formats {
                if matches!(format.as_str(), "hdr10" | "hlg")
                    && !fact.hdr().iter().any(|hdr| hdr.eq_ignore_ascii_case(format))
                {
                    return false;
                }
            }
        }
    }
    if facts.dv_only && !cast::supports_dolby_vision(client) {
        return false;
    }
    true
}

fn direct_route(source: &Source, request: &Start) -> Direct {
    let admitted = !source.requires_torrent_gateway
        && request.client.can_play_direct
        && !matches!(request.client.platform, Platform::Vizio)
        && (!matches!(
            request.client.platform,
            Platform::Web | Platform::Webos | Platform::Roku | Platform::Ios
        ) || (source.url.starts_with("https://") && source.headers.is_empty()))
        && (source.required_audio_index.is_none() || request.client.supports_required_audio_index)
        && !request.force_gateway
        && request.conversion == Conversion::Auto
        && request.audio_track.is_none()
        && request.subtitle_track.is_none();
    if !admitted {
        Direct::Never
    } else if request.android_tv() {
        android_tv::route(&source.media_facts, &request.client)
    } else if !request.inspected_tv_delivery()
        && (request.local_desktop() || direct_codecs_compatible(&source.media_facts, &request.client))
    {
        Direct::First
    } else {
        Direct::Never
    }
}
pub(crate) async fn start(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    request_body: axum::extract::Request,
) -> Result<(StatusCode, Json<Value>), Error> {
    start_mode(app, lease, request_body, false).await
}
pub(crate) async fn decoder_start(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    request: axum::extract::Request,
) -> Result<(StatusCode, Json<Value>), Error> {
    start_mode(app, lease, request, true).await
}
async fn start_mode(
    app: App,
    lease: ResourceLease,
    request_body: axum::extract::Request,
    decoder_start: bool,
) -> Result<(StatusCode, Json<Value>), Error> {
    let android_tv_identity = super::diagnostics::client(request_body.headers())
        .is_some_and(|identity| identity.starts_with("android-tv/"));
    let bytes = control_body(request_body, 16384).await?;
    let mut request: Start =
        serde_json::from_slice(&bytes).map_err(|_| Error::Code("invalid_playback_request"))?;
    request.decoder_start = decoder_start;
    request.legacy_android_tv = android_tv_identity && matches!(request.client.platform, Platform::Android);
    let casting = cast::normalize(&mut request)?;
    if request.position == 0.0 {
        request.position = 0.0;
    }
    validate(&request)?;
    if request.purpose == Purpose::Download {
        return downloads::admit(app, lease, request).await;
    }
    let request_identity = viptv_core::native_torrent_policy::NativeTorrentRequestIdentity {
        scope: native_scope(&lease)?,
        request: core_request(&request)?,
    };
    if viptv_core::native_torrent_policy::native_request_transition(None, &request_identity, false)
        != viptv_core::native_torrent_policy::NativeTorrentRequestDecision::New
    {
        return Err(Error::Code("invalid_playback_request"));
    }
    let serialized = serde_json::to_vec(&(&request, decoder_start))
        .map_err(|_| Error::Code("invalid_playback_request"))?;
    let mut digest = Sha256::new();
    digest.update(serialized);
    if request.legacy_android_tv {
        digest.update(b"android_tv");
    }
    let hash: [u8; 32] = digest.finalize().into();
    let scope = App::scoped_key(&lease.principal);
    if let Some(entry) = previous_request(
        &app,
        &lease,
        &scope,
        &request.request_id,
        &hash,
        &request_identity,
    )? {
        inspect_entry(&app, &entry).await?;
        return Ok((StatusCode::OK, Json(response(&entry))));
    }
    let input = source(&app, &lease, request.stream_id.clone()).await?;
    viewing::replace(&app, &lease, &input, &mut request).await?;
    if request.resume && request.position == 0.0 && !input.live {
        let db = app.db.lock().map_err(|_| Error::Code("provider_storage_unavailable"))?;
        lease.validate(&db)?;
        validate_source(&db, &input.proof)?;
        let crate::auth::Principal::Account { profile_id: Some(profile), .. } = &lease.principal else {
            return Err(Error::Code("profile_required"));
        };
        request.position=if let Some(metadata)=&input.proof.metadata_proof {
            crate::engine_v3::scoped_library::resume_db(&db,&app.clone().with_lease(lease.clone()),*profile,&metadata.card)?
        }else{super::resume::position(&db,*profile,&input.proof.kind,input.proof.media_id.as_deref())?};
    }
    let database = app.db.clone();
    let preference_lease = lease.clone();
    request = tokio::task::spawn_blocking(move || {
        let db = database.lock().unwrap();
        profile_preferences::apply(&db, &preference_lease, &mut request)?;
        Ok::<_, Error>(request)
    })
    .await
    .map_err(|_| Error::Code("provider_storage_unavailable"))??;
    validate(&request)?;
    if input.live && request.position != 0.0 {
        return Err(Error::Code("invalid_playback_request"));
    }
    let mut direct = direct_route(&input, &request);
    let native_candidate = native_candidate(&app, &lease, &input, &request);
    if request.local_desktop() && direct == Direct::Never && !native_candidate {
        return Err(Error::Code(if input.requires_torrent_gateway {
            "source_format_unsupported"
        } else {
            "delivery_unsupported"
        }));
    }
    if input.requires_torrent_gateway
        && request
            .client
            .native_torrent
            .as_ref()
            .is_some_and(|cap| cap.version == 2)
        && !native_candidate
    {
        return Err(Error::Code("source_format_unsupported"));
    }
    if !native_candidate && input.info_hash.is_some() && !input.url.starts_with("magnet:") {
        return Err(Error::Code("source_format_unsupported"));
    }
    if direct != Direct::First && !native_candidate {
        let db = app.db.lock().unwrap();
        lease.validate(&db)?;
        let gateway_enabled = registry::list(&db, account(&lease))?
            .iter()
            .any(|gateway| gateway.enabled);
        if !gateway_enabled {
            if direct == Direct::Never {
                return Err(Error::Code("gateway_required"));
            }
            direct = Direct::First;
        }
    }
    let entry = {
        let _gate = app.gateway_playbacks.request_gate.lock().unwrap();
        if let Some(entry) = previous_request_locked(
            &app,
            &lease,
            &scope,
            &request.request_id,
            &hash,
            &request_identity,
        )? {
            return Ok((StatusCode::OK, Json(response(&entry))));
        }
        let mut entries = app.gateway_playbacks.entries.lock().unwrap();
        if let Some(entry) = entries.values().find(|entry| {
            entry.scope == scope
                && entry.lease.session_id == lease.session_id
                && entry.request_id == request.request_id
        }) {
            if entry.request_hash != hash {
                return Err(Error::Code("playback_conflict"));
            }
            return Ok((StatusCode::OK, Json(response(entry))));
        }
        if entries.len() >= 4096 {
            return Err(Error::Code("playback_capacity"));
        }
        if native_candidate {
            let active = entries
                .values()
                .filter(|entry| {
                    entry.lease.session_id == lease.session_id
                        && !entry.cancelled.load(Ordering::Acquire)
                        && {
                            let state = entry.state.lock().unwrap();
                            state.native.is_some()
                                && matches!(state.status, "starting" | "ready")
                                && !expired(&state)
                        }
                })
                .count();
            if active >= MAX_NATIVE_GRANTS_PER_SESSION {
                return Err(Error::Code("playback_capacity"));
            }
        }
        if request.prepare {
            let prepared = entries
                .values()
                .filter(|entry| {
                    entry.lease.session_id == lease.session_id
                        && {
                            let state = entry.state.lock().unwrap();
                            state.prepared.is_some() && !expired(&state)
                        }
                })
                .count();
            if prepared >= MAX_PREPARED_PER_SESSION {
                return Err(Error::Code("playback_capacity"));
            }
        }
        let id = uuid::Uuid::new_v4().to_string();
        let issued_at = u64::try_from(util::now()).map_err(|_| Error::Code("playback_expired"))?;
        let native_expiry = issued_at
            .checked_add(60)
            .filter(|value| *value <= 9007199254740)
            .ok_or(Error::Code("playback_expired"))?;
        let db = app.db.lock().unwrap();
        lease.validate(&db)?;
        validate_source(&db, &input.proof)?;
        let session = lease
            .session_id
            .as_ref()
            .ok_or(Error::Code("playback_expired"))?;
        let count: usize = db
            .query_row(
                "SELECT count(*) FROM playback_request_authority WHERE session_id=?1",
                [session],
                |r| r.get(0),
            )
            .map_err(|_| Error::Code("provider_storage_unavailable"))?;
        if count >= REQUEST_QUOTA {
            return Err(Error::Code("playback_capacity"));
        }
        db.execute("INSERT INTO playback_request_authority(session_id,request_id,scope,request_hash,playback_id) VALUES(?1,?2,?3,?4,?5)", params![session, request.request_id, scope, hash.as_slice(), id]).map_err(|_| Error::Code("provider_storage_unavailable"))?;
        let next_episode_button = match lease.principal {
            crate::auth::Principal::Account { account_id, profile_id: Some(profile), .. } => {
                crate::engine_v3::preferences::read(&db, account_id, profile)
                    .map(|snapshot| snapshot.preferences.next_episode_button)
                    .unwrap_or(true)
            }
            _ => true,
        };
        let entry = Arc::new(Entry {
            live: input.live,
            local_desktop: request.local_desktop(),
            caption_style: matches!(request.client.platform, Platform::Web | Platform::Vizio | Platform::Webos | Platform::Roku | Platform::CastReceiver),
            next_episode_button,
            id: id.clone(),
            scope,
            request_id: request.request_id.clone(),
            request_hash: hash,
            request_identity,
            lease: lease.clone(),
            proof: input.proof.clone(),
            stream_id: request.stream_id.clone(),
            identity: input.identity,
            cancelled: AtomicBool::new(false),
            cancel_signal: tokio::sync::Notify::new(),
            subtitle_sync_gate: tokio::sync::Mutex::new(()),
            output: handover::Output::new(),
            cast_token: casting.then(|| cast::issue(&app.gateway_playbacks, &id)),
            cast_hls_fmp4: casting
                && cast::receiver(&request.client, false, false).is_some()
                && !(input.live && request.subtitle_track.is_some()),
            requested_position: if input.live { 0.0 } else { request.position },
            state: Mutex::new(StateData {
                retained_subtitles: vec![],
                subtitle_sync: None,
                native: native_candidate.then(|| NativeState {
                    expires_at: native_expiry,
                    last_server_time: issued_at,
                    audio_telemetry: buffering::NativeAudioTelemetry::default(),
                    grant: None,
                    position: request.position,
                    preferences: viptv_core::native_torrent::NativeTorrentPreferences {
                        audio_language: request.preferred_audio_language.clone(),
                        subtitle_language: request.preferred_subtitle_language.clone(),
                        subtitles_enabled: request.preferred_subtitle_language.is_some(),
                    },
                }),
                status: if request.prepare { "prepared" } else { "starting" },
                delivery: None,
                prepared: request.prepare.then(|| Prepared {
                    source: input.clone(),
                    request: request.clone(),
                    direct,
                    native_candidate,
                }),
                error: None,
                failure: None,
                touched: Instant::now(),
                local_expires_at: util::now() as u64 + LEASE.as_secs(),
                viewer_lease: ViewerLease::DEFAULT,
                remote: None,
                preparing_gateway: None,
            }),
            permit: Mutex::new(None),
        });
        entries.insert(id, entry.clone());
        entry
    };
    if request.prepare {
        tracing::info!(session_tag = %super::diagnostics::tag(&entry.id), direct = direct == Direct::First, position_seconds = request.position, "Playback delivery prepared");
        return Ok((StatusCode::CREATED, Json(response(&entry))));
    }
    tracing::info!(session_tag = %super::diagnostics::tag(&entry.id), direct = direct == Direct::First, position_seconds = request.position, "Playback admission accepted");
    schedule_preparation(app, entry.clone(), input, request, direct, native_candidate);
    Ok((StatusCode::ACCEPTED, Json(response(&entry))))
}
fn schedule_preparation(
    app: App,
    worker: Arc<Entry>,
    source: Source,
    request: Start,
    direct: Direct,
    native_candidate: bool,
) {
    let trace_context = service_telemetry::current_context();
    tokio::spawn(service_telemetry::in_context(trace_context, async move {
        let observation = service_telemetry::observe(service_telemetry::Operation::PlaybackStart);
        let startup_budget = if source.requires_torrent_gateway
            || request
                .client
                .native_torrent
                .as_ref()
                .is_some_and(|cap| cap.version == 2)
        {
            120
        } else {
            45
        };
        let preparation = tokio::time::timeout(
            Duration::from_secs(startup_budget),
            prepare_or_fall_back(
                app.clone(),
                worker.clone(),
                source,
                request,
                direct,
                native_candidate,
            ),
        );
        let outcome = if native_candidate {
            tokio::select! { _ = worker.cancel_signal.notified() => return, result = preparation => result }
        } else {
            preparation.await
        };
        let failure = match outcome {
            Ok(Ok(())) => None,
            Ok(Err(error)) => Some(failure_code(error)),
            Err(_) => Some("gateway_startup_timeout"),
        };
        observation.finish(match failure {
            Some(code) => {
                service_telemetry::Outcome::Failed(service_telemetry::Failure::from_code(code))
            }
            None => service_telemetry::Outcome::Success,
        });
        if let Some(code) = failure {
            tracing::warn!(session_tag = %super::diagnostics::tag(&worker.id), error_code = code, "Playback preparation failed");
            if let Some(remote) = terminate(&worker, "failed", Some(code)) {
                release_remote(&remote).await;
            }
        }
    }));
}
fn recorded_expiry(entry: &Entry) -> Option<Error> {
    let state = entry.state.lock().unwrap();
    (state.status == "expired").then(|| state.failure.clone()).flatten()
}
async fn validate_entry(app: &App, entry: &Entry) -> Result<(), Error> {
    let terminated =
        entry.cancelled.load(Ordering::Acquire) || expired(&entry.state.lock().unwrap());
    let ended = recorded_expiry(entry).unwrap_or(Error::Code("playback_expired"));
    let database = app.db.clone();
    let lease = entry.lease.clone();
    let proof = entry.proof.clone();
    let target = entry.state.lock().unwrap().remote.as_ref().map(|remote| {
        (
            remote.target.gateway.id.clone(),
            remote.target.gateway.revision,
        )
    });
    tokio::task::spawn_blocking(move || {
        let db = database.lock().unwrap();
        lease.validate(&db)?;
        validate_source(&db, &proof)?;
        if target.is_some_and(|(id, revision)| !gateway_current(&db, &lease, &id, revision)) {
            return Err(Error::Code("gateway_not_found"));
        }
        if terminated {
            return Err(ended);
        }
        Ok(())
    })
    .await
    .map_err(|_| Error::Code("gateway_storage_unavailable"))?
}
async fn inspect_entry(app: &App, entry: &Entry) -> Result<(), Error> {
    let terminal = !holds_lease(entry.state.lock().unwrap().status);
    if !terminal {
        return validate_entry(app, entry).await;
    }
    let database = app.db.clone();
    let lease = entry.lease.clone();
    let ended = recorded_expiry(entry);
    tokio::task::spawn_blocking(move || {
        lease.validate(&database.lock().unwrap())?;
        ended.map_or(Ok(()), Err)
    })
    .await
    .map_err(|_| Error::Code("gateway_storage_unavailable"))?
}
async fn prepare_or_fall_back(
    app: App,
    entry: Arc<Entry>,
    source: Source,
    request: Start,
    direct: Direct,
    native_candidate: bool,
) -> Result<(), Error> {
    let mut outcome = prepare(
        app.clone(),
        entry.clone(),
        source.clone(),
        request.clone(),
        direct == Direct::First,
        native_candidate,
    )
    .await?;
    if let (Direct::UnlessInspected, Preparation::Uninspected(error)) = (direct, &outcome) {
        tracing::info!(session_tag = %super::diagnostics::tag(&entry.id), error_code = failure_code_ref(error), "No gateway could inspect the source; playing the original");
        outcome = prepare(app, entry, source, request, true, native_candidate).await?;
    }
    match outcome {
        Preparation::Ready => Ok(()),
        Preparation::Uninspected(error) => Err(error),
    }
}
async fn prepare(
    app: App,
    entry: Arc<Entry>,
    source: Source,
    request: Start,
    direct: bool,
    native_candidate: bool,
) -> Result<Preparation, Error> {
    validate_entry(&app, &entry).await?;
    if native_candidate {
        prepare_native(&app, &entry, &source, &request).await?;
        return Ok(Preparation::Ready);
    }
    let allow_http = matches!(
        request.client.platform,
        Platform::Desktop | Platform::Android | Platform::AndroidTv
    );
    let roku = matches!(request.client.platform, Platform::Roku);
    let inspected_tv = request.inspected_tv_delivery();
    let mut destination = if direct && source.live {
        app.direct_probe
            .validate_direct_url(&source.url, &source.headers, allow_http, || {
                validate_entry(&app, &entry)
            })
            .await?
    } else if direct {
        app.direct_probe
            .resolve_with_http(&source.url, &source.headers, allow_http, || {
                validate_entry(&app, &entry)
            })
            .await?
    } else {
        None
    };
    let mut resolved_gateway_url: Option<String> = None;
    let mut sniffed_non_mp4 = false;
    if let Some(dest) = &destination {
        let container_ok = match dest.container {
            super::direct_probe::SniffedContainer::Matroska => {
                matches!(
                    request.client.platform,
                    Platform::Desktop | Platform::Android | Platform::AndroidTv
                ) || request.client.containers.iter().any(|c| c == "mkv")
            }
            super::direct_probe::SniffedContainer::Avi => matches!(
                request.client.platform,
                Platform::Desktop | Platform::Android | Platform::AndroidTv
            ),
            super::direct_probe::SniffedContainer::Unknown => {
                source.live
                    || matches!(
                        request.client.platform,
                        Platform::Desktop | Platform::Android | Platform::AndroidTv
                    )
                    || request.client.containers.is_empty()
            }
            _ => true,
        };
        if !container_ok {
            if source.headers.is_empty()
                && dest.headers.is_empty()
                && dest.url.starts_with("https://")
            {
                resolved_gateway_url = Some(dest.url.clone());
            }
            sniffed_non_mp4 = true;
            destination = None;
        }
    }
    if request.local_desktop() && destination.is_none() {
        return Err(Error::Code("delivery_unsupported"));
    }
    let mut delivery = if let Some(destination) = &destination {
        if let Some(provider) = source.provider_id {
            let permit = app
                .providers
                .acquire_playback_for_kind(provider, &source.proof.kind)
                .await
                .map_err(ApiError::from)?;
            *entry.permit.lock().unwrap() = Some(permit);
        }
        let direct_url = direct_delivery_url(&source, destination, request.client.platform);
        let audio_pref = request
            .audio_language
            .as_deref()
            .or(request.preferred_audio_language.as_deref());
        let subtitle_pref = (!request.subtitles_off)
            .then_some(request.preferred_subtitle_language.as_deref())
            .flatten();
        let mut delivery = json!({"kind":"direct","url":direct_url,"headers":destination.headers,"position":request.position,"timeline_offset_seconds":0.0,"live":source.live,"format":"original","external_subtitles_supported":!source.live,"preferences":{"audio_language":audio_pref,"subtitle_language":subtitle_pref,"subtitles_enabled":subtitle_pref.is_some()}});
        let sniffed_container = match destination.container {
            super::direct_probe::SniffedContainer::Matroska => Some("mkv"),
            super::direct_probe::SniffedContainer::Mp4 => Some("mp4"),
            super::direct_probe::SniffedContainer::Hls => Some("hls"),
            _ => None,
        };
        if let Some(container) = sniffed_container {
            delivery["container"] = json!(container);
        }
        if let Some(index) = source.required_audio_index { delivery["required_audio_index"] = json!(index); }
        delivery
    } else {
        if !request
            .client
            .video_codecs
            .iter()
            .any(|codec| codec == "h264")
            || !request
                .client
                .audio_codecs
                .iter()
                .any(|codec| codec == "aac")
        {
            return Err(Error::Code("delivery_unsupported"));
        }
        let gateway_url = resolved_gateway_url.as_deref().unwrap_or(&source.url);
        let client_frame_ack = request.decoder_start
            && source.requires_torrent_gateway
            && !url::Url::parse(gateway_url)
                .is_ok_and(|url| url.path().to_ascii_lowercase().ends_with(".rar"));
        let (target, viewer_lease) = match choose(
            app.clone(),
            entry.lease.clone(),
            source.identity,
            source.requires_torrent_gateway,
            client_frame_ack,
        )
        .await
        {
            Ok(chosen) => chosen,
            Err(error) => return Ok(Preparation::Uninspected(error)),
        };
        validate_entry(&app, &entry).await?;
        let requires_audio = source.required_audio_index.is_some() && request.audio_track.is_none();
        let can_inspect_mp4 = if inspected_tv {
            source.headers.is_empty() && url::Url::parse(gateway_url).is_ok_and(|url| {
                let path = url.path().to_ascii_lowercase();
                let extension = path.rsplit_once('.').map(|(_, extension)| extension);
                matches!(url.scheme(), "http" | "https")
                    && !matches!(extension, Some("m3u" | "m3u8" | "rar"))
            })
        } else {
            !sniffed_non_mp4 && !matches!(
                source.media_facts.container.as_deref(),
                Some("mkv" | "avi" | "webm" | "ts" | "m2ts" | "hls")
            )
        };
        let implicit_mp4_support = !inspected_tv
            && request.client.can_play_direct
            && matches!(request.client.platform, Platform::Android | Platform::Desktop);
        let native_mp4_candidate = !matches!(request.client.platform, Platform::Vizio)
            && (implicit_mp4_support || request.client.containers.iter().any(|c| c == "mp4"))
            && can_inspect_mp4
            && source.required_audio_index.is_none()
            && request.conversion == Conversion::Auto
            && !source.live
            && !source.requires_torrent_gateway;
        let wants_demuxed_audio = roku
            && !source.live
            && !request.client.video.is_empty()
            && request.client.containers.iter().any(|c| c == "hls_fmp4");
        let capabilities = if inspected_tv || requires_audio || native_mp4_candidate {
            match app
                .gateway_client
                .cached_capabilities(
                    &target.gateway.endpoint,
                    target.key.expose(),
                    &target.gateway.namespace,
                )
                .await
            {
                Ok(capabilities) => Some(capabilities),
                Err(code) => return Ok(Preparation::Uninspected(Error::Code(code))),
            }
        } else if request.foreign_subtitles {
            app.gateway_client
                .cached_capabilities(
                    &target.gateway.endpoint,
                    target.key.expose(),
                    &target.gateway.namespace,
                )
                .await
                .ok()
        } else {
            None
        };
        if requires_audio && !capabilities.as_ref().is_some_and(|caps|caps.required_audio_index) {
            return Err(Error::Code("delivery_unsupported"));
        }
        let stereo_aac = inspected_tv && capabilities.as_ref().is_some_and(|caps| caps.stereo_aac);
        let legacy_tv_gateway = inspected_tv && !stereo_aac;
        let demuxed_audio = wants_demuxed_audio
            && capabilities
                .as_ref()
                .is_some_and(|caps| caps.demuxed_receiver_audio);
        let allow_hls_ts_receiver = inspected_tv
            && capabilities.as_ref().is_some_and(|caps| caps.receiver_hls_ts);
        let receiver = cast::receiver(&request.client, demuxed_audio, allow_hls_ts_receiver);
        let native_mp4 = !legacy_tv_gateway
            && native_mp4_candidate
            && (!inspected_tv || receiver.is_some())
            && capabilities.as_ref().is_some_and(|caps| caps.protocols.iter().any(|p| p == "native_mp4"));
        let audio_only = inspected_tv && request.conversion == Conversion::Audio;
        if audio_only && (!stereo_aac || receiver.is_none()) {
            return Err(Error::Code("delivery_unsupported"));
        }
        let supports_h264_encode = !inspected_tv || cast::supports_h264_encode(&request.client);
        let (conversion, max_width, max_height) = if inspected_tv && receiver.is_none() {
            let conversion = if request.conversion == Conversion::AudioVideo {
                Conversion::AudioVideo
            } else {
                Conversion::Video
            };
            let (width, height) = cast::bounded_h264_dimensions(&request.client);
            (conversion, width, height)
        } else {
            (request.conversion, request.client.max_width, request.client.max_height)
        };
        if !supports_h264_encode && matches!(conversion, Conversion::Video | Conversion::AudioVideo) {
            return Err(Error::Code("delivery_unsupported"));
        }
        if source.requires_torrent_gateway {
            entry.state.lock().unwrap().preparing_gateway = Some(GatewayPreparation {
                target: target.clone(),
                client: app.gateway_client.clone(),
            });
        }
        let mut input = json!({"url":gateway_url,"headers":source.headers,"live":source.live});
        if let Some(file_index) = source.file_index {
            input["file_index"] = json!(file_index);
        }
        if source.requires_torrent_gateway && !source.trackers.is_empty() {
            input["trackers"] = json!(source.trackers);
        }
        let mut body = json!({"namespace":target.gateway.namespace,"input":input,"output":{"protocol":if native_mp4 {"native_mp4"} else {"hls"},"video_codecs":request.client.video_codecs,"audio_codecs":request.client.audio_codecs,"max_width":max_width,"max_height":max_height,"audio_track":request.audio_track,"subtitle_track":request.subtitle_track,"conversion":conversion,"audio_language":request.audio_language,"preferred_audio_language":request.preferred_audio_language,"preferred_subtitle_language":request.preferred_subtitle_language,"subtitles_off":request.subtitles_off || request.profile_subtitles_off},"position_seconds":request.position});
        if stereo_aac {
            body["output"]["audio_policy"] = json!("stereo_aac");
        } else if legacy_tv_gateway {
            body["output"]["audio_codecs"] = json!(["aac"]);
            body["output"]["conversion"] = json!(match conversion {
                Conversion::Auto | Conversion::Audio => Conversion::Audio,
                Conversion::Video | Conversion::AudioVideo => Conversion::AudioVideo,
            });
        }
        if let Some(receiver) = receiver {
            body["output"]["receiver"] = receiver;
        }
        if request.foreign_subtitles && capabilities.as_ref().is_some_and(|caps| caps.subtitle_mode) {
            body["output"]["subtitle_mode"] = json!("foreign");
            if request.preferred_subtitle_language.is_none() {
                body["output"]["preferred_subtitle_language"] = json!(request.foreign_subtitle_language);
            }
        }
        if request.audio_track.is_none() {
            if let Some(index) = source.required_audio_index {
                body["output"]["required_audio_index"] = json!(index);
            }
        }
        let created = handover::create(&app, &entry, || {
            app.gateway_client.request(
                &target.gateway.endpoint,
                target.key.expose(),
                reqwest::Method::POST,
                if client_frame_ack {
                    "v2/torrent-sessions"
                } else {
                    "v1/sessions"
                },
                Some(&body),
                Some(&entry.id),
                Duration::from_secs(if source.requires_torrent_gateway {
                    130
                } else {
                    40
                }),
            )
        })
        .await;
        let value = match created {
            Ok(value) => value,
            Err(error @ Error::Code("gateway_capacity" | "gateway_checks_busy")) => {
                return Ok(Preparation::Uninspected(error));
            }
            Err(error) => return Err(error),
        };
        let mut remote = protocol::Session::parse(value)?;
        let viewer = remote.id.clone();
        let mut cleanup = Cleanup(Some(Remote {
            output: entry.output.clone(),
            client_frame_ack,
            target: target.clone(),
            viewer: viewer.clone(),
            client: app.gateway_client.clone(),
            expires_at: remote.expires_at,
        }));
        {
            let mut state = entry.state.lock().unwrap();
            if entry.cancelled.load(Ordering::Acquire) {
                return Err(Error::Code("playback_expired"));
            }
            state.viewer_lease = viewer_lease.renewing(remote.renew_after_seconds);
            state.remote = cleanup.0.take();
        }
        loop {
            validate_entry(&app, &entry).await?;
            if remote.expires_at <= util::now() as u64 {
                return Err(Error::Code("playback_expired"));
            }
            if remote.status == "ready" {
                break;
            }
            if !remote.awaiting_delivery() {
                return Err(Error::Code(remote.failure()));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
            let value = app
                .gateway_client
                .request(
                    &target.gateway.endpoint,
                    target.key.expose(),
                    reqwest::Method::GET,
                    &format!("v1/sessions/{viewer}"),
                    None,
                    None,
                    Duration::from_secs(5),
                )
                .await?;
            remote = protocol::Session::parse(value)?;
            if remote.id != viewer {
                return Err(Error::Code("gateway_protocol_invalid"));
            }
        }
        let delivery = remote
            .delivery_for(&target.gateway.endpoint,native_mp4)?
            .ok_or(Error::Code("gateway_protocol_invalid"))?;
        let playback = remote.playback.as_ref().ok_or(Error::Code("gateway_protocol_invalid"))?;
        if (!supports_h264_encode && playback.video_mode == "encode")
            || (audio_only && (playback.video_mode == "encode" || playback.audio_mode != "encode"))
        {
            return Err(Error::Code("delivery_unsupported"));
        }
        delivery
    };
    if request.client.native_torrent.is_none()
        && destination.as_ref().is_none_or(|destination| delivery["url"] == destination.url)
    {
        let observed_input = destination.as_ref()
            .map(|destination| (destination.url.as_str(), &destination.headers))
            .or_else(|| resolved_gateway_url.as_deref().map(|url| (url, &source.headers)));
        if let Some(release) = timing_release(&app, &entry, &source, observed_input) {
            delivery["timing_release"] = json!(release);
        }
    }
    delivery["live"] = json!(entry.live);
    if delivery["external_subtitles_supported"] == true && !entry.live
        && entry.proof.media_id.is_some() && matches!(entry.proof.kind.as_str(), "movie" | "series") {
        delivery["provider_subtitles_version"] = json!(1);
    }
    if let Some(appearance) = request.subtitle_appearance { delivery["subtitle_appearance"] = appearance; }
    validate_entry(&app, &entry).await?;
    tokio::task::spawn_blocking(move || {
        let db = app.db.lock().map_err(|_| Error::Code("provider_storage_unavailable"))?;
        let tx = db.unchecked_transaction().map_err(|_| Error::Code("provider_storage_unavailable"))?;
        entry.lease.validate(&tx)?;
        validate_source(&tx, &entry.proof)?;
        let mut state = entry.state.lock().unwrap();
        if entry.cancelled.load(Ordering::Acquire) || expired(&state) {
            return Err(Error::Code("playback_expired"));
        }
        if state.remote.as_ref().is_some_and(|remote| !gateway_current(&tx, &entry.lease, &remote.target.gateway.id, remote.target.gateway.revision)) {
            return Err(Error::Code("gateway_not_found"));
        }
        if let Some(channel) = &entry.proof.live_channel_id {
            let crate::auth::Principal::Account { profile_id: Some(profile), .. } = entry.lease.principal else {
                return Err(ApiError(StatusCode::FORBIDDEN, crate::MSG_PROFILE_REQUIRED.into()).into());
            };
            let updated = crate::library::activity_time(&tx, profile)?;
            tx.execute("INSERT INTO progress(profile_id,id,type,name,poster,position,duration,updated_at,title_id)
                SELECT ?1,id,'live',name,logo,0,0,?3,id FROM provider_live WHERE id=?2
                ON CONFLICT(profile_id,type,id) DO UPDATE SET updated_at=excluded.updated_at",
                params![profile, channel, updated]).map_err(|_| Error::Code("provider_storage_unavailable"))?;
        }
        tx.commit().map_err(|_| Error::Code("provider_storage_unavailable"))?;
        state.delivery = Some(delivery);
    state.status = "ready";
    tracing::info!(session_tag = %super::diagnostics::tag(&entry.id), "Playback ready");
        state.touch();
        Ok(())
    }).await.map_err(|_| Error::Code("provider_storage_unavailable"))??;
    Ok(Preparation::Ready)
}
pub(crate) async fn get(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(id): Path<String>,
    request: axum::extract::Request,
) -> Result<Json<Value>, Error> {
    control_body(request, 0).await?;
    let entry = app.gateway_playbacks.snapshot(&id, &lease)?;
    if let Err(error) = inspect_entry(&app, &entry).await {
        let native = entry.state.lock().unwrap().native.is_some();
        if let Some(remote) = end(&entry, "expired", Some(error.clone())) {
            release_remote(&remote).await;
        }
        cancel_gateway_preparation(&entry).await;
        if !native || matches!(&error, Error::Auth(_)) {
            return Err(error);
        }
    }
    Ok(Json(response(&entry)))
}
pub(crate) async fn progress(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(id): Path<String>,
    request: axum::extract::Request,
) -> Result<Json<Value>, Error> {
    control_body(request, 0).await?;
    let entry = app.gateway_playbacks.snapshot(&id, &lease)?;
    validate_entry(&app, &entry).await?;
    let (status, target) = {
        let state = entry.state.lock().unwrap();
        (
            state.status,
            state
                .preparing_gateway
                .as_ref()
                .map(|preparation| preparation.target.clone()),
        )
    };
    let mut stage = None;
    if let Some(target) = target {
        let current = {
            let db = app.db.lock().unwrap();
            gateway_current(
                &db,
                &entry.lease,
                &target.gateway.id,
                target.gateway.revision,
            )
        };
        if !current {
            return Err(Error::Code("gateway_not_found"));
        }
        if status == "ready" {
            stage = Some("buffering");
        } else if status == "starting" {
            if let Ok(value) = app
                .gateway_client
                .request(
                    &target.gateway.endpoint,
                    target.key.expose(),
                    reqwest::Method::GET,
                    &format!("v1/preparations/{}", entry.id),
                    None,
                    None,
                    Duration::from_secs(1),
                )
                .await
            {
                stage = match value.get("stage").and_then(Value::as_str) {
                    Some("finding_peers") => Some("finding_peers"),
                    Some("fetching_metadata") => Some("fetching_metadata"),
                    Some("opening_archive") => Some("opening_archive"),
                    Some("buffering") => Some("buffering"),
                    _ => None,
                };
            }
        }
    }
    validate_entry(&app, &entry).await?;
    Ok(Json(json!({"stage":stage})))
}
pub(crate) async fn first_frame(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(id): Path<String>,
    request: axum::extract::Request,
) -> Result<Json<Value>, Error> {
    if control_body(request, 2).await?.as_ref() != b"{}" {
        return Err(Error::Code("invalid_playback_request"));
    }
    let entry = app.gateway_playbacks.snapshot(&id, &lease)?;
    validate_entry(&app, &entry).await?;
    let remote = {
        let state = entry.state.lock().unwrap();
        if state.status != "ready" || state.native.is_some() {
            return Err(Error::Code("playback_expired"));
        }
        state.remote.clone()
    };
    if let Some(remote) = remote.filter(|remote| remote.client_frame_ack) {
        let outcome = await_first_frame(&entry, &remote).await;
        if let Err(code) = outcome {
            if code != "playback_starting" {
                if let Some(remote) = terminate(&entry, "failed", Some(code)) {
                    release_remote(&remote).await;
                }
            }
            return Err(Error::Code(code));
        }
    }
    validate_entry(&app, &entry).await?;
    refresh_grant(&app, &entry);
    let offset = entry
        .state
        .lock()
        .unwrap()
        .delivery
        .as_ref()
        .and_then(|delivery| delivery.get("timeline_offset_seconds"))
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite() && *value > 0.0);
    let mut body = json!({"ok":true});
    if let Some(offset) = offset {
        body["timeline_offset_seconds"] = json!(offset);
    }
    Ok(Json(body))
}

fn direct_delivery_url(
    source: &Source,
    destination: &super::direct_probe::Destination,
    platform: Platform,
) -> String {
    if source.headers.is_empty()
        && destination.headers.is_empty()
        && source.url.starts_with("https://")
        && !matches!(platform, Platform::CastReceiver)
        && !is_addon_resolver_url(&source.url)
        && redirect_is_ip_pinned(&source.url, &destination.url)
    {
        source.url.clone()
    } else {
        destination.url.clone()
    }
}

fn is_addon_resolver_url(raw: &str) -> bool {
    let Ok(url) = url::Url::parse(raw) else {
        return false;
    };
    if let Some(segments) = url.path_segments() {
        let mut segments = segments.filter(|segment| !segment.is_empty());
        while let Some(segment) = segments.next() {
            if segment.eq_ignore_ascii_case("resolve") && segments.next().is_some() {
                return true;
            }
        }
    }
    url.query_pairs().any(|(key, _)| {
        matches!(
            key.to_ascii_lowercase().as_str(),
            "apikey" | "api_key" | "debrid_key" | "rd_key" | "ad_key" | "pm_key" | "tb_key"
        )
    })
}

fn redirect_is_ip_pinned(original: &str, redirected: &str) -> bool {
    if original == redirected {
        return false;
    }
    let (Ok(source), Ok(dest)) = (url::Url::parse(original), url::Url::parse(redirected)) else {
        return false;
    };
    let source_keys: HashSet<String> = source
        .query_pairs()
        .map(|(k, _)| k.to_ascii_lowercase())
        .collect();
    let source_ips = url_embedded_ips(&source);
    for (key, value) in dest.query_pairs() {
        let lower = key.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "ip"
                | "client_ip"
                | "user_ip"
                | "remote_ip"
                | "allow_ip"
                | "bound_ip"
                | "cip"
                | "rip"
                | "ip_address"
                | "ipaddr"
                | "source_ip"
                | "viewer_ip"
        ) && !source_keys.contains(&lower)
        {
            return true;
        }
        if let Ok(ip) = value.parse::<std::net::IpAddr>() {
            if !source_ips.contains(&ip) {
                return true;
            }
        }
    }
    url_embedded_ips(&dest)
        .into_iter()
        .any(|ip| !source_ips.contains(&ip))
}

fn url_embedded_ips(url: &url::Url) -> HashSet<std::net::IpAddr> {
    let mut ips = HashSet::new();
    if let Some(segments) = url.path_segments() {
        for segment in segments {
            if let Ok(ip) = segment.parse::<std::net::IpAddr>() {
                ips.insert(ip);
            }
        }
    }
    for (_, value) in url.query_pairs() {
        if let Ok(ip) = value.parse::<std::net::IpAddr>() {
            ips.insert(ip);
        }
    }
    ips
}
const FIRST_FRAME_WAIT: Duration = Duration::from_secs(6);
const FIRST_FRAME_POLL: Duration = Duration::from_millis(250);
async fn await_first_frame(entry: &Entry, remote: &Remote) -> Result<(), &'static str> {
    let deadline = Instant::now() + FIRST_FRAME_WAIT;
    loop {
        let outcome = remote
            .client
            .request(
                &remote.target.gateway.endpoint,
                remote.target.key.expose(),
                reqwest::Method::POST,
                &format!("v2/torrent-sessions/{}/first-frame", remote.viewer),
                Some(&json!({})),
                None,
                Duration::from_secs(5),
            )
            .await;
        match outcome {
            Err("playback_starting")
                if Instant::now() < deadline && !entry.cancelled.load(Ordering::Acquire) =>
            {
                tokio::time::sleep(FIRST_FRAME_POLL).await;
            }
            outcome => return outcome.map(|_| ()),
        }
    }
}
fn refresh_grant(app: &App, entry: &Entry) {
    app.refresh_stream(&entry.scope, entry.lease.session_id.as_deref(), &entry.stream_id);
}

pub(crate) async fn renew(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(id): Path<String>,
    request: axum::extract::Request,
) -> Result<Json<Value>, Error> {
    let body = control_body(request, buffering::HEARTBEAT_BODY_LIMIT).await?;
    let entry = app.gateway_playbacks.snapshot(&id, &lease)?;
    let stats = match buffering::parse(&body) {
        Some(buffering::HeartbeatBody::Empty) => None,
        Some(buffering::HeartbeatBody::EmptyObject)
            if entry.state.lock().unwrap().native.is_none() =>
        {
            None
        }
        Some(buffering::HeartbeatBody::Buffering(stats)) => Some(stats),
        _ => return Err(Error::Code("invalid_playback_request")),
    };
    if let Err(error) = validate_entry(&app, &entry).await {
        if let Some(remote) = end(&entry, "expired", Some(error.clone())) {
            release_remote(&remote).await;
        }
        cancel_gateway_preparation(&entry).await;
        return Err(error);
    }
    if entry.state.lock().unwrap().native.is_some() {
        let renewed = (|| -> Result<(), Error> {
            let db = app.db.lock().unwrap();
            lease.validate(&db)?;
            validate_source(&db, &entry.proof)?;
            let mut state = entry.state.lock().unwrap();
            if entry.cancelled.load(Ordering::Acquire) || expired(&state) {
                return Err(Error::Code("playback_expired"));
            }
            let now = util::now() as u64;
            let native = state.native.as_mut().unwrap();
            if now < native.last_server_time {
                return Err(Error::Code("playback_expired"));
            }
            let next_expiry = now
                .checked_add(60)
                .filter(|n| *n <= 9007199254740)
                .ok_or(Error::Code("playback_expired"))?;
            if let Some(grant) = native.grant.as_mut() {
                let scope = native_scope(&lease)?;
                grant.renew(now, next_expiry, &scope)?;
            }
            native.expires_at = next_expiry;
            native.last_server_time = now;
            state.touch();
            Ok(())
        })();
        if let Err(error) = renewed {
            end(&entry, "expired", Some(error.clone()));
            return Err(error);
        }
        refresh_grant(&app, &entry);
        let (value, audio_codec) = response_with(&entry, stats.as_ref());
        if let Some(codec) = audio_codec {
            codec.report().await;
        }
        return Ok(Json(value));
    }
    entry.state.lock().unwrap().touch();
    let remote = entry.state.lock().unwrap().remote.clone();
    if let Some(Remote { target, viewer, .. }) = remote {
        let renewal = app
            .gateway_client
            .request(
                &target.gateway.endpoint,
                target.key.expose(),
                reqwest::Method::POST,
                &format!("v1/sessions/{viewer}/renew"),
                None,
                None,
                Duration::from_secs(5),
            )
            .await;
        let value = match renewal {
            Ok(value) => value,
            // A viewer the gateway no longer renews answers without its reason; the session
            // itself still carries the failure the job recorded.
            Err(error) => {
                let Some(reason) = ended_session_reason(&app, &target, &viewer).await else {
                    return Err(Error::Code(error));
                };
                if let Some(remote) = terminate(&entry, "failed", Some(reason)) {
                    release_remote(&remote).await;
                }
                return Err(Error::Code(reason));
            }
        };
        let remote = protocol::Session::parse(value)?;
        if remote.id != viewer {
            return Err(Error::Code("gateway_protocol_invalid"));
        }
        if !remote.live() || remote.expires_at <= util::now() as u64 {
            let failure = remote.failure();
            if let Some(remote) = terminate(&entry, "failed", Some(failure)) {
                release_remote(&remote).await;
            }
            return Err(Error::Code(failure));
        }
        {
            let mut state = entry.state.lock().unwrap();
            if let Some(current) = state.remote.as_mut() {
                if current.viewer == viewer {
                    current.expires_at = remote.expires_at;
                }
            }
        }
        validate_entry(&app, &entry).await?;
    }
    entry.state.lock().unwrap().touch();
    let retained = entry.state.lock().unwrap().retained_subtitles.clone();
    app.subtitle_selections.keep_alive(&retained, &lease)?;
    refresh_grant(&app, &entry);
    Ok(Json(response_with(&entry, stats.as_ref()).0))
}
pub(crate) async fn stop(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(id): Path<String>,
    request: axum::extract::Request,
) -> Result<Json<Value>, Error> {
    control_body(request, 0).await?;
    let entry = match app.gateway_playbacks.snapshot(&id, &lease) {
        Ok(entry) => entry,
        Err(_) => {
            lease.validate(&app.db.lock().unwrap())?;
            return Ok(Json(json!({"ok":true})));
        }
    };
    release_playback(&app, &lease, &entry).await?;
    Ok(Json(json!({"ok":true})))
}
async fn release_playback(
    app: &App,
    lease: &ResourceLease,
    entry: &Arc<Entry>,
) -> Result<(), Error> {
    let remote = {
        let _gate = app.gateway_playbacks.request_gate.lock().unwrap();
        let db = app.db.lock().unwrap();
        lease.validate(&db)?;
        db.execute("UPDATE playback_request_authority SET cancelled=1 WHERE session_id=?1 AND request_id=?2",params![lease.session_id,entry.request_id]).map_err(|_| Error::Code("provider_storage_unavailable"))?;
        terminate(entry, "released", None)
    };
    if let Some(remote) = remote {
        release_remote(&remote).await;
    }
    cancel_gateway_preparation(entry).await;
    Ok(())
}
pub(crate) async fn promote(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(id): Path<String>,
    request: axum::extract::Request,
) -> Result<(StatusCode, Json<Value>), Error> {
    let body = control_body(request, 256).await?;
    let intent = if body.is_empty() {
        viewing::Promote::default()
    } else {
        serde_json::from_slice::<Option<viewing::Promote>>(&body)
            .map_err(|_| Error::Code("invalid_playback_request"))?
            .unwrap_or_default()
    };
    if !intent.valid() {
        return Err(Error::Code("invalid_playback_request"));
    }
    let entry = app.gateway_playbacks.snapshot(&id, &lease)?;
    validate_entry(&app, &entry).await?;
    if entry.state.lock().unwrap().prepared.is_none() {
        return Ok((StatusCode::OK, Json(response(&entry))));
    }
    if let Some(outgoing) = intent.replaces.filter(|outgoing| *outgoing != entry.id) {
        if let Ok(outgoing) = app.gateway_playbacks.snapshot(&outgoing, &lease) {
            release_playback(&app, &lease, &outgoing).await?;
        }
    }
    let prepared = {
        let mut state = entry.state.lock().unwrap();
        if state.status != "prepared" || entry.cancelled.load(Ordering::Acquire) {
            None
        } else {
            let prepared = state.prepared.take();
            if prepared.is_some() {
                state.status = "starting";
                state.touch();
            }
            prepared
        }
    };
    let Some(prepared) = prepared else {
        return Ok((StatusCode::OK, Json(response(&entry))));
    };
    validate(&prepared.request)?;
    tracing::info!(session_tag = %super::diagnostics::tag(&entry.id), direct = prepared.direct == Direct::First, position_seconds = prepared.request.position, "Playback admission accepted");
    schedule_preparation(
        app,
        entry.clone(),
        prepared.source,
        prepared.request,
        prepared.direct,
        prepared.native_candidate,
    );
    Ok((StatusCode::ACCEPTED, Json(response(&entry))))
}

pub(crate) async fn support(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    request: axum::extract::Request,
) -> Result<Json<Value>, Error> {
    support_version(app, lease, request, 1).await
}

pub(crate) async fn runtime_support(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    request: axum::extract::Request,
) -> Result<Json<Value>, Error> {
    support_version(app, lease, request, 2).await
}

async fn support_version(
    app: App,
    lease: ResourceLease,
    request: axum::extract::Request,
    version: u32,
) -> Result<Json<Value>, Error> {
    control_body(request, 0).await?;
    tokio::task::spawn_blocking(move || {
        let app = app.with_lease(lease.clone());
        let db = app
            .db
            .lock()
            .map_err(|_| Error::Code("provider_storage_unavailable"))?;
        lease.validate(&db)?;
        app.require_media(&db)?;
        let scope = App::scoped_key(&lease.principal);
        let session = lease
            .session_id
            .clone()
            .ok_or(Error::Code("playback_expired"))?;
        let negotiated = if version == 1 {
            &app.gateway_playbacks.negotiated
        } else {
            &app.gateway_playbacks.runtime_negotiated
        };
        negotiated.lock().unwrap().insert((scope, session));
        Ok(Json(
            json!({"version":version,"native_torrent_versions":[version]}),
        ))
    })
    .await
    .map_err(|_| Error::Code("provider_storage_unavailable"))?
}

pub(crate) async fn control_deadline(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let path = request.uri().path();
    if !(path.starts_with("/playback")
        || path.starts_with("/api/playback")
        || path.ends_with("/torrent-runtime-protocol"))
    {
        return next.run(request).await;
    }
    let seconds =
        if path.ends_with("playback-protocol") || path.ends_with("torrent-runtime-protocol") {
            5
        } else if path.ends_with("/subtitles") {
            20
        } else {
            10
        };
    let mut response =
        match tokio::time::timeout(Duration::from_secs(seconds), next.run(request)).await {
            Ok(response) => response,
            Err(_) => Error::Code("playback_control_timeout").into_response(),
        };
    response.headers_mut().insert(
        "cache-control",
        axum::http::HeaderValue::from_static("no-store"),
    );
    response
}

#[cfg(test)]
#[path = "playback_native_tests.rs"]
mod native_tests;
#[cfg(test)]
#[path = "playback_download_tests.rs"]
mod download_tests;
