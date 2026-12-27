use super::*;
use crate::engine_v3::anime_show::anime_season;
use serde::Serialize;
use viptv_engine::origin::{metadata_assertions_match, MetadataOrigin};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use viptv_engine::playback::PlaybackRecord;

const STORED_EPISODES: usize = 10000;
const STORED_CARDS: usize = 4;
const AIRED_GRACE_SECS: i64 = 5 * 60;
const ACTIVE_SECS: i64 = 24 * 3600;
const DORMANT_SECS: i64 = 7 * 24 * 3600;
const DORMANT_AFTER_SECS: i64 = 180 * 24 * 3600;
const RETRY_SECS: i64 = 3600;
const CLAIM_SECS: i64 = 15 * 60;
const PLAYING_MILLIS: u64 = 15 * 60 * 1000;
const BATCH: usize = 24;
const CONCURRENCY: usize = 3;
const SERVER_LOOKUPS: usize = 4;
const LOOKUP_SPACING: Duration = Duration::from_millis(250);
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Serialize, Deserialize)]
struct Stored {
    identity: MediaIdentity,
    #[serde(default)]
    parent_identity: Option<MediaIdentity>,
    released_at_millis: Option<u64>,
    #[serde(default)]
    released_at_date: Option<String>,
    aired: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(default)]
    card: Option<Card>,
}

#[derive(Serialize, Deserialize)]
struct Document {
    account_id: i64,
    configuration_revision: u64,
    addon_revision: String,
    episodes: Vec<Stored>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    landscape: Option<String>,
    #[serde(default)]
    origin: Option<MetadataOrigin>,
}

pub(crate) fn series_key(series: &str, order: &str, special: bool) -> String {
    let mut key = crate::simkl::key::media("series", series).into_owned();
    if order != "aired" {
        key.push('|');
        key.push_str(order);
    }
    if special {
        key.push_str("|specials");
    }
    key
}

pub(super) fn row_key(
    origin: Option<&MetadataOrigin>,
    series: &MediaIdentity,
    episode: &MediaIdentity,
) -> Result<Option<String>, ApiError> {
    let Some(at) = &episode.episode else {
        return Ok(None);
    };
    let mut title = bare(series.clone(), None, None);
    title.metadata_origin = origin.cloned();
    let scope = super::super::scoped_library::raw_key(&title)?.0;
    let key = series_key(&series.id, &at.order, at.season_number() == 0);
    Ok(Some(if matches!(scope.as_str(), "shared" | "legacy") {
        key
    } else {
        format!("{scope}|{key}")
    }))
}

fn anchor_key(anchor: &PlaybackRecord) -> Result<Option<String>, ApiError> {
    match &anchor.parent_identity {
        Some(series) => row_key(anchor.metadata_origin.as_ref(), series, &anchor.identity),
        None => Ok(None),
    }
}

pub(super) struct Learned<'a> {
    pub anchor: &'a MediaIdentity,
    pub parent: &'a Card,
    pub episodes: &'a [EpisodeAvailability],
    pub origin: Option<&'a MetadataOrigin>,
    pub configuration_revision: u64,
    pub addon_revision: &'a str,
}

pub(super) fn learn_db(
    db: &Connection,
    app: &App,
    lease: &ResourceLease,
    profile: i64,
    key: &str,
    learned: &Learned,
) -> Result<(), ApiError> {
    let before = Facts::read(db, app, lease, profile)?.told(key, None)?;
    store_db(db, lease, profile, key, learned)?;
    let now = util::now_millis().max(0) as u64;
    if Facts::read(db, app, lease, profile)?.told(key, Some(now))? != before {
        db.execute("INSERT INTO engine_library_revisions VALUES(?1,1) ON CONFLICT(profile_id) DO UPDATE SET revision=revision+1",[profile]).map_err(db_error)?;
    }
    Ok(())
}

