use super::*;

pub(crate) type ApiResult = Result<axum::Json<Value>, ApiError>;
// Share Tokio's blocking task implementation across database operations with the same result type.
#[track_caller]
pub(crate) fn spawn_blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> tokio::task::JoinHandle<T> {
    let work: Box<dyn FnOnce() -> T + Send> = Box::new(work);
    tokio::task::spawn_blocking(work)
}

pub(crate) async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError> {
    spawn_blocking(work).await.map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Database worker stopped".into(),
        )
    })?
}
#[derive(Clone, Debug)]
pub struct ApiError(pub StatusCode, pub String);
pub(crate) const MSG_PROFILE_REQUIRED: &str = "Profile selection required";
pub(crate) const MSG_RESUME_RATE_LIMITED: &str =
    "Too many resume lookups. Wait before trying again.";
pub(crate) const MSG_PARENT_REQUIRED: &str = "Parent PIN required";
pub(crate) const MSG_PARENT_PIN_INVALID: &str = "Incorrect parent PIN";
pub(crate) const MSG_LEAVE_PIN_REQUIRED: &str = "Profile PIN required";
pub(crate) const MSG_LEAVE_PIN_INVALID: &str = "Incorrect profile PIN";
pub(crate) const MSG_PIN_LOCKED: &str = "Too many PIN attempts. Try again in five minutes";
pub(crate) const MSG_PROFILE_POLICY_CHANGED: &str = "Profile policy changed";
pub(crate) const MSG_AUTHORIZATION_PENDING: &str = "authorization_pending";
pub(crate) const MSG_ACCESS_DENIED: &str = "access_denied";
pub(crate) const MSG_EXPIRED_TOKEN: &str = "expired_token";
pub(crate) const MSG_PASSWORD_INCORRECT: &str = "That password is not correct.";
pub(crate) const MSG_PASSWORD_TOO_SHORT: &str =
    "New password must contain at least 12 characters";
pub(crate) const MSG_ACCOUNT_DELETE_REJECTED: &str = "The username or password is not correct.";
pub(crate) const MSG_PARENT_PIN_INCORRECT: &str = "The parent PIN is not correct.";
pub(crate) const MSG_LAST_OWNER: &str =
    "Other accounts still need an owner. Have them delete their accounts first.";
pub(crate) const MSG_ACCOUNT_CHANGED: &str = "This account changed. Try again.";
pub(crate) const MSG_ACCOUNT_SESSION_REQUIRED: &str =
    "Manage account settings from an account session, not a paired TV.";
pub(crate) const MSG_OWNER_REQUIRED: &str =
    "Only the server owner can manage accounts and devices.";
pub(crate) const MSG_LIVE_PLAYLIST_TOO_LARGE: &str =
    "This live playlist is too large to load.";
pub(crate) const MSG_SHARE_OWNER_REQUIRED: &str =
    "Only the server owner can share a gateway with all accounts.";
pub(crate) const MSG_DEVICE_NOT_FOUND: &str = "This device is unavailable.";
pub(crate) const MSG_LIVE_CHANNEL_NOT_FOUND: &str = "This channel is no longer available.";
pub(crate) const MSG_LIVE_CHANNELS_WARMING: &str = "Live channels are still loading. Try again in a moment.";
pub(crate) const MSG_STEP_UP_REQUIRED: &str = "Confirm it's you to continue.";
pub(crate) const MSG_PASSKEY_ONLY: &str = "This account signs in with a passkey.";
pub(crate) const MSG_USERNAME_TAKEN: &str = "That username is unavailable. Choose another.";
pub(crate) const MSG_REGISTRATION_DISABLED: &str = "This server isn't accepting new accounts.";
pub(crate) const MSG_PASSKEY_REQUIRED: &str = "Add a passkey first.";
pub(crate) const MSG_RECOVERY_CODE_REQUIRED: &str = "Make a recovery code first.";
pub(crate) const MSG_LAST_PASSKEY_REQUIRED: &str =
    "Turn off passkey-only sign-in to remove your last passkey.";
pub(crate) const MSG_PASSKEY_LIMIT_REACHED: &str =
    "You have 20 passkeys, the most an account can have. Remove one to add another.";
pub(crate) const MSG_PASSKEY_ALREADY_REGISTERED: &str =
    "This device already has a passkey for your account.";
pub(crate) const MSG_PASSKEY_NOT_FOUND: &str = "This passkey isn't registered on this server.";
pub(crate) const MSG_CHALLENGE_EXPIRED: &str = "This challenge expired. Try again.";
pub(crate) const MSG_INVALID_CHALLENGE: &str = "Invalid or expired challenge.";
pub(crate) const MSG_INVALID_PASSKEY_NAME: &str = "Enter a passkey name up to 64 characters.";
pub(crate) const MSG_PASSKEY_VERIFICATION_FAILED: &str =
    "That passkey didn't work. Try again or use another.";
pub(crate) const MSG_WEBAUTHN_NOT_CONFIGURED: &str =
    "Passkeys are not configured for this server origin.";
pub(crate) const MSG_NAME_REQUIRED: &str = "Enter a display name.";
pub(crate) const MSG_NAME_TOO_LONG: &str = "Use at most 80 characters.";
pub(crate) const MSG_USERNAME_REQUIRED: &str = "Enter a username.";
pub(crate) const MSG_USERNAME_INVALID: &str = "Use letters, numbers, or . _ - @ only.";
pub(crate) const MSG_USERNAME_TOO_LONG: &str = "Use at most 80 characters.";
pub(crate) const MSG_USERNAME_TAKEN_EDIT: &str = "That username is taken.";
pub(crate) const MSG_USERNAME_CHANGE_LIMITED: &str =
    "You've changed your username recently. Try again tomorrow.";
