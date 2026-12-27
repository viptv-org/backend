use super::*;
use history::now_millis;
use viptv_engine::{
    continuation::{
        ContinuationEntry, ContinuationPage, ContinuationStatus, is_new_episodes_badge, name_card,
        new_episodes, new_episodes_badge, next_episode, upcoming_episode,
    },
    playback::PlaybackRecord,
    presentation::{Card, HomeRow, RowState},
    store::{PlayedTitle, SavedSeries},
};

const ROW_TITLES: u32 = 12;
const PAGE_TITLES: u32 = 100;
const WATCHED: &str = "Watched";

struct Placed {
    at_millis: u64,
    entry: ContinuationEntry,
    episode: Option<String>,
}

impl Placed {
    fn new(plays: &[PlaybackRecord]) -> Option<Self> {
        let record = reached(plays)?;
        let resumes = record.can_resume();
        if !resumes && record.identity.episode.is_none() {
            return None;
        }
        let mut card = record.card();
        card.badges.retain(|badge| badge != WATCHED && !is_new_episodes_badge(badge));
        if let Some(series) = record.series_title() {
            card.title = series.to_owned();
        }
        if !resumes {
            card.progress = None;
            card.subtitle = None;
        }
        Some(Self {
            at_millis: plays.iter().map(|play| play.updated_at_millis).max()?,
            episode: record.episode_title().map(str::to_owned),
            entry: ContinuationEntry {
                card,
                status: if resumes { ContinuationStatus::Resume } else { ContinuationStatus::Pending },
                previous_identity: None,
                next_episode: None,
                record: record.clone(),
            },
        })
    }

    fn move_on(&mut self, series: SavedSeries, now_millis: u64) {
        let finished = &self.entry.record;
        let new = new_episodes(&finished.identity, 0, &series.episodes, |_| false, now_millis);
        let count = new.as_ref().filter(|new| new.first_released_at_millis > finished.updated_at_millis);
        let badge = count.map(|new| new_episodes_badge(new.count));
        let released_at = count.map(|new| new.first_released_at_millis);
        let following = next_episode(&finished.identity, &series.episodes, now_millis);
        let Some(mut next) = new.map(|new| new.next).or(following.item) else {
            self.entry.status = following.status;
            self.entry.next_episode = upcoming_episode(&finished.identity, &series.episodes, now_millis);
            if finished.series_title().is_none() {
                self.entry.card.title = series.item.title;
            }
            return;
        };
        self.episode = Some(std::mem::replace(&mut next.title, series.item.title));
        next.poster = next.poster.or(series.item.poster).or(finished.poster.clone());
        next.landscape = next.landscape.or(series.item.landscape);
        next.logo = next.logo.or(series.item.logo);
        next.badges.extend(badge);
        self.at_millis = self.at_millis.max(released_at.unwrap_or_default());
        self.entry.previous_identity = Some(finished.identity.clone());
        self.entry.status = ContinuationStatus::Next;
        self.entry.card = next;
    }
}

fn reached(plays: &[PlaybackRecord]) -> Option<&PlaybackRecord> {
    let newest = plays.iter().max_by_key(|play| play.updated_at_millis)?;
    if newest.can_resume() {
        return Some(newest);
    }
    plays.iter().max_by_key(|play| {
        let at = play.identity.episode.as_ref();
        (at.map(|at| (at.season_number(), at.episode)), play.updated_at_millis)
    })
}

pub(super) fn known_series(store: &Store, scope: &Scope, card: &Card) -> Result<Option<SavedSeries>, CoreError> {
    let Some(series) = &card.parent_identity else {
        return Ok(None);
    };
    let mut known = store.saved_series(scope, &series.id).map_err(|_| CoreError::Bridge)?;
    known.sort_by_key(|known| known.item.metadata_origin != card.metadata_origin);
    let mut expected = card.clone();
    if origins::shared_lookup(&series.kind, &series.id) {
        expected.metadata_origin = None;
    }
    Ok(known.into_iter().find(|known| {
        origins::presentation_matches(&expected, &known.item)
            && known
                .item
                .metadata_origin
                .as_ref()
                .is_some_and(|origin| store.validate_metadata_origin(scope, origin).is_ok())
    }))
}

fn shown_card(raw: &str) -> Result<Card, CoreError> {
    if raw.len() > 64 * 1024 {
        return Err(CoreError::InvalidInput);
    }
    serde_json::from_str(raw).map_err(|_| CoreError::InvalidInput)
}