fn store_db(
    db: &Connection,
    lease: &ResourceLease,
    profile: i64,
    key: &str,
    learned: &Learned,
) -> Result<(), ApiError> {
    let account_id = lease.principal.account_id().ok_or_else(auth::forbidden)?;
    let held: Option<(Option<String>, i64)> = db
        .query_row(
            "SELECT json_extract(document,'$.episodes[0].identity.id'),failures FROM continuation_releases WHERE profile_id=?1 AND series_id=?2",
            params![profile, key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(db_error)?;
    let now = util::now();
    let mut kept = family(learned.anchor, learned.episodes);
    let position = |id: &str| kept.iter().position(|entry| entry.card.identity.id == id);
    let Some(anchor) = position(&learned.anchor.id) else {
        let failures = held.map_or(0, |(_, failures)| failures) + 1;
        db.execute("INSERT INTO continuation_releases(profile_id,series_id,from_id,checked_at,document,next_check_at,failures) VALUES(?1,?2,?3,?4,NULL,?5,?6) ON CONFLICT(profile_id,series_id) DO UPDATE SET from_id=excluded.from_id,checked_at=excluded.checked_at,next_check_at=excluded.next_check_at,failures=excluded.failures",params![profile,key,learned.anchor.id,now,now + retry_after(failures),failures]).map_err(db_error)?;
        return Ok(());
    };
    let first = held
        .and_then(|(first, _)| position(&first?))
        .map_or(anchor, |first| first.min(anchor));
    let anchor = anchor - first;
    kept.drain(..first);
    kept.truncate(STORED_EPISODES);
    let document = Document {
        account_id,
        configuration_revision: learned.configuration_revision,
        addon_revision: learned.addon_revision.to_owned(),
        episodes: kept
            .into_iter()
            .enumerate()
            .map(|(index, entry)| {
                let full = index <= STORED_CARDS || (anchor..=anchor + STORED_CARDS).contains(&index);
                Stored {
                    identity: entry.card.identity.clone(),
                    parent_identity: entry.card.parent_identity.clone(),
                    released_at_millis: entry.released_at_millis,
                    released_at_date: entry.released_at_date.clone(),
                    aired: entry.aired,
                    title: (!full).then(|| entry.card.title.clone()),
                    card: full.then(|| entry.card.clone()),
                }
            })
            .collect(),
        title: Some(learned.parent.title.clone()),
        landscape: learned.parent.landscape.clone(),
        origin: learned.origin.cloned(),
    };
    let document = serde_json::to_string(&document)
        .map_err(|_| ApiError::from("Release facts unavailable"))?;
    db.execute("INSERT INTO continuation_releases(profile_id,series_id,from_id,checked_at,document,next_check_at,failures) VALUES(?1,?2,?3,?4,?5,?6,0) ON CONFLICT(profile_id,series_id) DO UPDATE SET from_id=excluded.from_id,checked_at=excluded.checked_at,document=excluded.document,next_check_at=excluded.next_check_at,failures=0",params![profile,key,learned.anchor.id,now,document,next_check(now, learned.episodes)]).map_err(db_error)?;
    Ok(())
}

fn family<'a>(
    anchor: &MediaIdentity,
    episodes: &'a [EpisodeAvailability],
) -> Vec<&'a EpisodeAvailability> {
    let Some(at) = episodes
        .iter()
        .find(|entry| entry.card.identity.id == anchor.id && entry.card.identity.kind == anchor.kind)
        .and_then(|entry| entry.card.identity.episode.as_ref())
    else {
        return vec![];
    };
    let mut kept = episodes
        .iter()
        .filter_map(|entry| Some((entry.card.identity.episode.as_ref()?, entry)))
        .filter(|(c, _)| c.order == at.order && (c.season_number() == 0) == (at.season_number() == 0))
        .collect::<Vec<_>>();
    kept.sort_by_key(|(c, entry)| (c.season_number(), c.episode, entry.card.identity.id != anchor.id));
    kept.into_iter().map(|(_, entry)| entry).collect()
}

fn next_check(now: i64, episodes: &[EpisodeAvailability]) -> i64 {
    let now_millis = (now as u64).saturating_mul(1000);
    let releases = episodes.iter().filter_map(|e| e.released_at_millis);
    if let Some(next) = releases.clone().filter(|at| *at > now_millis).min() {
        return (next / 1000) as i64 + AIRED_GRACE_SECS;
    }
    let newest = releases.max().map(|at| (at / 1000) as i64);
    if newest.is_some_and(|at| at < now - DORMANT_AFTER_SECS) {
        now + DORMANT_SECS
    } else {
        now + ACTIVE_SECS
    }
}

fn retry_after(failures: i64) -> i64 {
    RETRY_SECS
        .saturating_mul(1i64 << failures.clamp(1, 20).saturating_sub(1))
        .min(DORMANT_SECS)
}

#[derive(Default)]
pub(crate) struct Watched {
    ids: HashSet<String>,
    coordinates: HashSet<(u32, u32)>,
}
impl Watched {
    pub(crate) fn read<'a>(
        db: &Connection,
        profile: i64,
        series: Option<&str>,
        scoped: impl IntoIterator<Item = (&'a PlaybackRecord, bool)>,
        anchor_counts_own: bool,
    ) -> Result<Self, ApiError> {
        let mut watched = Watched::default();
        for (record, counts_own) in scoped {
            if record.can_resume() || record.completed_at_millis.is_none() {
                continue;
            }
            if let Some(at) = record.identity.episode.as_ref().filter(|at| !anchor_counts_own && !counts_own && at.order == "aired") {
                watched.coordinates.insert((at.season_number(), at.episode));
            }
            watched.ids.insert(record.identity.id.clone());
        }
        let Some(series) = series else {
            return Ok(watched);
        };
        let mut query = db
            .prepare_cached("SELECT id,position,duration,context FROM progress WHERE profile_id=?1 AND type='series' AND title_id=?2")
            .map_err(db_error)?;
        let rows = query
            .query_map(params![profile, series], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, f64>(1)?,
                    r.get::<_, f64>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })
            .map_err(db_error)?;
        for row in rows {
            let (id, position, duration, context) = row.map_err(db_error)?;
            let context: Value = serde_json::from_str(&context).unwrap_or(Value::Null);
            if !crate::library::watched(&json!({"position":position,"duration":duration}), &context)
            {
                continue;
            }
            if let (Some(season), Some(episode)) = (
                context["season"]
                    .as_u64()
                    .and_then(|n| u32::try_from(n).ok()),
                context["episode"]
                    .as_u64()
                    .and_then(|n| u32::try_from(n).ok()),
            ) {
                if !anchor_counts_own && !anime_season(&id) {
                    watched.coordinates.insert((season, episode));
                }
            }
            watched.ids.insert(id);
        }
        Ok(watched)
    }
    fn contains(&self, card: &Card) -> bool {
        self.ids.contains(&card.identity.id)
            || card.identity.episode.as_ref().is_some_and(|c| {
                c.order == "aired"
                    && c.season
                        .is_some_and(|season| self.coordinates.contains(&(season, c.episode)))
            })
    }
}

