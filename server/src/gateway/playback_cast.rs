use super::*;
use axum::{
    extract::Query,
    http::{header, Method},
    response::{IntoResponse, Response},
};
use std::sync::OnceLock;

pub(crate) const NAMESPACE: &str = "urn:x-cast:org.viptv.cast";
pub(crate) const RECEIVER_PATH: &str = "/cast/receiver/";
const ARTWORK_WINDOW: u64 = 6 * 3600;
const ARTWORK_BYTES: usize = 4 * 1024 * 1024;
const VIDEO_CODECS: [&str; 4] = ["h264", "hevc", "vp9", "av1"];
const AUDIO_CODECS: [&str; 3] = ["aac", "ac3", "eac3"];
const CONTAINERS: [&str; 5] = ["hls_fmp4", "hls_ts", "mp4", "dash", "mkv"];
const TEXT_FORMATS: [&str; 4] = ["webvtt", "ttml", "cea608", "cea708"];
const HDR: [&str; 3] = ["hdr10", "hlg", "dolby_vision"];

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ClientKind {
    CastReceiver,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct VideoFact {
    codec: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    max_width: Option<u32>,
    max_height: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    max_level: Option<u32>,
    #[serde(default)]
    ten_bit: bool,
    #[serde(default)]
    hdr: Vec<String>,
}

impl VideoFact {
    pub(super) fn codec(&self) -> &str {
        &self.codec
    }

    pub(super) fn max_height(&self) -> u32 {
        self.max_height
    }

    pub(super) fn max_level(&self) -> Option<u32> {
        self.max_level
    }

    pub(super) fn ten_bit(&self) -> bool {
        self.ten_bit
    }

    pub(super) fn hdr(&self) -> &[String] {
        &self.hdr
    }
}

#[derive(Serialize)]
struct ReceiverPayload<'a> {
    ten_bit: bool,
    hdr: bool,
    video: Vec<ReceiverVideoPayload<'a>>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    demuxed_audio: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    hls_ts_only: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    eac3_channels: Option<u32>,
}

#[derive(Serialize)]
struct ReceiverVideoPayload<'a> {
    codec: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_width: Option<u32>,
    max_height: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_level: Option<u32>,
    ten_bit: bool,
    hdr: bool,
    #[serde(skip_serializing_if = "<[String]>::is_empty")]
    hdr_formats: &'a [String],
}

pub(super) fn default_platform() -> Platform {
    Platform::CastReceiver
}

fn known(values: &[String], allowed: &[&str]) -> bool {
    values.len() <= 8 && values.iter().all(|value| allowed.contains(&value.as_str()))
}

fn unique(values: &[String]) -> bool {
    let mut seen = HashSet::with_capacity(values.len());
    values.iter().all(|value| seen.insert(value.as_str()))
}

fn valid_video(video: &[VideoFact]) -> bool {
    if video.is_empty() || video.len() > 8 {
        return false;
    }
    let mut seen_codecs = HashSet::with_capacity(video.len());
    video.iter().all(|fact| {
        VIDEO_CODECS.contains(&fact.codec.as_str())
            && seen_codecs.insert(fact.codec.as_str())
            && (144..=4320).contains(&fact.max_height)
            && fact.max_width.is_none_or(|width| (2..=16384).contains(&width))
            && fact.max_level.is_none_or(|level| (10..=255).contains(&level))
            && known(&fact.hdr, &HDR)
            && unique(&fact.hdr)
            && (fact.hdr.is_empty() || fact.ten_bit)
    })
}

fn derived_dimensions(video: &[VideoFact]) -> (u32, u32) {
    let height = video.iter().map(|fact| fact.max_height).max().unwrap_or(1080);
    let width = video
        .iter()
        .map(|fact| fact.max_width.unwrap_or_else(|| fact.max_height.div_ceil(9) * 16))
        .max()
        .unwrap_or_else(|| height.div_ceil(9) * 16);
    (width, height)
}