pub(crate) const CODE_ACCOUNT_DELETE_REJECTED: &str = "account_delete_rejected";
pub(crate) const CODE_PARENT_PIN_INCORRECT: &str = "parent_pin_incorrect";
pub(crate) const CODE_LAST_OWNER: &str = "last_owner";
pub(crate) const CODE_ACCOUNT_SESSION_REQUIRED: &str = "account_session_required";
pub(crate) const CODE_OWNER_REQUIRED: &str = "owner_required";
pub(crate) const CODE_PASSWORD_INCORRECT: &str = "password_incorrect";
pub(crate) const CODE_PASSWORD_TOO_SHORT: &str = "password_too_short";
pub(crate) const CODE_STEP_UP_REQUIRED: &str = "step_up_required";
pub(crate) const CODE_PASSKEY_ONLY: &str = "passkey_only";
pub(crate) const CODE_PASSKEY_REQUIRED: &str = "passkey_required";
pub(crate) const CODE_RECOVERY_CODE_REQUIRED: &str = "recovery_code_required";
pub(crate) const CODE_LAST_PASSKEY_REQUIRED: &str = "last_passkey_required";
pub(crate) const CODE_PASSKEY_LIMIT_REACHED: &str = "passkey_limit_reached";
pub(crate) const CODE_PASSKEY_ALREADY_REGISTERED: &str = "passkey_already_registered";
pub(crate) const CODE_PASSKEY_NOT_FOUND: &str = "passkey_not_found";
pub(crate) const CODE_CHALLENGE_EXPIRED: &str = "challenge_expired";
pub(crate) const CODE_INVALID_CHALLENGE: &str = "invalid_challenge";
pub(crate) const CODE_INVALID_PASSKEY_NAME: &str = "invalid_passkey_name";
pub(crate) const CODE_PASSKEY_VERIFICATION_FAILED: &str = "passkey_verification_failed";
pub(crate) const CODE_WEBAUTHN_NOT_CONFIGURED: &str = "webauthn_not_configured";
pub(crate) const CODE_USERNAME_TAKEN: &str = "username_taken";
pub(crate) const CODE_REGISTRATION_DISABLED: &str = "registration_disabled";
const STRUCTURED_PREFIX: &str = "\u{1f}";
impl ApiError {
    pub(crate) fn api_error_code(&self) -> Option<&'static str> {
        match self.1.as_str() {
            "Verified source mapping is unavailable for this title or episode" => {
                Some("metadata_mapping_unavailable")
            }
            "This title is no longer available." => Some("metadata_not_found"),
            MSG_DEVICE_NOT_FOUND => Some("device_not_found"),
            "Use 1 to 80 characters." => Some("device_name_invalid"),
            "Link Simkl for authenticated search"
            | "Enable search for this profile"
            | "Search is not configured for this profile" => Some("search_unavailable"),
            "client_update_required" => Some("client_update_required"),
            MSG_PROFILE_REQUIRED => Some("profile_required"),
            MSG_PARENT_REQUIRED => Some("parent_required"),
            MSG_PARENT_PIN_INVALID => Some("parent_pin_invalid"),
            MSG_LEAVE_PIN_REQUIRED => Some("leave_pin_required"),
            MSG_LEAVE_PIN_INVALID => Some("leave_pin_invalid"),
            MSG_PIN_LOCKED => Some("rate_limited"),
            MSG_PARENT_PIN_INCORRECT => Some(CODE_PARENT_PIN_INCORRECT),
            MSG_ACCOUNT_DELETE_REJECTED => Some(CODE_ACCOUNT_DELETE_REJECTED),
            MSG_LAST_OWNER => Some(CODE_LAST_OWNER),
            MSG_ACCOUNT_SESSION_REQUIRED => Some(CODE_ACCOUNT_SESSION_REQUIRED),
            MSG_OWNER_REQUIRED => Some(CODE_OWNER_REQUIRED),
            MSG_SHARE_OWNER_REQUIRED => Some(CODE_OWNER_REQUIRED),
            MSG_LIVE_PLAYLIST_TOO_LARGE => Some("live_playlist_too_large"),
            MSG_LIVE_CHANNEL_NOT_FOUND => Some("channel_not_found"),
            MSG_LIVE_CHANNELS_WARMING => Some("live_channels_warming"),
            MSG_PROFILE_POLICY_CHANGED => Some("profile_policy_changed"),
            MSG_AUTHORIZATION_PENDING => Some(MSG_AUTHORIZATION_PENDING),
            MSG_ACCESS_DENIED => Some(MSG_ACCESS_DENIED),
            MSG_EXPIRED_TOKEN => Some(MSG_EXPIRED_TOKEN),
            MSG_PASSWORD_INCORRECT => Some(CODE_PASSWORD_INCORRECT),
            MSG_PASSWORD_TOO_SHORT => Some(CODE_PASSWORD_TOO_SHORT),
            MSG_STEP_UP_REQUIRED => Some(CODE_STEP_UP_REQUIRED),
            MSG_PASSKEY_ONLY => Some(CODE_PASSKEY_ONLY),
            MSG_USERNAME_TAKEN => Some(CODE_USERNAME_TAKEN),
            MSG_REGISTRATION_DISABLED => Some(CODE_REGISTRATION_DISABLED),
            MSG_PASSKEY_REQUIRED => Some(CODE_PASSKEY_REQUIRED),
            MSG_RECOVERY_CODE_REQUIRED => Some(CODE_RECOVERY_CODE_REQUIRED),
            MSG_LAST_PASSKEY_REQUIRED => Some(CODE_LAST_PASSKEY_REQUIRED),
            MSG_PASSKEY_LIMIT_REACHED => Some(CODE_PASSKEY_LIMIT_REACHED),
            MSG_PASSKEY_ALREADY_REGISTERED => Some(CODE_PASSKEY_ALREADY_REGISTERED),
            MSG_PASSKEY_NOT_FOUND => Some(CODE_PASSKEY_NOT_FOUND),
            MSG_CHALLENGE_EXPIRED => Some(CODE_CHALLENGE_EXPIRED),
            MSG_INVALID_CHALLENGE => Some(CODE_INVALID_CHALLENGE),
            MSG_INVALID_PASSKEY_NAME => Some(CODE_INVALID_PASSKEY_NAME),
            MSG_PASSKEY_VERIFICATION_FAILED => Some(CODE_PASSKEY_VERIFICATION_FAILED),
            MSG_WEBAUTHN_NOT_CONFIGURED => Some(CODE_WEBAUTHN_NOT_CONFIGURED),
            MSG_NAME_REQUIRED => Some("name_required"),
            MSG_USERNAME_REQUIRED => Some("username_required"),
            MSG_USERNAME_INVALID => Some("username_invalid"),
            MSG_USERNAME_TAKEN_EDIT => Some(CODE_USERNAME_TAKEN),
            MSG_USERNAME_CHANGE_LIMITED => Some("username_change_limited"),
            "Provider connection limit reached" => Some("provider_connection_limit"),
            MSG_RESUME_RATE_LIMITED => Some("resume_rate_limited"),
            _ => None,
        }
    }

    pub(crate) fn is_structured(&self) -> bool {
        self.1.starts_with(STRUCTURED_PREFIX)
    }

    pub(crate) fn structured(status: StatusCode, body: Value) -> Self {
        ApiError(status, format!("{STRUCTURED_PREFIX}{}", body.to_string()))
    }

    pub(crate) fn title_needs_search(query: &str, kind: &str, season: Option<u32>) -> Self {
        let season = season.map(|season| json!(season)).unwrap_or(Value::Null);
        Self::structured(
            StatusCode::NOT_FOUND,
            json!({
                "error_code": "title_needs_search",
                "query": query,
                "type": kind,
                "season": season,
            }),
        )
    }
}
impl From<String> for ApiError {
    fn from(s: String) -> Self {
        let status = match s.as_str() {
            "client_update_required" => StatusCode::CONFLICT,
            "Provider connection limit reached" => StatusCode::TOO_MANY_REQUESTS,
            _ => StatusCode::BAD_REQUEST,
        };
        Self(status, s)
    }
}
impl From<&str> for ApiError {
    fn from(s: &str) -> Self {
        Self::from(s.to_owned())
    }
}
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        if let Some(payload) = self.1.strip_prefix(STRUCTURED_PREFIX) {
            let body: Value = serde_json::from_str(payload)
                .unwrap_or_else(|_| json!({"error": self.1}));
            return (self.0, axum::Json(body)).into_response();
        }
        let secret_code = match self.1.as_str() {
            "secret_store_not_configured" => Some("secret_store_not_configured"),
            "secret_key_unavailable" => Some("secret_key_unavailable"),
            "secret_authentication_failed" => Some("secret_authentication_failed"),
            "invalid_secret_envelope" => Some("invalid_secret_envelope"),
            "addon_encryption_required" => Some("addon_encryption_required"),
            "source_credentials_migration_required" => {
                Some("source_credentials_migration_required")
            }
            "addon_storage_unavailable" => Some("addon_storage_unavailable"),
            _ => None,
        };
        if let Some(code) = secret_code {
            return account_api::Error::Code(code).into_response();
        }
        let message = match self.api_error_code() {
            Some("client_update_required") => "Update VIPTV to use this server's current catalog and playback APIs.",
            Some("provider_connection_limit") => "This IPTV provider has reached its connection limit. Stop another stream or choose another provider.",
            _ => &self.1,
        };
        let mut body = json!({"error":message});
        if let Some(code) = self.api_error_code() {
            body["error_code"] = json!(code);
        }
        (self.0, axum::Json(body)).into_response()
    }
}