fn bare(identity: MediaIdentity, parent_identity: Option<MediaIdentity>, title: Option<String>) -> Card {
    Card {
        direct_play: false,
        title: title.unwrap_or_else(|| identity.id.clone()),
        identity,
        category: None,
        metadata: None,
        provider_id: "library".into(),
        subtitle: None,
        description: None,
        poster: None,
        landscape: None,
        logo: None,
        progress: None,
        badges: vec![],
        parent_identity,
        added_at_millis: None,
        released_at_millis: None,
        released_at_date: None,
        metadata_origin: None,
    }
}

pub(crate) struct UpNext {
    pub card: Card,
    pub count: u32,
    pub released_at_millis: Vec<u64>,
    pub new_release_at_millis: Option<u64>,
    pub origin: Option<MetadataOrigin>,
    pub landscape: Option<String>,
}

pub(crate) struct Removed {
    pub at_millis: u64,
    pub hidden: bool,
}

impl Removed {
    pub(crate) fn returned_at(&self, found: &UpNext) -> Option<u64> {
        found.released_at_millis.iter().copied().find(|at| *at > self.at_millis)
    }
}

pub(crate) fn place(removed: Option<&Removed>, found: Option<&UpNext>, played_at: u64) -> Option<u64> {
    let returned_at = removed.zip(found).and_then(|(removed, found)| removed.returned_at(found));
    if removed.is_some_and(|removed| removed.hidden) && returned_at.is_none() {
        return None;
    }
    let returned_at = returned_at.filter(|_| removed.is_some_and(|removed| removed.at_millis >= played_at));
    let new_release_at = found.and_then(|found| found.new_release_at_millis);
    Some(played_at.max(returned_at.max(new_release_at).unwrap_or_default()))
}

pub(crate) struct Verdict {
    pub status: ContinuationStatus,
    pub next: Option<UpNext>,
    pub upcoming: Option<NextEpisode>,
}

struct Known {
    account_id: i64,
    configuration_revision: u64,
    addon_revision: String,
    episodes: Vec<EpisodeAvailability>,
    complete: Vec<bool>,
    title: Option<String>,
    landscape: Option<String>,
    origin: Option<MetadataOrigin>,
}

impl Known {
    fn parse(raw: &str) -> Option<Self> {
        let document = serde_json::from_str::<Document>(raw).ok()?;
        let provider = document
            .episodes
            .iter()
            .find_map(|stored| Some(stored.card.as_ref()?.provider_id.clone()));
        let complete = document.episodes.iter().map(|stored| stored.card.is_some()).collect();
        let origin = document.origin;
        let episodes = document
            .episodes
            .into_iter()
            .map(|stored| EpisodeAvailability {
                card: stored.card.unwrap_or_else(|| {
                    let mut card = bare(stored.identity, stored.parent_identity, stored.title);
                    if let Some(provider) = &provider {
                        card.provider_id = provider.clone();
                    }
                    card.metadata_origin = origin.clone();
                    card
                }),
                released_at_millis: stored.released_at_millis,
                released_at_date: stored.released_at_date,
                aired: stored.aired,
            })
            .collect();
        Some(Self {
            account_id: document.account_id,
            configuration_revision: document.configuration_revision,
            addon_revision: document.addon_revision,
            episodes,
            complete,
            title: document.title,
            landscape: document.landscape,
            origin,
        })
    }

    fn answers(&self, anchor: &PlaybackRecord) -> bool {
        match &anchor.metadata_origin {
            Some(origin) => self.origin.as_ref() == Some(origin),
            None => {
                let shared = |show: &MediaIdentity| super::super::scoped_library::shared_title("series", &show.id).is_some();
                anchor.parent_identity.as_ref().is_some_and(shared)
                    || crate::continuation::same_origin(
                        &anchor.provider_id,
                        self.episodes.first().map(|entry| entry.card.provider_id.as_str()),
                    )
            }
        }
    }

