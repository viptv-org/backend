use crate::CoreError;
use sha1::Digest;
use std::{
    path::Path,
    sync::{Arc, Mutex},
};
mod addons;
mod continuation;
mod detail;
mod detail_cache;
mod browse;
mod discovery_cursor;
mod history;
mod library;
mod profiles;
mod origins;
mod preferences;
mod live;
mod search;
mod secrets;
mod sources;
mod source_integrations;
mod subtitles;
mod subtitle_content;
pub use secrets::SecretStore;
use viptv_engine::{
    profile::{ProfileConfiguration, Scope},
    origin::MetadataOrigin,
    store::Store,
};

#[derive(uniffi::Object)]
pub struct LocalEngine {
    store: Arc<Mutex<Store>>,
    secrets: Arc<dyn SecretStore>,
    namespace: String,
    pending: Mutex<std::collections::HashMap<String, addons::PendingHome>>,
    details: Mutex<std::collections::HashMap<String, detail::PendingDetail>>,
    metadata_requests:Mutex<std::collections::HashMap<(String,String,String,String),String>>,
    source_jobs: Mutex<std::collections::HashMap<String, sources::PendingSources>>,
    playable: Arc<Mutex<std::collections::HashMap<String, sources::Playable>>>,
    live_cache: Mutex<std::collections::HashMap<String,live::Cache>>,
    live_fetch_locks: Mutex<std::collections::HashMap<String,Arc<Mutex<()>>>>,
    #[cfg(all(test,feature="live-runtime"))]
    live_fixture: Mutex<Option<live::Fixture>>,
    enrichments: Mutex<std::collections::HashMap<String, detail::PendingEnrichment>>,
    detail_documents: Mutex<std::collections::HashMap<(String,String,String,String), detail_cache::Document>>,
    detail_snapshots: Mutex<std::collections::HashMap<(String,String,String,String,u32,u32),(Scope,std::time::Instant,viptv_engine::presentation::DetailSnapshot,u64)>>,
    verified_cards: Mutex<std::collections::HashMap<(String,String,String,String), (Scope,viptv_engine::presentation::Card)>>,
    integration_jobs: Mutex<std::collections::HashMap<String, Arc<source_integrations::Job>>>,
    subtitle_jobs: Mutex<std::collections::HashMap<String, subtitles::PendingSubtitles>>,
    subtitle_selections: Mutex<std::collections::HashMap<String, subtitles::SelectedSubtitle>>,
    #[cfg_attr(not(feature = "vsources-runtime"), allow(dead_code))]
    tmdb_base: Mutex<Option<String>>,
}

fn default_tmdb_base() -> Option<String> {
    if cfg!(test) {
        None
    } else {
        Some(
            std::env::var("VIPTV_TMDB_BASE")
                .unwrap_or_else(|_| "https://api.themoviedb.org/3".into()),
        )
    }
}

const DEFAULT_ADDON_STEP: &str = "default-addon-installed";
const FIRST_PROFILE: &str = "default";
const CINEMETA_URL: &str = "https://v3-cinemeta.strem.io/manifest.json";
const CINEMETA_MANIFEST: &str = r#"{"id":"com.linvo.cinemeta","version":"3.0.0","name":"Cinemeta","resources":["catalog","meta"],"types":["movie","series"],"catalogs":[{"type":"movie","id":"top","name":"Popular movies","extra":[{"name":"search"},{"name":"skip"}]},{"type":"series","id":"top","name":"Popular series","extra":[{"name":"search"},{"name":"skip"}]}]}"#;

fn local_scope(profile: &str) -> Scope {
    Scope {
        connection_id: "local".into(),
        account_id: "local".into(),
        profile_id: profile.into(),
        revision: 0,
    }
}

impl LocalEngine {
    #[cfg(test)]
    pub(crate) fn without_default_addons(
        database_path: String,
        secrets: Arc<dyn SecretStore>,
    ) -> Result<Self, CoreError> {
        Self::open(database_path, secrets, false)
    }