pub(super) fn normalize(request: &mut Start) -> Result<bool, Error> {
    let invalid = || Error::Code("invalid_playback_request");
    let client = &mut request.client;
    let cast = client.kind == Some(ClientKind::CastReceiver);
    if cast != matches!(client.platform, Platform::CastReceiver) {
        return Err(invalid());
    }
    if !cast {
        if client.containers.is_empty() && client.video.is_empty() && client.text_formats.is_empty() {
            return Ok(false);
        }
        if !known(&client.containers, &CONTAINERS)
            || !known(&client.text_formats, &TEXT_FORMATS)
            || !valid_video(&client.video)
        {
            return Err(invalid());
        }
        for fact in &client.video {
            if !client.video_codecs.iter().any(|codec| codec == &fact.codec) {
                client.video_codecs.push(fact.codec.clone());
            }
        }
        let (width, height) = derived_dimensions(&client.video);
        if client.max_height == 0 {
            client.max_height = height;
        }
        if client.max_width == 0 {
            client.max_width = width;
        }
        return Ok(false);
    }
    if !client.containers.iter().any(|c| c.starts_with("hls_"))
        || !known(&client.containers, &CONTAINERS)
        || !known(&client.text_formats, &TEXT_FORMATS)
        || !valid_video(&client.video)
        || client.audio_codecs.len() > 16
        || client.native_torrent.is_some()
        || request.purpose != Purpose::Playback
    {
        return Err(invalid());
    }
    let video: Vec<String> = VIDEO_CODECS
        .iter()
        .filter(|codec| client.video.iter().any(|fact| fact.codec == **codec))
        .map(|codec| (*codec).to_owned())
        .collect();
    if video.first().map(String::as_str) != Some("h264") {
        return Err(Error::Code("delivery_unsupported"));
    }
    let audio: Vec<String> = AUDIO_CODECS
        .iter()
        .filter(|codec| client.audio_codecs.iter().any(|reported| reported == *codec))
        .map(|codec| (*codec).to_owned())
        .collect();
    if audio.first().map(String::as_str) != Some("aac") {
        return Err(Error::Code("delivery_unsupported"));
    }
    let (width, height) = derived_dimensions(&client.video);
    client.video_codecs = video;
    client.audio_codecs = audio;
    client.max_height = height;
    client.max_width = width;
    client.can_play_direct = false;
    client.supports_required_audio_index = false;
    request.force_gateway = true;
    Ok(true)
}

pub(super) fn supports_dolby_vision(client: &Facts) -> bool {
    client.video.iter().any(|fact| {
        fact.hdr
            .iter()
            .any(|hdr| hdr.eq_ignore_ascii_case("dolby_vision"))
    })
}

pub(super) fn bounded_h264_dimensions(client: &Facts) -> (u32, u32) {
    let (width, height) = client
        .video
        .iter()
        .find(|fact| fact.codec == "h264")
        .map(|fact| derived_dimensions(std::slice::from_ref(fact)))
        .unwrap_or((1920, 1080));
    (client.max_width.min(width).min(1920), client.max_height.min(height).min(1080))
}

pub(super) fn supports_h264_encode(client: &Facts) -> bool {
    client
        .video
        .iter()
        .find(|fact| fact.codec == "h264")
        .and_then(|fact| fact.max_level)
        .is_none_or(|level| level >= 40)
}

pub(super) fn receiver(client: &Facts, demuxed_audio: bool, allow_hls_ts: bool) -> Option<Value> {
    let hls_ts_only = client.video.is_empty() || !client.containers.iter().any(|c| c == "hls_fmp4");
    if hls_ts_only && !allow_hls_ts {
        return None;
    }
    let ten_bit = client.video.iter().any(|fact| fact.ten_bit);
    let hdr = client
        .video
        .iter()
        .any(|fact| fact.ten_bit && !fact.hdr.is_empty());
    let mut video: Vec<_> = client
        .video
        .iter()
        .map(|fact| ReceiverVideoPayload {
            codec: &fact.codec,
            max_width: fact.max_width,
            max_height: fact.max_height,
            max_level: fact.max_level,
            ten_bit: fact.ten_bit,
            hdr: fact.ten_bit && !fact.hdr.is_empty(),
            hdr_formats: &fact.hdr,
        })
        .collect();
    if video.is_empty() {
        let (width, height) = bounded_h264_dimensions(client);
        video.push(ReceiverVideoPayload {
            codec: "h264",
            max_width: Some(width),
            max_height: height,
            max_level: Some(41),
            ten_bit: false,
            hdr: false,
            hdr_formats: &[],
        });
    }
    let eac3_channels = client
        .eac3_channels
        .filter(|channels| (1..=8).contains(channels));
    serde_json::to_value(ReceiverPayload {
        ten_bit,
        hdr,
        video,
        demuxed_audio: demuxed_audio && !hls_ts_only,
        hls_ts_only,
        eac3_channels,
    })
    .ok()
}