    fn position(&self, anchor: &PlaybackRecord) -> Option<usize> {
        if !self.answers(anchor) {
            return None;
        }
        let at = self
            .episodes
            .iter()
            .position(|entry| entry.card.identity.id == anchor.identity.id)?;
        (anchor.metadata_origin.is_none()
            || metadata_assertions_match(&anchor.card(), &self.episodes[at].card))
        .then_some(at)
    }

    fn ready(&self, anchor: &PlaybackRecord) -> bool {
        self.position(anchor)
            .is_some_and(|at| self.complete.get(at + 1).copied().unwrap_or(true))
    }
}

#[derive(Default)]
pub(super) struct Names {
    pub series: Option<String>,
    pub episode: Option<String>,
}

struct Row {
    from: String,
    checked_at: i64,
    next_check_at: i64,
    failures: i64,
    known: Option<Known>,
}

fn row_db(db: &Connection, profile: i64, key: &str) -> Result<Option<Row>, ApiError> {
    let row: Option<(String, i64, i64, i64, Option<String>)> = db
        .prepare_cached("SELECT from_id,checked_at,next_check_at,failures,document FROM continuation_releases WHERE profile_id=?1 AND series_id=?2")
        .and_then(|mut query| {
            query
                .query_row(params![profile, key], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })
                .optional()
        })
        .map_err(db_error)?;
    Ok(row.map(|(from, checked_at, next_check_at, failures, raw)| Row {
        from,
        checked_at,
        next_check_at,
        failures,
        known: raw.as_deref().and_then(Known::parse),
    }))
}

type Told = (Option<String>, Vec<(String, Option<u64>, Option<bool>, bool)>);

pub(crate) struct Facts<'a> {
    db: &'a Connection,
    lease: &'a ResourceLease,
    profile: i64,
    configuration_revision: u64,
    addon_revision: String,
    served: RefCell<HashMap<String, bool>>,
    latest: RefCell<Option<(String, Option<Rc<Row>>)>>,
}

impl<'a> Facts<'a> {
    pub(crate) fn read(
        db: &'a Connection,
        app: &App,
        lease: &'a ResourceLease,
        profile: i64,
    ) -> Result<Self, ApiError> {
        Ok(Self {
            db,
            lease,
            profile,
            configuration_revision: configuration_revision(db, profile)?,
            addon_revision: app.addons.revision_db(db)?,
            served: RefCell::default(),
            latest: RefCell::default(),
        })
    }

    fn row(&self, key: &str) -> Result<Option<Rc<Row>>, ApiError> {
        if let Some((_, row)) = self.latest.borrow().as_ref().filter(|(held, _)| held == key) {
            return Ok(row.clone());
        }
        let row = row_db(self.db, self.profile, key)?.map(Rc::new);
        *self.latest.borrow_mut() = Some((key.to_owned(), row.clone()));
        Ok(row)
    }

    fn current(&self, known: &Known) -> bool {
        self.configuration_revision == known.configuration_revision
            && self.addon_revision == known.addon_revision
    }

    fn usable(&self, known: &Known) -> bool {
        if self.lease.principal.account_id() != Some(known.account_id) {
            return false;
        }
        let Some(origin) = &known.origin else {
            return self.current(known);
        };
        let Ok(key) = origin.key() else {
            return false;
        };
        *self.served.borrow_mut().entry(key).or_insert_with(|| {
            super::super::origins::validate_assignment_db(self.db, self.lease, origin).is_ok()
        })
    }

    pub(crate) fn verdict(
        &self,
        anchor: &PlaybackRecord,
        watched: &Watched,
        now_millis: u64,
    ) -> Result<Option<Verdict>, ApiError> {
        let Some(key) = anchor_key(anchor)? else {
            return Ok(None);
        };
        let row = self.row(&key)?;
        let Some(known) = row
            .as_ref()
            .and_then(|row| row.known.as_ref())
            .filter(|known| self.usable(known))
        else {
            return Ok(None);
        };
        let Some(at) = known.position(anchor) else {
            return Ok(None);
        };
        let episodes = &known.episodes[at..];
        let from = &episodes[0].card.identity;
        let up_next = |card, count, released_at_millis, new_release_at_millis| Verdict {
            status: ContinuationStatus::Next,
            next: Some(UpNext {
                card,
                count,
                released_at_millis,
                new_release_at_millis,
                origin: known.origin.clone(),
                landscape: known.landscape.clone(),
            }),
            upcoming: None,
        };
        if let Some(found) = viptv_engine::continuation::new_episodes(
            from,
            0,
            episodes,
            |card| watched.contains(card),
            now_millis,
        ) {
            let new = (found.first_released_at_millis > anchor.updated_at_millis)
                .then_some(found.first_released_at_millis);
            return Ok(Some(up_next(found.next, found.count, found.released_at_millis, new)));
        }
        let left = episodes
            .iter()
            .enumerate()
            .filter(|(index, entry)| *index == 0 || !watched.contains(&entry.card))
            .map(|(_, entry)| entry.clone())
            .collect::<Vec<_>>();
        let result = next_episode(from, &left, now_millis);
        Ok(Some(match result.item {
            Some(card) => up_next(card, 1, vec![], None),
            None => Verdict {
                status: result.status,
                next: None,
                upcoming: upcoming_episode(from, &left, now_millis),
            },
        }))
    }

