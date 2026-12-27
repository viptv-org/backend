use super::*;
use super::anime_show::{anime_season, Places};
use super::continuation::releases;
use super::scoped_library::Stored;
use std::collections::{BTreeSet, HashMap, HashSet};
use viptv_engine::{
    continuation::ContinuationStatus, playback::PlaybackRecord, presentation::Card,
};

pub(crate) const BADGE: &str = "Watched";

#[derive(Default)]
pub(crate) struct Watched {
    titles: HashSet<(String, String)>,
    scoped: BTreeSet<scoped_library::Key>,
}

impl Watched {
    pub(crate) fn load(db: &Connection, profile: i64) -> Result<Self, ApiError> {
        let mut watched = Self::default();
        let mut movies = db
            .prepare("SELECT id,position,duration,context FROM progress WHERE profile_id=?1 AND type='movie' LIMIT 50001")
            .map_err(db_error)?;
        let rows = movies
            .query_map([profile], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?, r.get::<_, f64>(2)?, r.get::<_, String>(3)?))
            })
            .map_err(db_error)?;
        for row in rows {
            let (id, position, duration, context) = row.map_err(db_error)?;
            let context = serde_json::from_str::<Value>(&context).unwrap_or(Value::Null);
            if crate::library::watched(&json!({"position":position,"duration":duration}), &context) {
                watched.insert("movie", &id, &context);
            }
        }
        let mut series = db
            .prepare("WITH ranked AS (SELECT id,title_id,position,duration,context,ROW_NUMBER() OVER(PARTITION BY title_id ORDER BY updated_at DESC,rowid DESC) AS rank FROM progress WHERE profile_id=?1 AND type='series' AND title_id!='') SELECT r.title_id,r.position,r.duration,r.context,c.result,r.id FROM ranked r LEFT JOIN continuation_cache c ON c.profile_id=?1 AND c.series_id=r.title_id AND c.from_id=r.id WHERE r.rank=1 LIMIT 50001")
            .map_err(db_error)?;
        let rows = series
            .query_map([profile], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, f64>(1)?,
                    r.get::<_, f64>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, String>(5)?,
                ))
            })
            .map_err(db_error)?;
        for row in rows {
            let (title, position, duration, context, cached, from) = row.map_err(db_error)?;
            let context = serde_json::from_str::<Value>(&context).unwrap_or(Value::Null);
            if !crate::library::watched(&json!({"position":position,"duration":duration}), &context) {
                continue;
            }
            let special = progress_coordinates(&from, &context).is_some_and(|(season, _)| season == 0);
            let key = releases::series_key(&title, "aired", special);
            let finished = match releases::standing_db(db, profile, &key, &from)? {
                Some(status) => matches!(
                    status,
                    ContinuationStatus::CaughtUp | ContinuationStatus::Upcoming
                ),
                None => cached
                    .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                    .is_some_and(|verdict| {
                        matches!(verdict["status"].as_str(), Some("caught_up" | "upcoming"))
                    }),
            };
            if finished {
                watched.insert("series", &title, &context);
            }
        }
        let mut imported = db
            .prepare("SELECT local_kind,local_id,statistics FROM simkl_import_entries WHERE profile_id=?1 LIMIT 10001")
            .map_err(db_error)?;
        let rows = imported
            .query_map([profile], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
            })
            .map_err(db_error)?;
        for row in rows {
            let (kind, id, statistics) = row.map_err(db_error)?;
            let Ok(statistics) =
                serde_json::from_str::<viptv_engine::library::LibraryStatistics>(&statistics)
            else {
                continue;
            };
            if statistics.watched && statistics.has_unwatched_aired_episodes != Some(true) {
                watched.insert(&kind, &id, &Value::Null);
            }
        }
        let mut scoped = db
            .prepare("SELECT identity_scope,kind,identity_id FROM engine_scoped_records WHERE profile_id=?1 AND record_kind='playback' AND kind='movie' AND json_extract(value,'$.completed_at_millis') IS NOT NULL LIMIT 50001")
            .map_err(db_error)?;
        let rows = scoped
            .query_map([profile], |r| {
                Ok(scoped_library::Key(r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .map_err(db_error)?;
        for key in rows {
            watched.scoped.insert(key.map_err(db_error)?);
        }
        Ok(watched)
    }

    pub(crate) fn for_profile(app: &App, profile: i64) -> Arc<Self> {
        let res = app.read_pool.with(|db| -> Result<Arc<Self>, ApiError> {
            let lib_rev = super::history::revision(db, profile).unwrap_or(0);
            let fp: u64 = db
                .prepare_cached(
                    "SELECT
                        COALESCE((SELECT COUNT(*) * 131 + COALESCE(MAX(updated_at), 0) + COALESCE(SUM(CAST(position AS INTEGER)), 0) FROM progress WHERE profile_id=?1), 0)
                        + COALESCE((SELECT COUNT(*) * 997 FROM simkl_import_entries WHERE profile_id=?1), 0)
                        + COALESCE((SELECT COUNT(*) * 313 FROM continuation_releases WHERE profile_id=?1), 0)
                        + COALESCE((SELECT COUNT(*) * 521 FROM engine_scoped_records WHERE profile_id=?1 AND record_kind='playback'), 0)",
                )
                .and_then(|mut s| s.query_row([profile], |r| r.get::<_, i64>(0)))
                .unwrap_or(0) as u64;
            let key = (profile, lib_rev, fp);
            if let Some(cached) = app.caches.get_watched(key) {
                return Ok(cached);
            }
            let loaded = Arc::new(Self::load(db, profile)?);
            app.caches.put_watched(key, loaded.clone());
            Ok(loaded)
        });
        res.ok().and_then(|inner| inner.ok()).unwrap_or_default()
    }

    fn insert(&mut self, kind: &str, id: &str, context: &Value) {
        if !matches!(kind, "movie" | "series") {
            return;
        }
        self.titles.insert((kind.to_owned(), id.to_owned()));
        if let Some(imdb) = context["imdb_id"].as_str().filter(|v| v.starts_with("tt")) {
            self.titles.insert((kind.to_owned(), imdb.to_owned()));
        }
    }

    pub(crate) fn contains(&self, card: &Card) -> bool {
        let identity = &card.identity;
        if identity.episode.is_some() || !matches!(identity.kind.as_str(), "movie" | "series") {
            return false;
        }
        let shared = |id: &str| self.titles.contains(&(identity.kind.clone(), id.to_owned()));
        if viptv_engine::origin::shared_identity(identity) && shared(&identity.id) {
            return true;
        }
        if identity
            .ids
            .iter()
            .any(|id| id.namespace == "imdb" && id.value.starts_with("tt") && shared(&id.value))
        {
            return true;
        }
        if identity.kind == "movie" {
            if scoped_library::raw_key(card).is_ok_and(|key| self.scoped.contains(&key)) {
                return true;
            }
            let verified = viptv_engine::origin::verified_storage_identity(card);
            if viptv_engine::origin::shared_identity(&verified)
                && self.scoped.contains(&scoped_library::Key(
                    "shared".into(),
                    "movie".into(),
                    verified.id,
                ))
            {
                return true;
            }
        }
        false
    }

    pub(crate) fn mark(&self, card: &mut Card) {
        card.badges.retain(|badge| !badge.eq_ignore_ascii_case(BADGE));
        // The card contract allows 32 badges; never make a valid card invalid.
        if card.badges.len() < 32 && self.contains(card) {
            card.badges.push(BADGE.into());
        }
    }

    pub(crate) fn mark_all<'a>(&self, cards: impl IntoIterator<Item = &'a mut Card>) {
        for card in cards {
            self.mark(card);
        }
    }

    pub(crate) fn mark_values(&self, cards: &mut Value) {
        for value in cards.as_array_mut().into_iter().flatten() {
            if let Ok(mut card) = serde_json::from_value::<Card>(value.clone()) {
                self.mark(&mut card);
                value["badges"] = json!(card.badges);
            }
        }
    }
}

pub(crate) fn strip(card: &mut Card) {
    card.badges.retain(|badge| !badge.eq_ignore_ascii_case(BADGE));
}

pub(crate) fn selected_profile(lease: &ResourceLease) -> Option<i64> {
    let auth::Principal::Account { profile_id, .. } = &lease.principal;
    *profile_id
}

#[derive(Default)]
pub(crate) struct CalendarWatched {
    titles: Watched,
    by_episode_id: HashMap<String, (u64, bool)>,
    by_scoped_key: HashMap<scoped_library::Key, (u64, bool)>,
    by_coordinate: HashMap<(String, u32, u32), (u64, bool)>,
    by_season: HashMap<(String, u32, u32), (u64, bool)>,
}

fn record_state<K: Eq + std::hash::Hash>(
    map: &mut HashMap<K, (u64, bool)>,
    key: K,
    updated: u64,
    watched: bool,
) {
    match map.get_mut(&key) {
        Some(existing) if updated < existing.0 => {}
        Some(existing) if updated == existing.0 => existing.1 |= watched,
        Some(existing) => *existing = (updated, watched),
        None => {
            map.insert(key, (updated, watched));
        }
    }
}

fn progress_coordinates(id: &str, context: &Value) -> Option<(u32, u32)> {
    if let Some(episode) = context["episode"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
    {
        let season = context["season"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(1);
        return Some((season, episode));
    }
    let parts: Vec<&str> = id.rsplitn(3, ':').collect();
    if parts.len() == 3 {
        if let (Ok(season), Ok(episode)) = (parts[1].parse::<u32>(), parts[0].parse::<u32>()) {
            return Some((season, episode));
        }
    }
    let parts: Vec<&str> = id.split(':').collect();
    if parts.len() == 3 && matches!(parts[0], "kitsu" | "mal" | "anilist" | "anidb") {
        if let Ok(episode) = parts[2].parse::<u32>() {
            return Some((1, episode));
        }
    }
    None
}

impl CalendarWatched {
    pub(crate) fn load(db: &Connection, profile: i64) -> Result<Self, ApiError> {
        let mut out = Self {
            titles: Watched::load(db, profile)?,
            ..Self::default()
        };
        let mut progress = db
            .prepare("SELECT id,title_id,position,duration,updated_at,context FROM progress WHERE profile_id=?1 AND lower(type) NOT IN ('movie','live','channel') LIMIT 50001")
            .map_err(db_error)?;
        let rows = progress
            .query_map([profile], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, f64>(2)?,
                    r.get::<_, f64>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, String>(5)?,
                ))
            })
            .map_err(db_error)?;
        for row in rows {
            let (id, title_id, position, duration, updated, raw_context) = row.map_err(db_error)?;
            let context = serde_json::from_str::<Value>(&raw_context).unwrap_or(Value::Null);
            let watched = crate::library::watched(
                &json!({"position": position, "duration": duration}),
                &context,
            );
            let updated_millis = u64::try_from(updated).unwrap_or(0).saturating_mul(1000);
            record_state(&mut out.by_episode_id, id.clone(), updated_millis, watched);
            if let Some((season, episode)) = progress_coordinates(&id, &context) {
                if anime_season(&title_id) && !id.starts_with("tt") {
                    record_state(&mut out.by_season, (title_id, season, episode), updated_millis, watched);
                    continue;
                }
                let mut parent_keys = Vec::new();
                if !title_id.is_empty() {
                    parent_keys.push(title_id.clone());
                    if title_id.starts_with("tt") {
                        parent_keys.push(format!("imdb:{title_id}"));
                    }
                }
                if let Some(series_id) = context["series_id"].as_str().filter(|s| !s.is_empty()) {
                    parent_keys.push(series_id.to_owned());
                    if series_id.starts_with("tt") {
                        parent_keys.push(format!("imdb:{series_id}"));
                    }
                }
                if let Some(imdb) = context["imdb_id"].as_str().filter(|s| s.starts_with("tt")) {
                    parent_keys.push(imdb.to_owned());
                    parent_keys.push(format!("imdb:{imdb}"));
                }
                for key in parent_keys {
                    record_state(
                        &mut out.by_coordinate,
                        (key, season, episode),
                        updated_millis,
                        watched,
                    );
                }
            }
        }
        let mut scoped = db
            .prepare("SELECT identity_scope,kind,identity_id,lookup_id,value FROM engine_scoped_records WHERE profile_id=?1 AND record_kind='playback' AND lower(kind) NOT IN ('movie','live','channel') LIMIT 50001")
            .map_err(db_error)?;
        let rows = scoped
            .query_map([profile], |r| {
                Ok((
                    scoped_library::Key(r.get(0)?, r.get(1)?, r.get(2)?),
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })
            .map_err(db_error)?;
        for row in rows {
            let (key, lookup_id, raw) = row.map_err(db_error)?;
            let Ok(record) = PlaybackRecord::read(&raw) else {
                continue;
            };
            let watched = !record.can_resume() && record.completed_at_millis.is_some();
            let updated_millis = record.updated_at_millis;
            record_state(
                &mut out.by_episode_id,
                key.2.clone(),
                updated_millis,
                watched,
            );
            if !lookup_id.is_empty() {
                record_state(&mut out.by_episode_id, lookup_id, updated_millis, watched);
            }
            record_state(&mut out.by_scoped_key, key.clone(), updated_millis, watched);
            if let (Some(parent), Some(ep)) = (&record.parent_identity, &record.identity.episode) {
                let mut numbers = (ep.season_number(), ep.episode);
                if scoped_library::anime_season_episode(&record.card()) {
                    if key.2 == record.identity.id {
                        record_state(&mut out.by_season, (parent.id.clone(), numbers.0, numbers.1), updated_millis, watched);
                        continue;
                    }
                    numbers = progress_coordinates(&key.2, &Value::Null).unwrap_or(numbers);
                }
                let mut parent_keys = vec![parent.id.clone()];
                if parent.id.starts_with("tt") {
                    parent_keys.push(format!("imdb:{}", parent.id));
                }
                for external in &parent.ids {
                    parent_keys.push(format!("{}:{}", external.namespace, external.value));
                }
                for parent_key in parent_keys {
                    record_state(
                        &mut out.by_coordinate,
                        (parent_key, numbers.0, numbers.1),
                        updated_millis,
                        watched,
                    );
                }
            }
        }
        Ok(out)
    }

    pub(crate) fn is_watched(
        &self,
        places: &mut Places,
        card: &Card,
        episode_card: Option<&Card>,
        keys: &[String],
        season: Option<u32>,
        episode: Option<u32>,
    ) -> bool {
        let season_episode = episode_card.filter(|episode| scoped_library::anime_season_episode(episode));
        let shown = season_episode.and_then(|episode| places.episode(episode).ok().flatten());
        let mut best: Option<(u64, bool)> = None;
        let mut consider = |candidate: Option<&(u64, bool)>| {
            if let Some(&(updated, watched)) = candidate {
                match best {
                    None => best = Some((updated, watched)),
                    Some((prev, _)) if updated > prev => {
                        best = Some((updated, watched));
                    }
                    Some((prev, prev_watched)) if updated == prev => {
                        best = Some((prev, prev_watched | watched));
                    }
                    _ => {}
                }
            }
        };
        if let Some(ep) = episode_card {
            if let Ok(key) = scoped_library::raw_key(ep) {
                consider(self.by_scoped_key.get(&key));
            }
            consider(self.by_episode_id.get(&ep.identity.id));
        }
        let mut numbers = season.zip(episode);
        if let Some((show, tvdb)) = &shown {
            let key = scoped_library::placed_key(show, *tvdb);
            consider(self.by_scoped_key.get(&key));
            consider(self.by_episode_id.get(&key.2));
            numbers = Some((tvdb.season, tvdb.episode));
        }
        if let Some((season, episode)) = numbers {
            if let Some(own) = season_episode.filter(|_| shown.is_none()) {
                let title = own.parent_identity.as_ref().unwrap_or(&own.identity);
                consider(self.by_season.get(&(title.id.clone(), season, episode)));
            } else {
                for key in keys {
                    consider(self.by_coordinate.get(&(key.clone(), season, episode)));
                }
            }
        }
        if let Some((_, watched)) = best {
            return watched;
        }
        if episode_card.is_none() && season.is_none() && episode.is_none() {
            return self.titles.contains(card);
        }
        false
    }
}