pub(super) fn core_facts(fields: &mut serde_json::Map<String, Value>) {
    for field in [
        "kind",
        "containers",
        "video",
        "text_formats",
        "hdr_mode",
        "eac3_channels",
    ] {
        fields.remove(field);
    }
    if matches!(
        fields.get("platform").and_then(Value::as_str),
        Some("cast_receiver" | "ios")
    ) {
        fields.insert("platform".into(), json!("web"));
    }
}

pub(super) fn issue(registry: &Registry, playback_id: &str) -> String {
    let raw = crate::auth::token();
    registry
        .casts
        .lock()
        .unwrap()
        .insert(digest(&raw), playback_id.to_owned());
    raw
}

fn digest(raw: &str) -> [u8; 32] {
    Sha256::digest(raw.as_bytes()).into()
}

pub(super) fn forget_stale(registry: &Registry) {
    let entries = registry.entries.lock().unwrap();
    registry.casts.lock().unwrap().retain(|_, id| {
        entries
            .get(id)
            .is_some_and(|entry| holds_lease(entry.state.lock().unwrap().status))
    });
}

#[derive(Clone)]
pub(crate) struct CastAccess {
    pub(crate) playback_id: String,
    pub(crate) lease: ResourceLease,
    profile: Option<i64>,
    live: bool,
    title: Option<viptv_engine::identity::MediaIdentity>,
    media_id: Option<String>,
}

pub(crate) fn credential(headers: &axum::http::HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Cast ")
        .map(str::trim)
}

pub(crate) fn access(app: &App, raw: &str) -> Option<CastAccess> {
    if raw.is_empty() || raw.len() > 128 {
        return None;
    }
    let registry = &app.gateway_playbacks;
    let id = registry.casts.lock().unwrap().get(&digest(raw)).cloned()?;
    let entry = registry.entries.lock().unwrap().get(&id).cloned()?;
    if entry.cancelled.load(Ordering::Acquire) || !holds_lease(entry.state.lock().unwrap().status) {
        return None;
    }
    let crate::auth::Principal::Account { profile_id, .. } = entry.lease.principal;
    Some(CastAccess {
        playback_id: entry.id.clone(),
        lease: entry.lease.clone(),
        profile: profile_id,
        live: entry.live,
        title: entry.proof.metadata_proof.as_ref().map(|proof| proof.card.identity.clone()),
        media_id: entry.proof.media_id.clone(),
    })
}

impl CastAccess {
    pub(crate) fn allows(&self, method: &Method, path: &str) -> bool {
        let segments: Vec<&str> = path.trim_matches('/').split('/').collect();
        match (method, segments.as_slice()) {
            (&Method::POST, ["playback", id, "heartbeat" | "first-frame"]) | (&Method::DELETE, ["playback", id]) => {
                *id == self.playback_id
            }
            (&Method::PUT, ["profiles", profile, "progress"]) => {
                !self.live && self.profile.is_some_and(|own| profile.parse() == Ok(own))
            }
            _ => false,
        }
    }

    pub(crate) fn allows_progress(&self, profile: i64, identity: &viptv_engine::identity::MediaIdentity) -> bool {
        if self.live || self.profile != Some(profile) {
            return false;
        }
        match &self.title {
            Some(title) => title.id == identity.id && title.episode == identity.episode,
            None => self.media_id.as_deref() == Some(identity.id.as_str()),
        }
    }
}

pub(super) fn hls_segment_format(entry: &Entry, value: &Value) -> &'static str {
    let live_captions = entry.live
        && value
            .get("delivery")
            .and_then(|delivery| delivery.get("selected_subtitle"))
            .is_some_and(|subtitle| !subtitle.is_null());
    if entry.cast_hls_fmp4 && !live_captions {
        "fmp4"
    } else {
        "ts"
    }
}

