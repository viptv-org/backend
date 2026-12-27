use crate::identity::MediaIdentity;
use crate::presentation::Card;
use facet::Facet;
use serde::{Deserialize, Serialize};

pub const COMPLETION_PERCENT: u64 = 90;
pub const REWATCH_PERCENT: u64 = 5;
pub const REWATCH_UNKNOWN_LENGTH_MILLIS: u64 = 180_000;
pub const PAST_LENGTH_MILLIS: u64 = 60_000;

pub fn reached_completion(position_millis: u64, duration_millis: u64) -> bool {
    duration_millis > 0
        && position_millis > 0
        && position_millis.saturating_mul(100) >= duration_millis.saturating_mul(COMPLETION_PERCENT)
}

pub fn reached_rewatch(position_millis: u64, duration_millis: u64) -> bool {
    duration_millis > 0
        && position_millis.saturating_mul(100) >= duration_millis.saturating_mul(REWATCH_PERCENT)
}

pub fn kept_length(position_millis: u64, duration_millis: u64, stored_millis: u64) -> u64 {
    if duration_millis > 0 || reached_completion(position_millis, stored_millis) {
        duration_millis
    } else {
        stored_millis
    }
}

pub fn begins_rewatch(position_millis: u64, duration_millis: u64, finished_length_millis: u64) -> bool {
    if duration_millis > 0 {
        reached_rewatch(position_millis, duration_millis)
    } else if finished_length_millis == 0 {
        position_millis >= REWATCH_UNKNOWN_LENGTH_MILLIS
    } else {
        let past_it = position_millis > finished_length_millis.saturating_add(PAST_LENGTH_MILLIS);
        reached_rewatch(position_millis, finished_length_millis)
            && (past_it || !reached_completion(position_millis, finished_length_millis))
    }
}

pub fn reached_completion_seconds(position: f64, duration: f64) -> bool {
    position.is_finite()
        && duration.is_finite()
        && duration > 0.0
        && position > 0.0
        && position * 100.0 >= duration * COMPLETION_PERCENT as f64
}

#[derive(Clone, Debug, Serialize, Deserialize, Facet)]
pub struct PlaybackRecord {
    #[serde(default)]
    pub times_watched: Option<u64>,
    #[serde(default)]
    pub presentation: Option<Card>,
    pub identity: MediaIdentity,
    pub provider_id: String,
    pub title: String,
    pub poster: Option<String>,
    pub landscape: Option<String>,
    pub position_millis: u64,
    pub duration_millis: u64,
    pub updated_at_millis: u64,
    pub completed_at_millis: Option<u64>,
    #[serde(default)]
    pub parent_identity: Option<MediaIdentity>,
    #[serde(default,skip_serializing_if="Option::is_none")]
    pub metadata_origin:Option<crate::origin::MetadataOrigin>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Facet)]
pub struct HistoryEntry {
    pub card: Card,
    pub updated_at_millis: u64,
    pub completed_at_millis: Option<u64>,
    #[serde(default)]
    pub resume_active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode_title: Option<String>,
}

impl From<&PlaybackRecord> for HistoryEntry {
    fn from(record: &PlaybackRecord) -> Self {
        let mut card = record.card();
        let mut episode_title = None;
        if let Some(series) = record.series_title() {
            episode_title = record.episode_title().map(str::to_owned);
            card.title = series.to_owned();
        }
        Self {
            card,
            updated_at_millis: record.updated_at_millis,
            completed_at_millis: record.completed_at_millis,
            resume_active: record.can_resume(),
            episode_title,
        }
    }
}