#[cfg(test)]
mod display_error_tests {
    use super::*;
    #[tokio::test]
    async fn capacity_errors_explain_recovery_without_conflating_rate_limits() {
        let response = ApiError::from("Provider connection limit reached").into_response();
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["error_code"], "provider_connection_limit");
        assert!(body["error"]
            .as_str()
            .unwrap()
            .contains("Stop another stream"));
        assert_eq!(
            ApiError(StatusCode::TOO_MANY_REQUESTS, "Too many requests".into()).api_error_code(),
            None
        );
    }
    #[tokio::test]
    async fn oversized_playlist_error_carries_a_distinct_code() {
        let response = ApiError::from(MSG_LIVE_PLAYLIST_TOO_LARGE).into_response();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["error_code"], "live_playlist_too_large");
        assert_eq!(body["error"], "This live playlist is too large to load.");
    }
}
pub(crate) fn db_error(_: rusqlite::Error) -> ApiError {
    ApiError(
        StatusCode::INTERNAL_SERVER_ERROR,
        "Database operation failed".into(),
    )
}
#[derive(Clone)]
pub struct App {
    pub db: Arc<Mutex<Connection>>,
    pub(crate) read_pool: db_pool::DbReadPool,
    pub(crate) caches: Arc<db_pool::ReadModelCaches>,
    pub(crate) session_activity: Arc<db_pool::SessionActivityBuffer>,
    pub addons: Addons,
    pub providers: ProviderService,
    pub(crate) secret_vault: Option<Arc<secret_store::Vault>>,
    #[cfg(feature = "vsources-runtime")]
    pub(crate) cloudflare: Option<Arc<viptv_engine::vsources_cloudflare::SolverChain>>,
    pub(crate) android_app: Option<Arc<android_links::AndroidApp>>,
    pub(crate) gateway_client: gateway::client::Client,
    pub(crate) direct_probe: Arc<gateway::direct_probe::Probe>,
    pub(crate) gateway_playbacks: Arc<gateway::playback::Registry>,
    pub(crate) playback_failure_limits: Arc<gateway::playback::rate::Limiter>,
    pub(crate) download_admission_limits: Arc<gateway::playback::rate::Limiter>,
    pub(crate) segment_lookup_limits: Arc<gateway::playback::rate::Limiter>,
    pub(crate) resume_lookup_limits: Arc<gateway::playback::rate::Limiter>,
    pub(crate) subtitle_selections: Arc<engine_v3::subtitles::Selections>,
    pub(crate) segments: Arc<engine_v3::segments::Service>,
    pub(crate) cross_ids: Arc<engine_v3::cross_ids::Service>,
    pub(crate) anime_filler: Arc<engine_v3::anime_filler::Service>,
    pub(crate) tmdb_keys: Arc<engine_v3::source_integrations::TmdbKeys>,
    pub(crate) simkl: Arc<simkl::Service>,
    pub(crate) images: Arc<images::Service>,
    pub(crate) stremio_import: Arc<stremio_import::Service>,
    pub(crate) jobs: Arc<Mutex<HashMap<String, Arc<Job>>>>,
    pub(crate) pin_cpu_gate: Arc<tokio::sync::Semaphore>,
    pub(crate) auth_cpu_gate: Arc<tokio::sync::Semaphore>,
    pub(crate) live_fetch_gates: Arc<engine_v3::live::FetchGates>,
    pub(crate) live_guide_fetches: Arc<engine_v3::live::GuideFetches>,
    pub(crate) live_cache: Arc<tokio::sync::Mutex<HashMap<String, engine_v3::live::Cache>>>,
    pub(crate) live_health_jobs: Arc<engine_v3::live::health::Jobs>,
    pub(crate) verified_cards: Arc<
        Mutex<
            HashMap<
                (String, u64, String, String, String, String),
                viptv_engine::presentation::Card,
            >,
        >,
    >,
    pub(crate) library_hydration: Arc<engine_v3::library::hydration::Jobs>,
    pub(crate) home_enrichment: Arc<Mutex<HashSet<(i64, u64)>>>,
    pub(crate) home_enrichment_deadline: Duration,
    pub(crate) streams: Arc<Mutex<HashMap<String, StreamEntry>>>,
    pub(crate) principal: Option<auth::Principal>,
    pub(crate) resource_owners: Arc<Mutex<HashMap<String, ResourceOwner>>>,
    pub(crate) lease: Option<ResourceLease>,
    #[cfg(test)]
    pub(crate) wait_entered: Option<std::sync::mpsc::SyncSender<()>>,
}
#[derive(Clone)]
pub(crate) struct ResourceLease {
    pub(crate) policy_revision: i64,
    pub(crate) principal: auth::Principal,
    pub(crate) session_id: Option<String>,
}
#[derive(Clone)]
pub(crate) struct ResourceOwner {
    pub(crate) key: String,
    pub(crate) lease: ResourceLease,
    pub(crate) created: Instant,
}
impl ResourceOwner {
    fn belongs_to(&self, key: &str, session_id: Option<&str>) -> bool {
        self.key == key && self.lease.session_id.as_deref() == session_id
    }
}
impl ResourceLease {
    pub(crate) fn validate(&self, db: &Connection) -> Result<(), ApiError> {
        let denied = || {
            ApiError(
                StatusCode::UNAUTHORIZED,
                "Resource authorization expired".into(),
            )
        };
        let Some(session_id) = self.session_id.as_ref() else {
            return Err(denied());
        };
        if self.principal.session_id() != Some(session_id.as_str()) {
            return Err(denied());
        }
        let auth::Principal::Account {
            account_id,
            role,
            profile_id,
            ..
        } = &self.principal;
        let outcome: String = db
            .prepare_cached(
                "SELECT CASE
                    WHEN NOT EXISTS(SELECT 1 FROM auth_sessions s JOIN auth_accounts a ON a.id=s.account_id
                        WHERE s.id=?1 AND s.account_id=?2 AND s.profile_id IS ?3
                          AND s.refresh_expires>?4 AND a.disabled=0
                          AND ?5=a.role)
                        THEN 'scope'
                    WHEN NOT (?3 IS NULL OR EXISTS(SELECT 1 FROM profile_owners o JOIN profiles p ON p.id=o.profile_id
                        WHERE o.account_id=?2 AND o.profile_id=?3 AND p.presentation_complete=1))
                        THEN 'profile'
                    WHEN COALESCE((SELECT revision FROM kids_profiles WHERE profile_id=?3),0) <> ?6
                        THEN 'policy'
                    ELSE 'ok' END",
            )
            .and_then(|mut stmt| {
                stmt.query_row(
                    params![
                        session_id,
                        account_id,
                        profile_id,
                        util::now(),
                        role,
                        self.policy_revision
                    ],
                    |r| r.get(0),
                )
            })
            .map_err(db_error)?;
        match outcome.as_str() {
            "ok" => Ok(()),
            "policy" => Err(ApiError(
                StatusCode::FORBIDDEN,
                MSG_PROFILE_POLICY_CHANGED.into(),
            )),
            "profile" => Err(ApiError(StatusCode::FORBIDDEN, "Forbidden".into())),
            _ => Err(ApiError(StatusCode::UNAUTHORIZED, "Unauthorized".into())),
        }
    }
}
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ExactVod {
    pub(crate) title: String,
    pub(crate) series: Option<String>,
    pub(crate) season: Option<u32>,
    pub(crate) episode: Option<u32>,
}
pub(crate) const MAX_SOURCES_PER_JOB: usize = 4096;
pub(crate) const STREAM_GRANT_WINDOW: Duration = Duration::from_secs(1800);
pub(crate) struct Job {
    pub(crate) metadata_proof: Option<engine_v3::origins::MetadataProof>,
    pub(crate) source_slots: std::sync::atomic::AtomicUsize,
    pub(crate) cancelled: std::sync::atomic::AtomicBool,
    pub(crate) configuration_revision: Option<(i64, u64)>,
    pub(crate) media_id: Option<String>,
    pub(crate) exact_vod: Option<ExactVod>,
    pub(crate) kind: String,
    pub(crate) created: Instant,
    pub(crate) state: Mutex<JobState>,
    pub(crate) notify: Notify,
}
pub(crate) struct JobState {
    pub(crate) events: Vec<Value>,
    pub(crate) pending: usize,
}
// Read from release names and add-on declarations, never from the media itself.
#[derive(Clone, Debug, Default)]
pub(crate) struct StreamMediaFacts {
    pub(crate) video_codec: Option<String>,
    pub(crate) video_ten_bit: bool,
    pub(crate) dv_only: bool,
    pub(crate) audio_codecs: Vec<String>,
    pub(crate) container: Option<String>,
    pub(crate) height: Option<u32>,
    pub(crate) hdr_formats: Vec<String>,
}
impl StreamMediaFacts {
    pub(crate) fn from_card(card: &Value) -> Self {
        let video_codec = card["video_codec"].as_str().map(str::to_owned);
        let video_ten_bit = card["video_ten_bit"].as_bool().unwrap_or(false);
        let dynamic_range = card["dynamic_range"].as_array().map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        });
        let has_dv = dynamic_range
            .as_ref()
            .is_some_and(|values| values.iter().any(|value| value == "dv"));
        let dv_only = has_dv && !matches!(card["dv_base_layer"].as_str(), Some("hdr10" | "sdr"));
        let audio_codecs = card["audio_codecs"]
            .as_array()
            .map(|values| {
                values
                    .iter()
                    .filter_map(|value| value.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let container = card["container"]
            .as_str()
            .or_else(|| card["source_container"].as_str())
            .map(|value| value.trim().to_ascii_lowercase())
            .filter(|value| !value.is_empty());
        let height = card_height(card);
        let hdr_formats = dynamic_range
            .map(|values| normalize_hdr_formats(&values))
            .unwrap_or_default();
        Self {
            video_codec,
            video_ten_bit,
            dv_only,
            audio_codecs,
            container,
            height,
            hdr_formats,
        }
    }
}

fn card_height(card: &Value) -> Option<u32> {
    for field in ["height", "quality_height", "resolution"] {
        if let Some(height) = card[field].as_u64().and_then(|value| u32::try_from(value).ok()) {
            return (height > 0).then_some(height);
        }
        if let Some(height) = card[field].as_str().and_then(parse_height) {
            return Some(height);
        }
    }
    ["name", "title", "description", "detail"]
        .into_iter()
        .filter_map(|field| card[field].as_str())
        .find_map(parse_height)
}

fn parse_height(value: &str) -> Option<u32> {
    let lower = value.to_ascii_lowercase();
    for token in lower.split(|c: char| !c.is_ascii_alphanumeric()) {
        if let Some(digits) = token.strip_suffix('p') {
            if let Ok(height) = digits.parse::<u32>() {
                if (144..=4320).contains(&height) {
                    return Some(height);
                }
            }
        }
    }
    None
}

fn normalize_hdr_formats(values: &[String]) -> Vec<String> {
    let mut formats = Vec::new();
    for value in values {
        let format = match value.trim().to_ascii_lowercase().as_str() {
            "dv" | "dolby_vision" => "dv",
            "hlg" => "hlg",
            "hdr10" | "hdr10_plus" | "hdr" => "hdr10",
            _ => continue,
        };
        if !formats.iter().any(|known| known == format) {
            formats.push(format.to_owned());
        }
    }
    formats
}
pub(crate) struct StreamEntry {
    pub(crate) metadata_proof: Option<engine_v3::origins::MetadataProof>,
    pub(crate) profile_revision: Option<(i64, u64)>,
    pub(crate) media_id: Option<String>,
    pub(crate) exact_vod: Option<ExactVod>,
    pub(crate) live_channel_id: Option<String>,
    pub(crate) producer: String,
    pub(crate) configuration: Option<[u8; 32]>,
    pub(crate) provider_id: Option<i64>,
    pub(crate) kind: String,
    pub(crate) live: bool,
    pub(crate) url: String,
    pub(crate) file_index: Option<u32>,
    pub(crate) discovery_trackers: Vec<String>,
    pub(crate) info_hash: Option<String>,
    pub(crate) requires_torrent_gateway: bool,
    pub(crate) headers: HashMap<String, String>,
    pub(crate) required_audio_index: Option<u32>,
    pub(crate) media_facts: StreamMediaFacts,
    pub(crate) created: Instant,
    pub(crate) upstream_deadline: Option<Instant>,
}
impl StreamEntry {
    pub(crate) fn expire_upstream_after(&mut self, ttl: Duration) {
        let now = Instant::now();
        self.created = now
            .checked_sub(STREAM_GRANT_WINDOW.saturating_sub(ttl))
            .unwrap_or(now);
        self.upstream_deadline = now.checked_add(ttl);
    }
    fn restart_window(&mut self, now: Instant) {
        let start = match self.upstream_deadline {
            None => now,
            Some(deadline) => deadline
                .checked_sub(STREAM_GRANT_WINDOW)
                .map_or(self.created, |latest| latest.min(now)),
        };
        self.created = self.created.max(start);
    }
}
impl App {
    pub fn new(db: Connection, client: reqwest::Client) -> Result<Self, String> {
        Self::with_vault(db, client, secret_store::Vault::from_environment()?.map(Arc::new))
    }
    pub(crate) fn with_vault(
        db: Connection,
        client: reqwest::Client,
        secret_vault: Option<Arc<secret_store::Vault>>,
    ) -> Result<Self, String> {
        let db_path = db.path().map(str::to_owned);
        db_pool::tune_writer(&db).map_err(|_| "Database setup failed")?;
        db.execute_batch("CREATE TABLE IF NOT EXISTS profiles(id INTEGER PRIMARY KEY,name TEXT NOT NULL); CREATE TABLE IF NOT EXISTS favorites(profile_id INTEGER NOT NULL REFERENCES profiles(id) ON DELETE CASCADE,id TEXT NOT NULL,type TEXT NOT NULL,name TEXT NOT NULL,poster TEXT,PRIMARY KEY(profile_id,type,id)); CREATE TABLE IF NOT EXISTS progress(profile_id INTEGER NOT NULL REFERENCES profiles(id) ON DELETE CASCADE,id TEXT NOT NULL,type TEXT NOT NULL,name TEXT NOT NULL,poster TEXT,position REAL NOT NULL,duration REAL NOT NULL,updated_at INTEGER NOT NULL,PRIMARY KEY(profile_id,type,id));").map_err(|_|"Database initialization failed")?;
        library::init(&db).map_err(|_| "Library database migration failed")?;
        init_progress_context(&db).map_err(|_| "Progress database migration failed")?;
        preferences::init(&db).map_err(|_| "Playback preferences migration failed")?;
        continuation::init(&db).map_err(|_| "Viewing queue migration failed")?;
        provider::init(&db).map_err(|_| "Provider database initialization failed")?;
        auth::init(&db).map_err(|_| "Authentication database initialization failed")?;
        crash_reports::init(&db).map_err(|_| "Crash report schema initialization failed")?;
        engine_v3::source_integrations::init(&db)
            .map_err(|_| "Source integration initialization failed")?;
        engine_v3::live::init(&db).map_err(|_| "Live connections initialization failed")?;
        engine_v3::preferences::init(&db)
            .map_err(|_| "Profile preferences initialization failed")?;
        engine_v3::profiles::init(&db).map_err(|_| "Profile presentation initialization failed")?;
        engine_v3::revisions::init(&db).map_err(|_| "Profile revision initialization failed")?;
        engine_v3::configuration::init(&db)
            .map_err(|_| "Engine configuration initialization failed")?;
        if let Some(vault) = secret_vault.as_deref() {
            provider::migrate_xtream_connections(&db, vault)
                .map_err(|_| "Xtream connection migration failed")?;
        }
        engine_v3::history::init(&db).map_err(|_| "Library revision initialization failed")?;
        engine_v3::scoped_library::init(&db).map_err(|_| "Scoped library initialization failed")?;
        engine_v3::anime_show::init(&db).map_err(|_| "Anime season initialization failed")?;
        engine_v3::scoped_library::migrate_completion_rule(&db)
            .map_err(|_| "Completion rule migration failed")?;
        engine_v3::library_stats::init(&db)
            .map_err(|_| "Library statistics schema initialization failed")?;
        simkl::init(&db).map_err(|_| "Simkl schema initialization failed")?;
        let simkl = Arc::new(simkl::Service::from_env()?);
        provider::v2::init(&db).map_err(|_| "Account IPTV schema initialization failed")?;
        engine_v3::live::epg_janitor::restore_public_repairs(&db)
            .map_err(|_| "Public guide repair validation failed")?;
        engine_v3::iptv_catalog::migrate_catalog_capabilities(&db)
            .map_err(|_| "IPTV catalog capability migration failed")?;
        provider::refresh_v2::prepare(&db).map_err(|_| "IPTV refresh initialization failed")?;
        gateway::playback::init(&db)
            .map_err(|_| "Playback request schema initialization failed")?;
        gateway::registry::init(&db).map_err(|_| "Gateway schema initialization failed")?;
        stremio_import::init(&db).map_err(|_| "Import schema initialization failed")?;
        let stremio_import = stremio_import::Service::new()?;
        let db = Arc::new(Mutex::new(db));
        let mut addons = Addons::new(db.clone())?;
        addons.vault = secret_vault.clone();
        addons.stored_keys = db_pool::StoredKeys::new(secret_vault.as_deref());
        if let Ok(guard) = db.lock() {
            let _ = db_pool::init_performance_indexes(&guard);
            let _ = db_pool::init_stored_answers(&guard, &addons.stored_keys);
        }
        let read_pool = db_pool::DbReadPool::open(db.clone(), db_path.as_deref());
        addons.read_pool = Some(read_pool.clone());
        let caches = Arc::new(db_pool::ReadModelCaches::default());
        let session_activity = Arc::new(db_pool::SessionActivityBuffer::default());
        if read_pool.is_pooled() {
            if let Ok(rt) = tokio::runtime::Handle::try_current() {
                let db_weak = Arc::downgrade(&db);
                let activity = session_activity.clone();
                rt.spawn(async move {
                    loop {
                        tokio::time::sleep(Duration::from_secs(30)).await;
                        let Some(db_strong) = db_weak.upgrade() else {
                            break;
                        };
                        let buf = activity.clone();
                        let _ = tokio::task::spawn_blocking(move || {
                            if let Ok(mut guard) = db_strong.lock() {
                                buf.flush_to(&mut guard);
                            }
                        })
                        .await;
                    }
                });
            }
        }
        let mut providers = ProviderService::new(db.clone(), client);
        providers.vault = secret_vault.clone();
        provider::refresh_v2::start(&providers);
        provider::start_schedules(&providers);
        let gateway_playbacks = gateway::playback::Registry::new(db.clone());
        Ok(Self {
            db,
            read_pool,
            caches,
            session_activity,
            addons,
            providers,
            secret_vault,
            #[cfg(feature = "vsources-runtime")]
            cloudflare: std::env::var("VIPTV_FLARESOLVERR_URL")
                .ok()
                .and_then(|url| url::Url::parse(&url).ok())
                .and_then(|url| viptv_engine::vsources_runtime::flaresolverr_chain(url).ok())
                .map(Arc::new),
            android_app: android_links::AndroidApp::from_env().map(Arc::new),
            gateway_client: Default::default(),
            direct_probe: Default::default(),
            gateway_playbacks,
            subtitle_selections: Default::default(),
            segments: Arc::new(engine_v3::segments::Service::from_env()?),
            cross_ids: Arc::new(engine_v3::cross_ids::Service::from_env()?),
            anime_filler: Arc::new(engine_v3::anime_filler::Service::from_env()?),
            tmdb_keys: Arc::new(
                (if cfg!(test) {
                    engine_v3::source_integrations::TmdbKeys::new(None)
                } else {
                    engine_v3::source_integrations::TmdbKeys::from_env()
                })
                .map_err(|_| "TMDB HTTP client unavailable".to_string())?,
            ),
            simkl,
            images: Arc::new(images::Service::new()),
            stremio_import,
            jobs: Default::default(),
            pin_cpu_gate: Arc::new(tokio::sync::Semaphore::new(kids::PIN_CPU_PERMITS)),
            auth_cpu_gate: auth::auth_cpu_gate(),
            verified_cards: Default::default(),
            library_hydration: Default::default(),
            home_enrichment: Default::default(),
            home_enrichment_deadline: Duration::from_secs(4),
            playback_failure_limits: Arc::new(gateway::playback::failures::limiter()),
            download_admission_limits: Arc::new(gateway::playback::downloads::limiter()),
            segment_lookup_limits: Arc::new(gateway::playback::playback_segments::limiter()),
            resume_lookup_limits: Arc::new(engine_v3::resume::limiter()),
            live_cache: Default::default(),
            live_fetch_gates: Default::default(),
            live_guide_fetches: Default::default(),
            live_health_jobs: Default::default(),
            streams: Default::default(),
            principal: None,
            resource_owners: Default::default(),
            lease: None,
            #[cfg(test)]
            wait_entered: None,
        })
    }
    pub(crate) fn identity(&self) -> auth::Principal {
        self.principal
            .clone()
            .expect("account middleware must establish request identity")
    }
    pub(crate) fn scoped_key(principal: &auth::Principal) -> String {
        let auth::Principal::Account { profile_id, .. } = principal;
        format!("{}:profile:{profile_id:?}", principal.key())
    }
    pub(crate) fn with_lease(mut self, lease: ResourceLease) -> Self {
        self.addons = self
            .addons
            .for_account(lease.principal.account_id().expect("account identity"));
        self.principal = Some(lease.principal.clone());
        self.lease = Some(lease);
        self
    }
    pub(crate) fn require_media(&self, db: &Connection) -> Result<(), ApiError> {
        if matches!(
            self.identity(),
            auth::Principal::Account {
                profile_id: None,
                ..
            }
        ) {
            return Err(ApiError(StatusCode::FORBIDDEN, MSG_PROFILE_REQUIRED.into()));
        }
        self.request_lease().validate(db)
    }
    pub(crate) fn require_profile(&self, db: &Connection, profile: i64) -> Result<(), ApiError> {
        self.require_media(db)?;
        let auth::Principal::Account { profile_id, .. } = self.identity();
        if profile_id == Some(profile) {
            Ok(())
        } else {
            Err(ApiError(
                StatusCode::FORBIDDEN,
                "Profile access denied".into(),
            ))
        }
    }
    pub(crate) fn request_lease(&self) -> ResourceLease {
        self.lease.clone().unwrap_or_else(|| ResourceLease {
            policy_revision: 0,
            principal: self.identity(),
            session_id: None,
        })
    }
    pub(crate) fn release_resources(&self, owned: impl Fn(&auth::Principal) -> bool) {
        let keys: Vec<String> = self
            .resource_owners
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, owner)| owned(&owner.lease.principal))
            .map(|(key, _)| key.clone())
            .collect();
        for key in keys {
            if let Some(job) = key.strip_prefix("job:") {
                self.jobs.lock().unwrap().remove(job);
            }
            if let Some(stream) = key.strip_prefix("stream:") {
                self.streams.lock().unwrap().remove(stream);
            }
            self.resource_owners.lock().unwrap().remove(&key);
        }
    }
    pub(crate) fn own_resource(&self, kind: &str, id: &str) {
        self.resource_owners.lock().unwrap().insert(
            format!("{kind}:{id}"),
            ResourceOwner {
                key: Self::scoped_key(&self.identity()),
                lease: self.request_lease(),
                created: Instant::now(),
            },
        );
    }
    pub(crate) fn resource_lease(&self, kind: &str, id: &str) -> Option<ResourceLease> {
        self.resource_owners
            .lock()
            .unwrap()
            .get(&format!("{kind}:{id}"))
            .map(|owner| owner.lease.clone())
    }
    pub(crate) fn check_resource(
        &self,
        principal: &auth::Principal,
        kind: &str,
        id: &str,
    ) -> Result<(), ApiError> {
        let owner = self
            .resource_owners
            .lock()
            .unwrap()
            .get(&format!("{kind}:{id}"))
            .cloned();
        if let Some(owner) = owner.filter(|owner| {
            owner.belongs_to(
                &Self::scoped_key(principal),
                self.request_lease().session_id.as_deref(),
            )
        }) {
            owner.lease.validate(&self.db.lock().unwrap())
        } else if kind == "stream" {
            Err(ApiError::structured(
                StatusCode::NOT_FOUND,
                json!({
                    "error": crate::account_api::description("source_not_found"),
                    "error_code": "source_not_found",
                }),
            ))
        } else {
            Err(ApiError(StatusCode::NOT_FOUND, "Resource not found".into()))
        }
    }
    pub(crate) fn refresh_stream(&self, owner: &str, session_id: Option<&str>, id: &str) {
        let mut streams = self.streams.lock().unwrap();
        let mut owners = self.resource_owners.lock().unwrap();
        let (Some(stream), Some(record)) =
            (streams.get_mut(id), owners.get_mut(&format!("stream:{id}")))
        else {
            return;
        };
        if !record.belongs_to(owner, session_id) {
            return;
        }
        stream.restart_window(Instant::now());
        record.created = record.created.max(stream.created);
    }
    #[cfg(test)]
    pub(crate) fn retain_playback_owners(
        &self,
        active: &HashSet<String>,
        snapshot_started: Instant,
    ) {
        self.resource_owners.lock().unwrap().retain(|key, owner| {
            !key.starts_with("playback:")
                || owner.created >= snapshot_started
                || active.contains(key.trim_start_matches("playback:"))
        });
    }
    pub(crate) fn prune(&self) {
        self.jobs
            .lock()
            .unwrap()
            .retain(|_, j| j.created.elapsed() < Duration::from_secs(600));
        self.streams
            .lock()
            .unwrap()
            .retain(|_, s| s.created.elapsed() < STREAM_GRANT_WINDOW);
        self.resource_owners.lock().unwrap().retain(|key, owner| {
            if key.starts_with("job:") {
                owner.created.elapsed() < Duration::from_secs(600)
            } else if key.starts_with("stream:") {
                owner.created.elapsed() < STREAM_GRANT_WINDOW
            } else {
                true
            }
        });
    }
}