pub(super) fn admission(entry: &Entry, mut value: Value) -> Value {
    if let Some(token) = &entry.cast_token {
        value["cast_token"] = json!(token);
        value["cast_artwork"] = artwork_links(&entry.id, util::now() as u64 + ARTWORK_WINDOW);
        value["hls_segment_format"] = json!(hls_segment_format(entry, &value));
        let offset = value
            .get("delivery")
            .and_then(|delivery| delivery.get("timeline_offset_seconds"))
            .and_then(Value::as_f64)
            .unwrap_or(entry.requested_position);
        if !entry.live && offset.is_finite() && offset > 0.0 {
            value["timeline_offset_seconds"] = json!(offset);
        }
    }
    value
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Slot {
    Poster,
    Landscape,
    Logo,
}
impl Slot {
    const ALL: [Self; 3] = [Self::Poster, Self::Landscape, Self::Logo];
    fn name(self) -> &'static str {
        match self {
            Self::Poster => "poster",
            Self::Landscape => "landscape",
            Self::Logo => "logo",
        }
    }
    fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|slot| slot.name() == value)
    }
}

fn key() -> &'static [u8; 32] {
    static KEY: OnceLock<[u8; 32]> = OnceLock::new();
    KEY.get_or_init(|| {
        let mut key = [0u8; 32];
        key[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
        key[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
        key
    })
}

fn signature(id: &str, slot: Slot, expires: u64) -> String {
    let mut inner = Sha256::new();
    inner.update(key().map(|b| b ^ 0x36));
    inner.update(format!("{id}\n{}\n{expires}", slot.name()).as_bytes());
    let mut outer = Sha256::new();
    outer.update(key().map(|b| b ^ 0x5c));
    outer.update(inner.finalize());
    format!("{:x}", outer.finalize())
}

fn artwork_links(id: &str, expires: u64) -> Value {
    Slot::ALL
        .into_iter()
        .map(|slot| {
            (
                slot.name().to_owned(),
                json!(format!(
                    "/api/cast/artwork/{id}/{}?exp={expires}&sig={}",
                    slot.name(),
                    signature(id, slot, expires)
                )),
            )
        })
        .collect::<serde_json::Map<_, _>>()
        .into()
}

#[derive(Deserialize)]
pub(crate) struct Signed {
    exp: u64,
    sig: String,
}

pub(crate) async fn artwork(
    State(app): State<App>,
    Path((id, slot)): Path<(String, String)>,
    query: Option<Query<Signed>>,
) -> Response {
    let missing = || (StatusCode::NOT_FOUND, [(header::CACHE_CONTROL, "no-store")]).into_response();
    let (Some(slot), Some(Query(signed))) = (Slot::parse(&slot), query) else {
        return missing();
    };
    if signed.exp <= util::now() as u64
        || !crate::auth::constant_eq(&signed.sig, &signature(&id, slot, signed.exp))
    {
        return missing();
    }
    let Some(entry) = app.gateway_playbacks.entries.lock().unwrap().get(&id).cloned() else {
        return missing();
    };
    if entry.cast_token.is_none() || !holds_lease(entry.state.lock().unwrap().status) {
        return missing();
    }
    let Some(url) = artwork_source(&app, &entry, slot).await else {
        return missing();
    };
    match fetch_image(&app, &url).await {
        Some((bytes, content_type)) => (
            [
                (header::CONTENT_TYPE, content_type),
                (header::CACHE_CONTROL, "private, max-age=3600".to_owned()),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
                (header::CONTENT_SECURITY_POLICY, "default-src 'none'; sandbox".to_owned()),
            ],
            bytes,
        )
            .into_response(),
        None => missing(),
    }
}

async fn artwork_source(app: &App, entry: &Entry, slot: Slot) -> Option<String> {
    if let Some(card) = entry.proof.metadata_proof.as_ref().map(|proof| &proof.card) {
        return match slot {
            Slot::Poster => card.poster.clone(),
            Slot::Landscape => card.landscape.clone(),
            Slot::Logo => card.logo.clone(),
        };
    }
    let channel = entry.proof.live_channel_id.clone().filter(|_| slot == Slot::Logo)?;
    let database = app.db.clone();
    tokio::task::spawn_blocking(move || {
        database
            .lock()
            .ok()?
            .query_row("SELECT logo FROM provider_live WHERE id=?1", [channel], |row| {
                row.get::<_, Option<String>>(0)
            })
            .optional()
            .ok()
            .flatten()
            .flatten()
    })
    .await
    .ok()
    .flatten()
}

async fn fetch_image(app: &App, url: &str) -> Option<(Vec<u8>, String)> {
    if let Some(image) = crate::images::descriptor_for(url) {
        return crate::images::bytes(app, image).await;
    }
    let target = url::Url::parse(url).ok()?;
    let response = crate::source_http::bytes_with_content_type(
        target,
        ARTWORK_BYTES,
        Duration::from_secs(6),
        app.addons.fixture_transport(),
        true,
    )
    .await
    .ok()?;
    let content_type = response
        .content_type
        .filter(|value| value.starts_with("image/") && !value.contains("svg"))?;
    Some((response.body.to_vec(), content_type))
}

pub(crate) fn bootstrap() -> Value {
    configuration(std::env::var("VIPTV_CAST_APP_ID").ok())
}

fn configuration(app_id: Option<String>) -> Value {
    let app_id = app_id.map(|value| value.trim().to_owned()).filter(|value| {
        (1..=32).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_alphanumeric())
    });
    json!({"app_id":app_id,"receiver_path":RECEIVER_PATH,"namespace":NAMESPACE})
}

