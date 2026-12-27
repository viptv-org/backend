use super::*;
use std::time::{SystemTime, UNIX_EPOCH};
use viptv_engine::{playback::HistoryEntry, presentation::Card, profile::Scope};

pub(super) fn now_millis() -> Result<u64, CoreError> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| CoreError::Bridge)?
        .as_millis() as u64)
}

#[uniffi::export]
impl LocalEngine {
    pub fn record_progress(
        &self,
        profile: String,
        revision: u64,
        card_json: String,
        position_millis: u64,
        duration_millis: u64,
    ) -> Result<(), CoreError> {
        if card_json.len() > 32 * 1024 {
            return Err(CoreError::InvalidInput);
        }
        let mut card: Card =
            serde_json::from_str(&card_json).map_err(|_| CoreError::InvalidInput)?;
        if !origins::stremio_card_allowed(&card) {
            return Err(CoreError::InvalidInput);
        }
        origins::strip_reserved_claims(&mut card);
        let scope = Scope {
            connection_id: "local".into(),
            account_id: "local".into(),
            profile_id: profile,
            revision,
        };
        let now = now_millis()?;
        let mut store = self.store.lock().map_err(|_| CoreError::Bridge)?;
        if !store
            .profile(&scope)
            .map_err(|_| CoreError::Bridge)?
            .is_some_and(|profile| profile.scope == scope)
        {
            return Err(CoreError::InvalidInput);
        }
        if let Some(origin) = card.metadata_origin.as_ref() {
            if origin.connection_id.as_deref() != Some(card.provider_id.as_str()) {
                return Err(CoreError::InvalidInput);
            }
            match self.fresh_metadata_card(&store, &scope, &card) {
                Ok(Some(proof)) => {
                    let series = self.verified_series_title(&scope, &proof)?;
                    return store
                        .record_playback_verified(
                            &scope,
                            &proof,
                            series.as_deref(),
                            position_millis,
                            duration_millis,
                            now,
                        )
                        .map_err(|_| CoreError::Bridge);
                }
                Ok(None) => {}
                Err(error) => {
                    // A player already issued the old title may continue updating
                    // its exact owned stored record after a provider remaps lookup.
                    let record = store
                        .playback_for_origin(&scope, &card)
                        .map_err(|_| CoreError::InvalidInput)?
                        .ok_or(error)?;
                    let trusted = record.card();
                    origins::consistent_card(&card, &trusted)?;
                    return store
                        .record_playback(&scope, &trusted, position_millis, duration_millis, now)
                        .map_err(|_| CoreError::Bridge);
                }
            }
        }
        let mut series_title = None;
        if let Some(series) = continuation::known_series(&store, &scope, &card)? {
            if let Some(episode) = series.episodes.iter().find(|episode| {
                episode.card.identity.id == card.identity.id
                    && episode.card.identity.episode == card.identity.episode
            }) {
                card.title = episode.card.title.clone();
                series_title = Some(series.item.title);
            }
        }
        store
            .record_playback_named(&scope, &card, series_title.as_deref(), position_millis, duration_millis, now)
            .map_err(|_| CoreError::Bridge)
    }

    pub fn history(&self, profile: String) -> Result<String, CoreError> {
        let scope = local_scope(&profile);
        let store = self.store.lock().map_err(|_| CoreError::Bridge)?;
        if store
            .profile(&scope)
            .map_err(|_| CoreError::Bridge)?
            .is_none()
        {
            return Err(CoreError::InvalidInput);
        }
        let records = store.history(&scope, 100).map_err(|_| CoreError::Bridge)?;
        serde_json::to_string(&records.iter().map(HistoryEntry::from).collect::<Vec<_>>())
            .map_err(|_| CoreError::Bridge)
    }

    pub fn clear_history(&self, profile: String) -> Result<(), CoreError> {
        let scope = local_scope(&profile);
        self.store
            .lock()
            .map_err(|_| CoreError::Bridge)?
            .clear_history(&scope)
            .map_err(|_| CoreError::Bridge)
    }
}