    pub(super) fn landscape(&self, key: &str, episode: &str) -> Result<Option<String>, ApiError> {
        let row = self.row(key)?;
        let Some(known) = row
            .as_ref()
            .and_then(|row| row.known.as_ref())
            .filter(|known| self.lease.principal.account_id() == Some(known.account_id))
        else {
            return Ok(None);
        };
        Ok(known
            .episodes
            .iter()
            .find(|entry| entry.card.identity.id == episode)
            .and_then(|entry| entry.card.landscape.clone())
            .or_else(|| known.landscape.clone()))
    }

    pub(super) fn names(
        &self,
        record: &PlaybackRecord,
        episode: &MediaIdentity,
    ) -> Result<Names, ApiError> {
        let Some(key) = anchor_key(record)? else {
            return Ok(Names::default());
        };
        let row = self.row(&key)?;
        let Some(known) = row.as_ref().and_then(|row| row.known.as_ref()).filter(|known| {
            self.lease.principal.account_id() == Some(known.account_id) && known.answers(record)
        }) else {
            return Ok(Names::default());
        };
        let listed = known.episodes.iter().find(|entry| entry.card.identity.id == episode.id);
        let parent = |identity: &Option<MediaIdentity>| identity.as_ref().map(|parent| parent.id.clone());
        Ok(Names {
            // A season's page stands in for its show under another id and another name.
            series: known.title.clone().filter(|_| {
                listed.is_some_and(|entry| parent(&entry.card.parent_identity) == parent(&record.parent_identity))
            }),
            episode: listed.map(|entry| entry.card.title.clone()),
        })
    }

    fn told(&self, key: &str, at_millis: Option<u64>) -> Result<Option<Told>, ApiError> {
        let Some(row) = self.row(key)? else {
            return Ok(None);
        };
        let at = at_millis.unwrap_or((row.checked_at.max(0) as u64).saturating_mul(1000));
        Ok(row.known.as_ref().filter(|known| self.usable(known)).map(|known| {
            let episodes = known
                .episodes
                .iter()
                .map(|entry| {
                    let released = entry.aired != Some(false)
                        && entry
                            .released_at_millis
                            .map_or(entry.aired == Some(true), |date| date <= at);
                    (
                        entry.card.identity.id.clone(),
                        entry.released_at_millis,
                        entry.aired,
                        released,
                    )
                })
                .collect();
            (known.title.clone(), episodes)
        }))
    }

    pub(crate) fn titled(&self, record: &PlaybackRecord) -> Result<bool, ApiError> {
        let Some(key) = anchor_key(record)? else {
            return Ok(true);
        };
        Ok(self
            .row(&key)?
            .as_ref()
            .and_then(|row| row.known.as_ref())
            .is_some_and(|known| known.title.is_some()))
    }

    fn due(&self, key: &str, anchor: &PlaybackRecord, now: i64) -> Result<bool, ApiError> {
        let Some(row) = self.row(key)? else {
            return Ok(true);
        };
        let known = row.known.as_ref();
        Ok(row.next_check_at <= now
            || row.failures == 0
                && known.is_some_and(|known| {
                    !self.current(known)
                        || known.title.is_none()
                        || anchor.metadata_origin.is_some() && !known.answers(anchor)
                })
            || row.from != anchor.identity.id && !known.is_some_and(|known| known.ready(anchor)))
    }
}

pub(crate) fn present(found: &UpNext, anchor: &PlaybackRecord, verified: Option<Card>) -> Card {
    let mut card = verified
        .filter(|card| card.identity == found.card.identity)
        .unwrap_or_else(|| found.card.clone());
    if card.metadata_origin.is_none() {
        card.metadata_origin = found.origin.clone();
    }
    if anchor.poster.is_some() {
        card.poster = anchor.poster.clone();
    }
    if card.landscape.is_none() {
        card.landscape = anchor.landscape.clone();
    }
    card.progress = None;
    mark_new(&mut card, found);
    card
}

pub(crate) fn present_scoped(found: &UpNext, anchor: &PlaybackRecord) -> Card {
    let mut card = found.card.clone();
    card.poster = card.poster.or_else(|| anchor.poster.clone());
    card.landscape = card.landscape.or_else(|| found.landscape.clone());
    mark_new(&mut card, found);
    card
}

fn mark_new(card: &mut Card, found: &UpNext) {
    card.badges.retain(|badge| !is_new_episodes_badge(badge));
    if found.new_release_at_millis.is_some() {
        card.badges.insert(0, new_episodes_badge(found.count));
    }
}