impl PlaybackRecord {
    pub fn card(&self) -> Card {
        let subtitle = if self.can_resume() {
            resume_caption(
                &self.identity,
                (self.duration_millis > 0)
                    .then(|| self.duration_millis.saturating_sub(self.position_millis)),
            )
        } else if self.completed_at_millis.is_some() {
            Some("Watched".into())
        } else {
            None
        };
        let mut card = self.presentation.clone().unwrap_or_else(|| Card {
            metadata_origin:self.metadata_origin.clone(),
            direct_play: false,
            identity: self.identity.clone(),
            provider_id: self.provider_id.clone(),
            title: self.title.clone(),
            subtitle: subtitle.clone(),
            description: None,
            poster: self.poster.clone(),
            landscape: self.landscape.clone(),
            logo: None,
            progress: self.progress(),
            badges: vec![],
            parent_identity: self.parent_identity.clone(),
            added_at_millis: None,
            released_at_millis: None,
            released_at_date: None,
            category: None,
            metadata: None,
        });
        card.metadata_origin=self.metadata_origin.clone();
        card.identity = self.identity.clone();
        card.parent_identity = self.parent_identity.clone();
        card.progress = self.progress();
        card.subtitle = subtitle;
        card.added_at_millis = None;
        card
    }
    /// The record's own title is the show's name; its presentation carries the episode's.
    pub fn series_title(&self) -> Option<&str> {
        self.identity.episode.as_ref()?;
        (self.episode_title() != Some(self.title.as_str())).then_some(self.title.as_str())
    }
    pub fn episode_title(&self) -> Option<&str> {
        self.identity.episode.as_ref()?;
        self.presentation.as_ref().map(|card| card.title.as_str())
    }
    pub fn can_resume(&self) -> bool {
        self.position_millis > 0
            && if self.duration_millis > 0 {
                !reached_completion(self.position_millis, self.duration_millis)
            } else {
                self.completed_at_millis
                    .is_none_or(|completed| completed < self.updated_at_millis)
            }
    }
    pub fn finished(&self) -> bool {
        self.completed_at_millis.is_some() && !self.can_resume()
    }
    pub fn stays_finished(&self, position_millis: u64, duration_millis: u64, at_millis: u64) -> bool {
        let finished_length = self.duration_millis.max(self.position_millis);
        self.finished()
            && (!begins_rewatch(position_millis, duration_millis, finished_length)
                || (duration_millis == 0 && self.completed_at_millis >= Some(at_millis)))
    }
    pub fn progress(&self) -> Option<f64> {
        (self.duration_millis > 0)
            .then(|| (self.position_millis as f64 / self.duration_millis as f64).clamp(0.0, 1.0))
    }
}

/// `(show, episode)`. A player started from a card named after its show sends no episode name.
pub fn saved_titles(
    card: &Card,
    series_title: Option<&str>,
    old: Option<&PlaybackRecord>,
) -> (String, String) {
    if card.identity.episode.is_none() {
        return (card.title.clone(), card.title.clone());
    }
    let series = series_title
        .filter(|title| !title.is_empty())
        .or_else(|| old.and_then(PlaybackRecord::series_title))
        .unwrap_or(&card.title);
    let episode = old
        .filter(|_| card.title == series)
        .and_then(PlaybackRecord::episode_title)
        .unwrap_or(&card.title);
    (series.to_owned(), episode.to_owned())
}

pub fn episode_coordinates(identity: &MediaIdentity) -> Option<String> {
    identity
        .episode
        .as_ref()
        .filter(|_| identity.kind == "series")
        .map(|episode| match episode.season {
            Some(season) => format!("S{season} E{}", episode.episode),
            None => format!("E{}", episode.episode),
        })
}

/// Captions use typed episode coordinates, never provider identifier or title parsing.
pub fn resume_caption(identity: &MediaIdentity, remaining_millis: Option<u64>) -> Option<String> {
    let remaining = remaining_millis.map(|millis| {
        if millis < 60000 {
            format!("{}s left", millis.div_ceil(1000))
        } else {
            format!("{}m left", millis.div_ceil(60000))
        }
    });
    match (episode_coordinates(identity), remaining) {
        (Some(episode), Some(remaining)) => Some(format!("{episode} · {remaining}")),
        (episode, remaining) => episode.or(remaining),
    }
}