impl Job {
    pub(crate) fn reserve_sources(&self, requested: usize) -> usize {
        use std::sync::atomic::Ordering;
        let mut current = self.source_slots.load(Ordering::Relaxed);
        loop {
            let reserve = requested.min(MAX_SOURCES_PER_JOB.saturating_sub(current));
            match self.source_slots.compare_exchange_weak(
                current,
                current + reserve,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => return reserve,
                Err(next) => current = next,
            }
        }
    }
}

#[cfg(test)]
mod stream_media_facts_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn media_facts_capture_height_and_normalized_hdr_formats() {
        let facts = StreamMediaFacts::from_card(&json!({
            "quality_height": 2160,
            "dynamic_range": ["dv", "hdr10_plus", "hdr", "hlg"],
            "video_codec": "hevc",
            "video_ten_bit": true,
            "dv_base_layer": "hdr10"
        }));
        assert_eq!(facts.height, Some(2160));
        assert_eq!(facts.hdr_formats, vec!["dv", "hdr10", "hlg"]);
        assert!(facts.video_ten_bit);
        assert!(!facts.dv_only, "HDR10 base layer keeps DV non-exclusive");
    }

    #[test]
    fn media_facts_parse_height_from_release_text_and_resolution_strings() {
        for (card, expected) in [
            (json!({"title": "Movie.2024.2160p.WEB-DL.HEVC.AAC-GRP.mp4"}), Some(2160)),
            (json!({"name": "Show 1080p"}), Some(1080)),
            (json!({"resolution": "720p"}), Some(720)),
            (json!({"height": 1440}), Some(1440)),
            (json!({"title": "Unknown release"}), None),
        ] {
            assert_eq!(StreamMediaFacts::from_card(&card).height, expected, "{card}");
        }
    }

    #[test]
    fn media_facts_defaults_stay_backwards_compatible() {
        let facts = StreamMediaFacts::from_card(&json!({"url": "https://media.example/movie.mp4"}));
        assert_eq!(facts.height, None);
        assert!(facts.hdr_formats.is_empty());
        assert!(facts.audio_codecs.is_empty());
        assert_eq!(facts.container, None);
    }
}