struct Candidate {
    key: String,
    anchor: PlaybackRecord,
}

pub(crate) fn standing_db(
    db: &Connection,
    profile: i64,
    key: &str,
    from: &str,
) -> Result<Option<ContinuationStatus>, ApiError> {
    let now = util::now_millis().max(0) as u64;
    Ok(row_db(db, profile, key)?
        .and_then(|row| row.known)
        .and_then(|known| {
            let at = known.episodes.iter().position(|entry| entry.card.identity.id == from)?;
            let episodes = &known.episodes[at..];
            Some(next_episode(&episodes[0].card.identity, episodes, now).status)
        }))
}

fn runs() -> &'static std::sync::Mutex<HashMap<(usize, i64), bool>> {
    static RUNS: std::sync::OnceLock<std::sync::Mutex<HashMap<(usize, i64), bool>>> =
        std::sync::OnceLock::new();
    RUNS.get_or_init(Default::default)
}

fn finished() -> &'static tokio::sync::Notify {
    static FINISHED: std::sync::OnceLock<tokio::sync::Notify> = std::sync::OnceLock::new();
    FINISHED.get_or_init(Default::default)
}

#[cfg(test)]
pub(crate) async fn wait(app: &App, profile: i64) {
    let key = (Arc::as_ptr(&app.db) as usize, profile);
    tokio::time::timeout(Duration::from_secs(120), async {
        loop {
            let notified = finished().notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let running = runs()
                .lock()
                .is_ok_and(|runs| runs.contains_key(&key));
            if !running {
                return;
            }
            notified.await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("continuation refresh for profile {profile} did not finish"));
}

fn lookups() -> &'static tokio::sync::Semaphore {
    static LOOKUPS: std::sync::OnceLock<tokio::sync::Semaphore> = std::sync::OnceLock::new();
    LOOKUPS.get_or_init(|| tokio::sync::Semaphore::new(SERVER_LOOKUPS))
}

pub(crate) fn schedule(app: &App, lease: &ResourceLease, profile: i64) {
    start(app, lease, profile, None);
}

pub(crate) fn schedule_played(
    app: &App,
    lease: &ResourceLease,
    profile: i64,
    played: PlaybackRecord,
) {
    if played.identity.episode.is_some() && played.parent_identity.is_some() {
        start(app, lease, profile, Some(played));
    }
}

fn start(app: &App, lease: &ResourceLease, profile: i64, played: Option<PlaybackRecord>) {
    let auth::Principal::Account {
        profile_id: Some(selected),
        ..
    } = &lease.principal
    else {
        return;
    };
    if *selected != profile {
        return;
    }
    let key = (Arc::as_ptr(&app.db) as usize, profile);
    {
        let Ok(mut runs) = runs().lock() else {
            return;
        };
        if let Some(again) = runs.get_mut(&key) {
            *again = true;
            return;
        }
        runs.insert(key, false);
    }
    let mut running = Running {
        key,
        _db: app.db.clone(),
        settled: false,
    };
    let app = app.clone().with_lease(lease.clone());
    let lease = lease.clone();
    tokio::spawn(async move {
        let running = &mut running;
        let mut wanted = played.is_none_or(|played| {
            unanswered(&app, &lease, profile, &played).unwrap_or(false)
        });
        loop {
            let batch = if wanted {
                claim(&app, &lease, profile).unwrap_or_default()
            } else {
                vec![]
            };
            if !batch.is_empty() {
                refresh(&app, &lease, profile, batch).await;
                continue;
            }
            let mut runs = runs().lock().unwrap_or_else(|e| e.into_inner());
            if runs.get(&key) == Some(&true) {
                runs.insert(key, false);
                wanted = true;
                continue;
            }
            runs.remove(&key);
            running.settled = true;
            return;
        }
    });
}

struct Running {
    key: (usize, i64),
    _db: Arc<std::sync::Mutex<rusqlite::Connection>>,
    settled: bool,
}

impl Drop for Running {
    fn drop(&mut self) {
        if !self.settled {
            runs()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&self.key);
        }
        finished().notify_waiters();
    }
}

fn unanswered(
    app: &App,
    lease: &ResourceLease,
    profile: i64,
    played: &PlaybackRecord,
) -> Result<bool, ApiError> {
    let Some(key) = anchor_key(played)? else {
        return Ok(false);
    };
    app.read_pool
        .with(|db| Facts::read(db, app, lease, profile)?.due(&key, played, util::now()))?
}