#[cfg(test)]
mod tests {
    use super::*;
    use viptv_engine::identity::MediaIdentity;

    fn identity(id: &str) -> MediaIdentity {
        serde_json::from_value(json!({"id":id,"kind":"movie","ids":[],"episode":null,"edition":null})).unwrap()
    }

    fn access(live: bool, title: Option<&str>, media_id: Option<&str>) -> CastAccess {
        CastAccess {
            playback_id: "lease-a".into(),
            lease: ResourceLease {
                policy_revision: 0,
                principal: crate::auth::Principal::Account { account_id: 1, role: "owner".into(), profile_id: Some(1), session_id: Some("s1".into()) },
                session_id: Some("s1".into()),
            },
            profile: Some(1),
            live,
            title: title.map(identity),
            media_id: media_id.map(str::to_owned),
        }
    }

    #[test]
    fn progress_is_limited_to_the_cast_title_and_profile() {
        let movie = access(false, Some("tt1"), None);
        assert!(movie.allows_progress(1, &identity("tt1")));
        assert!(!movie.allows_progress(1, &identity("tt2")));
        assert!(!movie.allows_progress(2, &identity("tt1")));
        assert!(access(false, None, Some("legacy:1")).allows_progress(1, &identity("legacy:1")));
        assert!(!access(false, None, None).allows_progress(1, &identity("")));
        assert!(!access(true, Some("tt1"), None).allows_progress(1, &identity("tt1")));
        assert!(movie.allows(&Method::PUT, "/profiles/1/progress"));
        assert!(!movie.allows(&Method::PUT, "/profiles/2/progress"));
        assert!(!access(true, None, None).allows(&Method::PUT, "/profiles/1/progress"));
        assert!(movie.allows(&Method::POST, "/playback/lease-a/heartbeat"));
        assert!(movie.allows(&Method::DELETE, "/playback/lease-a"));
        assert!(!movie.allows(&Method::GET, "/playback/lease-a"));
        assert!(!movie.allows(&Method::POST, "/playback/lease-b/first-frame"));
    }

    #[test]
    fn the_app_id_is_configuration_and_never_a_default() {
        assert_eq!(configuration(None)["app_id"], Value::Null);
        assert_eq!(configuration(Some(" ".into()))["app_id"], Value::Null);
        assert_eq!(configuration(Some("A1B2/C3".into()))["app_id"], Value::Null);
        assert_eq!(configuration(Some(" 1A2B3C4D ".into()))["app_id"], "1A2B3C4D");
        assert_eq!(configuration(None)["receiver_path"], "/cast/receiver/");
    }
}