    fn open(
        database_path: String,
        secrets: Arc<dyn SecretStore>,
        default_addons: bool,
    ) -> Result<Self, CoreError> {
        let path = Path::new(&database_path);
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|_| CoreError::Bridge)?;
        }
        let mut store = Store::open(path).map_err(|_| CoreError::Bridge)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                .map_err(|_| CoreError::Bridge)?;
        }
        let profiles = store
            .profiles("local", "local")
            .map_err(|_| CoreError::Bridge)?;
        let new_profile = profiles.is_empty().then(|| {
            let mut profile =
                ProfileConfiguration::local("local".into(), FIRST_PROFILE.into(), "Default".into());
            profile.setup_complete = false;
            profile
        });
        let undecided = default_addons
            && !store
                .bootstrap_done(DEFAULT_ADDON_STEP)
                .map_err(|_| CoreError::Bridge)?;
        let install_default =
            undecided && store.never_had_an_addon().map_err(|_| CoreError::Bridge)?;
        if undecided && !install_default {
            let _ = store.mark_bootstrap_done(DEFAULT_ADDON_STEP);
        }
        if let Some(profile) = new_profile.as_ref().filter(|_| !install_default) {
            store
                .save_profile(profile, None)
                .map_err(|_| CoreError::Bridge)?;
        }
        let engine = Self {
            store: Arc::new(Mutex::new(store)),
            secrets,
            namespace: format!(
                "{:x}",
                sha1::Sha1::digest(
                    path.canonicalize()
                        .map_err(|_| CoreError::Bridge)?
                        .to_string_lossy()
                        .as_bytes()
                )
            ),
            pending: Mutex::new(std::collections::HashMap::new()),
            details: Mutex::new(std::collections::HashMap::new()),
            metadata_requests:Mutex::new(Default::default()),
            source_jobs: Mutex::new(std::collections::HashMap::new()),
            playable: Arc::new(Mutex::new(std::collections::HashMap::new())),
            live_cache: Mutex::new(std::collections::HashMap::new()),
            live_fetch_locks: Mutex::new(Default::default()),
            #[cfg(all(test,feature="live-runtime"))]
            live_fixture: Mutex::new(None),
            enrichments:Mutex::new(Default::default()),
            detail_snapshots:Mutex::new(Default::default()),
            detail_documents:Mutex::new(Default::default()),
            verified_cards: Mutex::new(std::collections::HashMap::new()),
            integration_jobs: Mutex::new(std::collections::HashMap::new()),
            subtitle_jobs: Mutex::new(std::collections::HashMap::new()),
            subtitle_selections: Mutex::new(std::collections::HashMap::new()),
            tmdb_base: Mutex::new(default_tmdb_base()),
        };
        if install_default {
            let owner = profiles
                .iter()
                .find(|profile| profile.scope.profile_id == FIRST_PROFILE)
                .or(profiles.first())
                .map_or(FIRST_PROFILE, |profile| profile.scope.profile_id.as_str());
            engine.install_addon_with(owner, CINEMETA_URL, CINEMETA_MANIFEST, |store, addon| {
                store.install_default_addon(DEFAULT_ADDON_STEP, new_profile.as_ref(), owner, addon)
            })?;
        }
        Ok(engine)
    }
}

#[uniffi::export]
impl LocalEngine {
    #[uniffi::constructor]
    pub fn new(database_path: String, secrets: Arc<dyn SecretStore>) -> Result<Self, CoreError> {
        Self::open(database_path, secrets, true)
    }

    pub fn profiles(&self) -> Result<String, CoreError> {
        let store = self.store.lock().map_err(|_| CoreError::Bridge)?;
        serde_json::to_string(
            &store
                .profiles("local", "local")
                .map_err(|_| CoreError::Bridge)?,
        )
        .map_err(|_| CoreError::Bridge)
    }

    pub fn home(&self, id: String) -> Result<String, CoreError> {
        let profile: ProfileConfiguration =
            serde_json::from_str(&self.profile(id)?).map_err(|_| CoreError::Bridge)?;
        let mut queue: Vec<_> = self.continue_row(&profile.scope)?.into_iter().collect();
        queue.extend(self.favorites_row(&profile.scope)?);
        let revision = self.home_revision(&profile.scope)?;
        let snapshot = viptv_engine::presentation::HomeSnapshot {
            revision,
            scope: profile.scope,
            hero: None,
            featured:vec![],
            rows: queue,
            complete: true,
        };
        serde_json::to_string(&snapshot).map_err(|_| CoreError::Bridge)
    }

    pub fn create_profile(
        &self,
        id: String,
        name: String,
        avatar_style: Option<String>,
        avatar_choice: Option<u16>,
    ) -> Result<String, CoreError> {
        let name = viptv_engine::profile::valid_profile_name(&name).ok_or(CoreError::InvalidInput)?;
        if id.is_empty()
            || id.len() > 128
            || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(CoreError::InvalidInput);
        }
        let mut profile = ProfileConfiguration::local("local".into(), id, name.into());
        match (avatar_style, avatar_choice) {
            (Some(style), Some(choice))
                if viptv_engine::profile::is_catalog_avatar(&style, choice) =>
            {
                profile.avatar_style = Some(style);
                profile.avatar_choice = Some(choice);
            }
            (None, None) => profile.setup_complete = false,
            _ => return Err(CoreError::InvalidInput),
        }
        let mut store = self.store.lock().map_err(|_| CoreError::Bridge)?;
        if store
            .profiles("local", "local")
            .map_err(|_| CoreError::Bridge)?
            .len()
            >= 12
        {
            return Err(CoreError::InvalidInput);
        }
        profile.scope.revision = store.new_profile_revision(&profile.scope).map_err(|_|CoreError::Bridge)?;
        store
            .save_profile(&profile, None)
            .map_err(|_| CoreError::Bridge)?;
        serde_json::to_string(&profile).map_err(|_| CoreError::Bridge)
    }

    pub fn profile_setup_required(&self) -> Result<bool, CoreError> {
        let profiles = self
            .store
            .lock()
            .map_err(|_| CoreError::Bridge)?
            .profiles("local", "local")
            .map_err(|_| CoreError::Bridge)?;
        Ok(profiles.is_empty() || profiles.iter().any(|profile| !profile.setup_complete))
    }

    pub fn profile(&self, id: String) -> Result<String, CoreError> {
        let profile = self
            .store
            .lock()
            .map_err(|_| CoreError::Bridge)?
            .profile(&local_scope(&id))
            .map_err(|_| CoreError::Bridge)?
            .ok_or(CoreError::InvalidInput)?;
        serde_json::to_string(&profile).map_err(|_| CoreError::Bridge)
    }
}