fn claim(app: &App, lease: &ResourceLease, profile: i64) -> Result<Vec<Candidate>, ApiError> {
    let db = app
        .db
        .lock()
        .map_err(|_| ApiError::from("Database unavailable"))?;
    app.require_profile(&db, profile)?;
    lease.validate(&db)?;
    let now = util::now();
    let now_millis = (now.max(0) as u64).saturating_mul(1000);
    let playing_since = now_millis.saturating_sub(PLAYING_MILLIS);
    let facts = Facts::read(&db, app, lease, profile)?;
    let titles = super::super::scoped_library::titles_db(&db, app, profile)?;
    let queue = crate::continuation::queue_items(&db, profile, 0, 50000, true)?;
    let queue = queue["items"].as_array().map_or(&[][..], Vec::as_slice);
    bring_back(&db, app, lease, profile, queue, &titles, &facts, now_millis)?;
    let mut anchors = super::super::scoped_library::anchors(&titles, playing_since, &facts)?;
    if !kids::restricted(&db, &lease.principal)? {
        anchors.extend(legacy_anchors(queue, playing_since));
    }
    let mut newest = HashMap::<String, PlaybackRecord>::new();
    for anchor in anchors {
        let Some(key) = anchor_key(&anchor)? else {
            continue;
        };
        if newest
            .get(&key)
            .is_none_or(|held| held.updated_at_millis < anchor.updated_at_millis)
        {
            newest.insert(key, anchor);
        }
    }
    let mut newest = newest.into_iter().collect::<Vec<_>>();
    newest.sort_by(|(a_key, a), (b_key, b)| {
        b.updated_at_millis
            .cmp(&a.updated_at_millis)
            .then_with(|| a_key.cmp(b_key))
    });
    let mut candidates = Vec::new();
    for (key, anchor) in newest {
        if candidates.len() >= BATCH {
            break;
        }
        if !facts.due(&key, &anchor, now)? {
            continue;
        }
        db.execute("INSERT INTO continuation_releases(profile_id,series_id,from_id,checked_at,document,next_check_at,failures) VALUES(?1,?2,?3,?4,NULL,?5,0) ON CONFLICT(profile_id,series_id) DO UPDATE SET failures=CASE WHEN continuation_releases.from_id=excluded.from_id THEN continuation_releases.failures ELSE 0 END,from_id=excluded.from_id,next_check_at=excluded.next_check_at",params![profile,key,anchor.identity.id,now,now+CLAIM_SECS]).map_err(db_error)?;
        candidates.push(Candidate { key, anchor });
    }
    Ok(candidates)
}

type Titles = super::super::scoped_library::Titles;
type Dropped = HashSet<super::super::scoped_library::Key>;

pub(crate) fn settle_removals(
    db: &Connection,
    app: &App,
    lease: &ResourceLease,
    profile: i64,
) -> Result<Dropped, ApiError> {
    if !crate::continuation::has_removals(db, profile).map_err(db_error)? {
        return Ok(Dropped::new());
    }
    let facts = Facts::read(db, app, lease, profile)?;
    let titles = super::super::scoped_library::titles_db(db, app, profile)?;
    let queue = crate::continuation::queue_items(db, profile, 0, 50000, true)?;
    let queue = queue["items"].as_array().map_or(&[][..], Vec::as_slice);
    bring_back(db, app, lease, profile, queue, &titles, &facts, util::now_millis().max(0) as u64)
}

fn bring_back(
    db: &Connection,
    app: &App,
    lease: &ResourceLease,
    profile: i64,
    queue: &[Value],
    titles: &Titles,
    facts: &Facts,
    now_millis: u64,
) -> Result<Dropped, ApiError> {
    let dropped = super::super::scoped_library::dropped_db(db, profile, queue, titles)?;
    super::super::scoped_library::bring_back_db(db, app, profile, titles, &dropped, facts, now_millis)?;
    if kids::restricted(db, &lease.principal)? {
        return Ok(dropped);
    }
    for item in queue {
        let Some(hidden) = item["queue_hidden_at"].as_u64() else {
            continue;
        };
        let Some((anchor, series)) = legacy_anchor(item) else {
            continue;
        };
        let title = item["queue_title_id"].as_str().unwrap_or(&series);
        if dropped.contains(&super::super::scoped_library::queue_key(&anchor, title)) {
            continue;
        }
        let removed = Removed { at_millis: hidden.saturating_mul(1000), hidden: true };
        let watched = watched_db(db, profile, &anchor, &series, titles)?;
        let returned = facts
            .verdict(&anchor, &watched, now_millis)?
            .and_then(|verdict| verdict.next)
            .is_some_and(|found| removed.returned_at(&found).is_some());
        if returned {
            crate::continuation::bring_back(db, profile, "series", title, hidden as i64)
                .map_err(db_error)?;
        }
    }
    Ok(dropped)
}

fn legacy_anchor(item: &Value) -> Option<(PlaybackRecord, String)> {
    if item["type"] != "series" {
        return None;
    }
    let previous = &item["previous_episode"];
    let anchor = super::super::history::record(if previous.is_object() { previous } else { item })?;
    let series = anchor
        .parent_identity
        .as_ref()
        .filter(|_| anchor.identity.episode.is_some())
        .map(|parent| parent.id.clone())?;
    Some((anchor, series))
}