impl LocalEngine {
    fn continuation(&self, scope: &Scope, offset: u32, limit: u32) -> Result<(Vec<ContinuationEntry>, Option<String>), CoreError> {
        let now = now_millis()?;
        let mut placed = Vec::new();
        {
            let store = self.store.lock().map_err(|_| CoreError::Bridge)?;
            for PlayedTitle { mut plays, removed_at_millis } in store.played_titles(scope).map_err(|_| CoreError::Bridge)? {
                plays.retain(|play| play.can_resume() || play.finished());
                let Some(mut title) = Placed::new(&plays) else {
                    continue;
                };
                let removed_at = removed_at_millis.filter(|removed_at| title.at_millis <= *removed_at);
                let resumes = title.entry.status == ContinuationStatus::Resume;
                let series = if resumes && removed_at.is_none() { None } else { known_series(&store, scope, &title.entry.card)? };
                if let Some(removed_at) = removed_at {
                    let returned_at = series.as_ref().and_then(|series| {
                        new_episodes(&title.entry.record.identity, 0, &series.episodes, |_| false, now)?
                            .released_at_millis
                            .into_iter()
                            .find(|released_at| *released_at > removed_at)
                    });
                    let Some(returned_at) = returned_at else {
                        continue;
                    };
                    title.at_millis = returned_at;
                }
                if let Some(series) = series.filter(|_| !resumes) {
                    title.move_on(series, now);
                }
                placed.push(title);
            }
        }
        placed.sort_by(|a, b| {
            let id = |title: &Placed| title.entry.card.identity.id.clone();
            b.at_millis.cmp(&a.at_millis).then_with(|| id(a).cmp(&id(b)))
        });
        let end = offset.saturating_add(limit);
        let next_cursor = (placed.len() > end as usize).then(|| end.to_string());
        let mut placed: Vec<_> = placed.into_iter().skip(offset as usize).take(limit as usize).collect();
        for Placed { entry, episode, .. } in &mut placed {
            self.merge_cached_presentation(scope, std::slice::from_mut(&mut entry.card))?;
            name_card(&mut entry.card, &entry.status, None, episode.as_deref());
            if !matches!(entry.status, ContinuationStatus::Resume | ContinuationStatus::Next) {
                entry.card.badges.push(WATCHED.into());
            }
        }
        Ok((placed.into_iter().map(|title| title.entry).collect(), next_cursor))
    }

    pub(super) fn continue_row(&self, scope: &Scope) -> Result<Option<HomeRow>, CoreError> {
        let (entries, _) = self.continuation(scope, 0, ROW_TITLES)?;
        let cards: Vec<_> = entries.into_iter().map(|entry| entry.card).collect();
        if cards.is_empty() {
            return Ok(None);
        }
        Ok(Some(HomeRow {
            browse: Some(viptv_engine::home_browse::HomeBrowseAction::continuation()),
            id: "continue".into(),
            title: "Continue Watching".into(),
            provider_id: "library".into(),
            state: RowState::Ready,
            cards,
            next_cursor: None,
            message: None,
        }))
    }
}

#[uniffi::export]
impl LocalEngine {
    pub fn continue_watching(&self, profile: String, offset: u32, limit: u32) -> Result<String, CoreError> {
        let profile: ProfileConfiguration =
            serde_json::from_str(&self.profile(profile)?).map_err(|_| CoreError::Bridge)?;
        let (entries, next_cursor) = self.continuation(&profile.scope, offset, limit.clamp(1, PAGE_TITLES))?;
        let page = ContinuationPage {
            revision: self.home_revision(&profile.scope)?,
            scope: profile.scope,
            complete: next_cursor.is_none(),
            entries,
            next_cursor,
        };
        serde_json::to_string(&page).map_err(|_| CoreError::Bridge)
    }

    pub fn remove_from_continue_watching(&self, profile: String, card_json: String) -> Result<(), CoreError> {
        let card = shown_card(&card_json)?;
        let now = now_millis()?;
        let mut store = self.store.lock().map_err(|_| CoreError::Bridge)?;
        store.remove_played_title(&local_scope(&profile), &card, now).map_err(|_| CoreError::InvalidInput)
    }

    pub fn return_to_continue_watching(&self, profile: String, card_json: String) -> Result<(), CoreError> {
        let card = shown_card(&card_json)?;
        let mut store = self.store.lock().map_err(|_| CoreError::Bridge)?;
        store.restore_played_title(&local_scope(&profile), &card).map_err(|_| CoreError::InvalidInput)
    }
}