fn legacy_anchors(queue: &[Value], playing_since: u64) -> Vec<PlaybackRecord> {
    queue
        .iter()
        .filter(|item| {
            super::super::history::record(item).is_some_and(|rendered| {
                state(item, &rendered) != ContinuationStatus::Resume
                    || rendered.updated_at_millis >= playing_since
            })
        })
        .filter_map(legacy_anchor)
        .map(|(anchor, _)| anchor)
        .collect()
}

pub(super) fn watched_db(
    db: &Connection,
    profile: i64,
    anchor: &PlaybackRecord,
    series: &str,
    titles: &super::super::scoped_library::Titles,
) -> Result<Watched, ApiError> {
    let key = super::super::scoped_library::queue_key(anchor, series);
    let scoped = titles
        .get(&key)
        .into_iter()
        .flatten()
        .map(|saved| (&saved.value, super::super::scoped_library::unplaced(saved)));
    Watched::read(db, profile, Some(series), scoped, anime_season(&anchor.identity.id))
}

async fn refresh(app: &App, lease: &ResourceLease, profile: i64, candidates: Vec<Candidate>) {
    use futures::StreamExt;
    let Ok((configuration, _)) = configuration::read(app, lease, profile) else {
        for candidate in &candidates {
            failed(app, profile, &candidate.key, &candidate.anchor.identity.id);
        }
        return;
    };
    let revision = configuration.scope.revision;
    futures::stream::iter(candidates)
        .map(|candidate| async move {
            let Ok(_permit) = lookups().acquire().await else {
                return;
            };
            tokio::time::sleep(LOOKUP_SPACING).await;
            let key = candidate.key.clone();
            let from = candidate.anchor.identity.id.clone();
            if refresh_one(app, lease, profile, revision, candidate).await.is_err() {
                failed(app, profile, &key, &from);
            }
        })
        .buffer_unordered(CONCURRENCY)
        .collect::<Vec<_>>()
        .await;
}

fn failed(app: &App, profile: i64, key: &str, from: &str) {
    let Ok(db) = app.db.lock() else {
        return;
    };
    let now = util::now();
    let failures: i64 = db
        .query_row(
            "SELECT failures FROM continuation_releases WHERE profile_id=?1 AND series_id=?2 AND from_id=?3",
            params![profile, key, from],
            |r| r.get(0),
        )
        .unwrap_or(0)
        + 1;
    let _ = db.execute(
        "UPDATE continuation_releases SET failures=?4,next_check_at=?5 WHERE profile_id=?1 AND series_id=?2 AND from_id=?3",
        params![profile, key, from, failures, now + retry_after(failures)],
    );
}

async fn refresh_one(
    app: &App,
    lease: &ResourceLease,
    profile: i64,
    configuration: u64,
    candidate: Candidate,
) -> Result<(), ApiError> {
    let addon_revision = app.addons.revision()?;
    let input = NextEpisodeRequest {
        identity: candidate.anchor.identity.clone(),
        parent_identity: candidate.anchor.parent_identity.clone(),
    };
    validate(&input.identity, input.parent_identity.as_ref())?;
    let origin = candidate.anchor.metadata_origin.as_ref();
    let (parent, episodes) = if let Some(origin) = origin {
        let (provider, addon) = super::super::origins::selectors(app, None, None, Some(origin))?;
        let explicit = super::super::search::request_origin(app, provider.as_deref(), addon)?;
        tokio::time::timeout(
            LOOKUP_TIMEOUT,
            super::metadata::document(
                app,
                lease,
                profile,
                &input,
                explicit.as_ref(),
                Some(origin),
                true,
            ),
        )
        .await
        .map_err(|_| ApiError::from("Metadata unavailable"))??
    } else {
        super::metadata::series_document(app, lease, profile, &input, true, LOOKUP_TIMEOUT).await?
    };
    if input
        .parent_identity
        .as_ref()
        .is_none_or(|expected| !super::metadata::answers(&parent, expected))
    {
        return Err("Metadata returned a different parent".into());
    }
    let db = app
        .db
        .lock()
        .map_err(|_| ApiError::from("Database unavailable"))?;
    lease.validate(&db)?;
    app.require_profile(&db, profile)?;
    if configuration_revision(&db, profile)? != configuration
        || app.addons.revision_db(&db)? != addon_revision
    {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "Profile configuration changed".into(),
        ));
    }
    let from: Option<String> = db
        .query_row(
            "SELECT from_id FROM continuation_releases WHERE profile_id=?1 AND series_id=?2",
            params![profile, candidate.key],
            |r| r.get(0),
        )
        .optional()
        .map_err(db_error)?;
    if from.as_deref() != Some(candidate.anchor.identity.id.as_str()) {
        return Ok(());
    }
    learn_db(
        &db,
        app,
        lease,
        profile,
        &candidate.key,
        &Learned {
            anchor: &input.identity,
            parent: &parent,
            episodes: &episodes,
            origin: origin.or(parent.metadata_origin.as_ref()),
            configuration_revision: configuration,
            addon_revision: &addon_revision,
        },
    )
}
