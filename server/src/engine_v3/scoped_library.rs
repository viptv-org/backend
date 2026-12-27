use super::anime_show::{anime_season, Places, TvdbEpisode};
use super::continuation::{releases, replay};
use super::*;
use std::collections::{hash_map::Entry as Slot, BTreeMap, HashMap, HashSet};
use viptv_engine::{
    continuation::{ContinuationEntry, ContinuationStatus, NextEpisode},
    library::{Entry, LibraryMembershipSnapshot, LibraryStatistics},
    origin::{
        metadata_assertions_match, shared_identity, verified_storage_identity, ScopedMediaIdentity,
    },
    playback::{PlaybackRecord, PAST_LENGTH_MILLIS},
    presentation::Card,
};

pub(crate) mod corrections;

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub(crate) struct Key(pub String, pub String, pub String);
#[derive(Clone)]
pub(crate) struct Saved<T> {
    pub key: Key,
    pub value: T,
    pub added: Option<u64>,
    pub updated: u64,
    pub verified: bool,
}
fn invalid() -> ApiError {
    "Invalid scoped library record".into()
}
fn conflict() -> ApiError {
    ApiError(
        StatusCode::CONFLICT,
        "Saved metadata is ambiguous. Select the exact saved title.".into(),
    )
}
fn encode<T: serde::Serialize>(v: &T) -> Result<String, ApiError> {
    serde_json::to_string(v).map_err(|_| invalid())
}
fn decode<T: serde::de::DeserializeOwned>(v: &str) -> Result<T, ApiError> {
    serde_json::from_str(v).map_err(|_| invalid())
}
pub(super) trait Stored: Sized {
    fn read(raw: &str) -> Result<Self, ApiError>;
}
impl Stored for Card {
    fn read(raw: &str) -> Result<Self, ApiError> {
        decode(raw)
    }
}
impl Stored for Value {
    fn read(raw: &str) -> Result<Self, ApiError> {
        decode(raw)
    }
}
impl Stored for PlaybackRecord {
    fn read(raw: &str) -> Result<Self, ApiError> {
        #[derive(Deserialize)]
        struct Finish {
            _current_completed: Option<bool>,
        }
        let mut record: Self = decode(raw)?;
        if finish_time_decides(&record) && decode::<Finish>(raw)?._current_completed == Some(true) {
            record.completed_at_millis = Some(record.updated_at_millis);
        }
        Ok(record)
    }
}
// `can_resume` only has the times to go by when the length isn't known, and an older first finish would lose.
fn finish_time_decides(record: &PlaybackRecord) -> bool {
    record.duration_millis == 0 && record.completed_at_millis.is_some_and(|at| at < record.updated_at_millis)
}
fn now() -> u64 {
    util::now_millis().max(0) as u64
}
const EARLIEST_EVENT_MILLIS: u64 = 1_577_836_800_000;

pub(crate) fn late_time(reported: u64) -> Option<u64> {
    (reported >= EARLIEST_EVENT_MILLIS && reported.saturating_add(300_000) < now()).then_some(reported)
}
pub(crate) fn event_time(reported: u64) -> u64 {
    late_time(reported).unwrap_or_else(now)
}
pub(crate) fn observed_time(reported: u64) -> u64 {
    if reported >= EARLIEST_EVENT_MILLIS { reported.min(now()) } else { now() }
}
pub(crate) fn shared_title(kind: &str, id: &str) -> Option<Key> {
    let title = viptv_engine::identity::MediaIdentity {
        id: id.into(),
        kind: kind.into(),
        ids: Vec::new(),
        episode: None,
        edition: None,
    };
    shared_identity(&title).then(|| Key("shared".into(), title.kind, title.id))
}
pub(crate) fn raw_key(card: &Card) -> Result<Key, ApiError> {
    Ok(Key(
        if shared_identity(&card.identity)
            && (!card.identity.id.starts_with("simkl:")
                || card
                    .metadata_origin
                    .as_ref()
                    .is_some_and(|o| o.provider_id == "simkl"))
        {
            "shared".into()
        } else if let Some(o) = &card.metadata_origin {
            o.key().map_err(|_| invalid())?
        } else {
            "legacy".into()
        },
        card.identity.kind.clone(),
        card.identity.id.clone(),
    ))
}
fn verified_key(card: &Card) -> Result<Key, ApiError> {
    let mut c = card.clone();
    c.identity = anime_show_identity(card).unwrap_or_else(|| verified_storage_identity(card));
    raw_key(&c)
}
fn anime_show_identity(card: &Card) -> Option<viptv_engine::identity::MediaIdentity> {
    let title = card.parent_identity.as_ref().unwrap_or(&card.identity);
    if card.identity.kind != "series" || !anime_season(&title.id) {
        return None;
    }
    let mut season = card.clone();
    season.identity.id = "season".into();
    if let Some(parent) = &mut season.parent_identity {
        parent.id = "season".into();
    }
    Some(verified_storage_identity(&season)).filter(shared_identity)
}
struct Import {
    kind: String,
    id: String,
    card: String,
}
fn import_lookup(card: &Card) -> Option<&viptv_engine::identity::MediaIdentity> {
    card.metadata_origin
        .as_ref()
        .is_some_and(|origin| origin.provider_id == "simkl")
        .then(|| card.parent_identity.as_ref().unwrap_or(&card.identity))
}
fn import_db(db: &Connection, profile: i64, lookup: &viptv_engine::identity::MediaIdentity) -> Result<Option<Import>, ApiError> {
    db.query_row("SELECT local_kind,local_id,card FROM simkl_import_entries WHERE profile_id=?1 AND remote_kind=?2 AND remote_id=?3",params![profile,lookup.kind,lookup.id],|r|Ok(Import { kind: r.get(0)?, id: r.get(1)?, card: r.get(2)? })).optional().map_err(db_error)
}
fn imported_key(db: &Connection, profile: i64, card: &Card) -> Result<Option<Key>, ApiError> {
    let Some(lookup) = import_lookup(card) else {
        return Ok(None);
    };
    match import_db(db, profile, lookup)? {
        Some(import) => imported_as(&import, lookup, card),
        None => Ok(None),
    }
}
fn imported_as(import: &Import, lookup: &viptv_engine::identity::MediaIdentity, card: &Card) -> Result<Option<Key>, ApiError> {
    let mut imported: Card = decode(&import.card)?;
    imported.identity.id = lookup.id.clone();
    imported.identity.kind = lookup.kind.clone();
    imported.metadata_origin = card.metadata_origin.clone();
    let mut expected = card.clone();
    expected.identity = lookup.clone();
    expected.parent_identity = None;
    if !metadata_assertions_match(&imported, &expected) {
        return Err(conflict());
    }
    let mut identity = lookup.clone();
    identity.kind = import.kind.clone();
    identity.id = import.id.clone();
    if let Some(episode) = &card.identity.episode {
        if episode.order != "aired" {
            return Err(invalid());
        }
        let season = episode.season_number();
        identity.id = format!("{}:{season}:{}", identity.id, episode.episode);
        identity.episode = Some(episode.clone());
    }
    if !shared_identity(&identity) {
        return Err(conflict());
    }
    if identity.id == card.identity.id {
        return Ok(None);
    }
    Ok(Some(Key("shared".into(), identity.kind, identity.id)))
}
fn verified_key_db(db: &Connection, profile: i64, card: &Card) -> Result<Key, ApiError> {
    Ok(imported_key(db, profile, card)?.unwrap_or(verified_key(card)?))
}
fn season_show(title: &viptv_engine::identity::MediaIdentity) -> Option<Key> {
    if title.kind != "series" || !anime_season(&title.id) {
        return None;
    }
    let mut named = title.ids.iter().filter(|id| id.namespace == "imdb").map(|id| id.value.as_str());
    let show = named.next()?;
    named.all(|other| other == show).then(|| shared_title("series", show))?
}
pub(crate) fn anime_season_episode(card: &Card) -> bool {
    let title = card.parent_identity.as_ref().unwrap_or(&card.identity);
    card.identity.kind == "series"
        && card.identity.episode.is_some()
        && !card.identity.id.starts_with("tt")
        && anime_season(&title.id)
}
pub(super) fn unplaced(saved: &Saved<PlaybackRecord>) -> bool {
    saved.key.2 == saved.value.identity.id && anime_season_episode(&saved.value.card())
}
pub(super) fn placed_key(show: &str, shown: TvdbEpisode) -> Key {
    Key("shared".into(), "series".into(), format!("{show}:{}:{}", shown.season, shown.episode))
}
/// The show's key of a season's episode. Only the season's known place names it, never the episode's own numbers.
fn shown_key(places: &mut Places, card: &Card) -> Result<Option<Key>, ApiError> {
    Ok(places.episode(card)?.map(|(show, shown)| placed_key(&show, shown)))
}
/// Where the newest state of a card is: a season keeps an episode whose place in the show wasn't known.
fn stored_key_db(db: &Connection, profile: i64, card: &Card) -> Result<Key, ApiError> {
    if !anime_season_episode(card) {
        return verified_key_db(db, profile, card);
    }
    let own = raw_key(card)?;
    let Some(shown) = shown_key(&mut Places::new(db, profile), card)? else {
        return Ok(own);
    };
    Ok(if newer_db(db, profile, &own, &shown)? { own } else { shown })
}
fn newer_db(db: &Connection, profile: i64, key: &Key, other: &Key) -> Result<bool, ApiError> {
    let written = |key: &Key| -> Result<Option<u64>, ApiError> {
        let record = by_key::<PlaybackRecord>(db, profile, "playback", key)?;
        let row = legacy_playback_key(db, profile, key)?;
        Ok(record.into_iter().chain(row).map(|saved| saved.updated).max())
    };
    Ok(written(key)? > written(other)?)
}
fn promotable_simkl(card: &Card, key: &Key) -> bool {
    key.0 == "shared"
        && card
            .metadata_origin
            .as_ref()
            .is_some_and(|o| o.provider_id == "simkl")
        && card.identity.id.starts_with("simkl:")
        && shared_identity(&card.identity)
}
pub(crate) fn init(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS engine_scoped_records(profile_id INTEGER NOT NULL REFERENCES profiles(id) ON DELETE CASCADE,record_kind TEXT NOT NULL,identity_scope TEXT NOT NULL,kind TEXT NOT NULL,identity_id TEXT NOT NULL,lookup_origin TEXT NOT NULL,lookup_id TEXT NOT NULL,lookup_identity TEXT NOT NULL,value TEXT NOT NULL,added_at_millis INTEGER,updated_at_millis INTEGER NOT NULL,verified INTEGER NOT NULL,PRIMARY KEY(profile_id,record_kind,identity_scope,kind,identity_id));CREATE INDEX IF NOT EXISTS engine_scoped_lookup ON engine_scoped_records(profile_id,record_kind,kind,lookup_origin,lookup_id);
 CREATE INDEX IF NOT EXISTS engine_scoped_home_favorites ON engine_scoped_records(profile_id,added_at_millis DESC,json_extract(value,'$.title') COLLATE NOCASE,kind,identity_id) WHERE record_kind='favorite';
 CREATE TABLE IF NOT EXISTS engine_verified_lookup_bindings(profile_id INTEGER NOT NULL REFERENCES profiles(id) ON DELETE CASCADE,lookup_origin TEXT NOT NULL,kind TEXT NOT NULL,lookup_id TEXT NOT NULL,identity_scope TEXT NOT NULL,identity_id TEXT NOT NULL,lookup_identity TEXT NOT NULL,card TEXT NOT NULL,verified_at INTEGER NOT NULL,PRIMARY KEY(profile_id,lookup_origin,kind,lookup_id,identity_scope,identity_id));
 CREATE TABLE IF NOT EXISTS engine_scoped_queue_hidden(profile_id INTEGER NOT NULL REFERENCES profiles(id) ON DELETE CASCADE,identity_scope TEXT NOT NULL,kind TEXT NOT NULL,identity_id TEXT NOT NULL,PRIMARY KEY(profile_id,identity_scope,kind,identity_id));
 CREATE TABLE IF NOT EXISTS engine_scoped_queue_hidden_times(profile_id INTEGER NOT NULL REFERENCES profiles(id) ON DELETE CASCADE,identity_scope TEXT NOT NULL,kind TEXT NOT NULL,identity_id TEXT NOT NULL,removed_at_millis INTEGER NOT NULL,PRIMARY KEY(profile_id,identity_scope,kind,identity_id));
 INSERT OR IGNORE INTO engine_scoped_queue_hidden_times(profile_id,identity_scope,kind,identity_id,removed_at_millis) SELECT h.profile_id,h.identity_scope,h.kind,h.identity_id,1000*COALESCE((SELECT t.hidden_at FROM queue_hidden_times t WHERE h.identity_scope='shared' AND t.profile_id=h.profile_id AND t.type=h.kind AND t.title_id=h.identity_id),strftime('%s','now')) FROM engine_scoped_queue_hidden h;
 CREATE TRIGGER IF NOT EXISTS engine_scoped_queue_hidden_times_insert AFTER INSERT ON engine_scoped_queue_hidden BEGIN INSERT OR REPLACE INTO engine_scoped_queue_hidden_times(profile_id,identity_scope,kind,identity_id,removed_at_millis) VALUES(NEW.profile_id,NEW.identity_scope,NEW.kind,NEW.identity_id,1000*strftime('%s','now')); END;
 CREATE TRIGGER IF NOT EXISTS engine_scoped_queue_hidden_times_delete AFTER DELETE ON engine_scoped_queue_hidden BEGIN DELETE FROM engine_scoped_queue_hidden_times WHERE profile_id=OLD.profile_id AND identity_scope=OLD.identity_scope AND kind=OLD.kind AND identity_id=OLD.identity_id; END;")?;
    for table in [
        "engine_scoped_records",
        "engine_scoped_queue_hidden",
        "engine_scoped_queue_hidden_times",
    ] {
        for (op, row) in [("INSERT", "NEW"), ("UPDATE", "NEW"), ("DELETE", "OLD")] {
            db.execute_batch(&format!("CREATE TRIGGER IF NOT EXISTS engine_library_{table}_{op} AFTER {op} ON {table} BEGIN INSERT INTO engine_library_revisions(profile_id,revision) SELECT {row}.profile_id,1 WHERE EXISTS(SELECT 1 FROM profiles WHERE id={row}.profile_id) ON CONFLICT(profile_id) DO UPDATE SET revision=revision+1; END;"))?;
        }
    }
    Ok(())
}
const COMPLETION_RULE_MIGRATION: i64 = 6;

pub(crate) fn migrate_completion_rule(db: &Connection) -> rusqlite::Result<()> {
    let tx = db.unchecked_transaction()?;
    let done: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version=?1)",
        [COMPLETION_RULE_MIGRATION],
        |row| row.get(0),
    )?;
    if done {
        return Ok(());
    }
    let records = tx
        .prepare("SELECT rowid,value FROM engine_scoped_records WHERE record_kind='playback' AND json_extract(value,'$._current_completed') IS NOT 1")?
        .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (rowid, raw) in records {
        let Ok(mut value) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let Ok(record) = serde_json::from_value::<PlaybackRecord>(value.clone()) else {
            continue;
        };
        if !viptv_engine::playback::reached_completion(record.position_millis, record.duration_millis) {
            continue;
        }
        if record.completed_at_millis.is_none() {
            value["completed_at_millis"] = json!(record.updated_at_millis);
            if let Some(count) = record.times_watched {
                value["times_watched"] = json!(count.saturating_add(1));
            }
        }
        value["_current_completed"] = Value::Bool(true);
        tx.execute(
            "UPDATE engine_scoped_records SET value=?2 WHERE rowid=?1",
            params![rowid, value.to_string()],
        )?;
    }
    tx.execute(
        "INSERT INTO schema_migrations(version,applied_at) VALUES(?1,?2)",
        params![COMPLETION_RULE_MIGRATION, util::now()],
    )?;
    tx.commit()
}
fn rows<T: Stored>(
    db: &Connection,
    profile: i64,
    kind: &str,
    limit: usize,
) -> Result<Vec<Saved<T>>, ApiError> {
    let mut q=db.prepare("SELECT identity_scope,kind,identity_id,value,added_at_millis,updated_at_millis,verified FROM engine_scoped_records WHERE profile_id=?1 AND record_kind=?2 ORDER BY identity_scope,kind,identity_id LIMIT ?3").map_err(db_error)?;
    let values = q
        .query_map(params![profile, kind, limit + 1], |r| {
            Ok((
                Key(r.get(0)?, r.get(1)?, r.get(2)?),
                r.get::<_, String>(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
            ))
        })
        .map_err(db_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(db_error)?;
    if values.len() > limit {
        return Err("Library exceeds its bounded item limit".into());
    }
    values
        .into_iter()
        .map(|(key, value, added, updated, verified)| {
            Ok(Saved {
                key,
                value: T::read(&value)?,
                added,
                updated,
                verified,
            })
        })
        .collect()
}
fn count_db(db: &Connection, profile: i64, kind: &str) -> Result<usize, ApiError> {
    db.query_row(
        "SELECT count(*) FROM engine_scoped_records WHERE profile_id=?1 AND record_kind=?2",
        params![profile, kind],
        |r| r.get(0),
    )
    .map_err(db_error)
}
pub(super) fn by_key<T: Stored>(
    db: &Connection,
    profile: i64,
    kind: &str,
    key: &Key,
) -> Result<Option<Saved<T>>, ApiError> {
    let row:Option<(String,Option<u64>,u64,bool)>=db.query_row("SELECT value,added_at_millis,updated_at_millis,verified FROM engine_scoped_records WHERE profile_id=?1 AND record_kind=?2 AND identity_scope=?3 AND kind=?4 AND identity_id=?5",params![profile,kind,key.0,key.1,key.2],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional().map_err(db_error)?;
    row.map(|(value, added, updated, verified)| {
        Ok(Saved {
            key: key.clone(),
            value: T::read(&value)?,
            added,
            updated,
            verified,
        })
    })
    .transpose()
}
const PROGRESS_ROW: &str = "SELECT json_object('id',p.id,'type',p.type,'name',p.name,'poster',p.poster,'position',p.position,'duration',p.duration,'updated_at',p.updated_at,'context',p.context,'series_id',p.title_id),w.count,p.type AS type,CASE WHEN p.title_id='' THEN p.id ELSE p.title_id END AS title,p.id FROM progress p LEFT JOIN engine_watch_counts w ON w.profile_id=p.profile_id AND w.type=p.type AND w.id=p.id";

fn progress_row(raw: &str, count: Option<u64>) -> Result<(PlaybackRecord, bool), ApiError> {
    let mut item: Value = decode(raw)?;
    let context: Value = decode(item["context"].as_str().unwrap_or("{}"))?;
    super::history::restore(&mut item, &context);
    crate::library::add_watch_fields(&mut item, &context);
    if let Ok(context) = matching_context(&context) {
        item.as_object_mut()
            .ok_or_else(invalid)?
            .extend(context.as_object().ok_or_else(invalid)?.clone());
    }
    let mut record = super::history::record(&item).ok_or_else(invalid)?;
    record.times_watched = count;
    Ok((record, context["progress_corrected"] == true))
}

pub(super) fn legacy_playback_key(
    db: &Connection,
    profile: i64,
    key: &Key,
) -> Result<Option<Saved<PlaybackRecord>>, ApiError> {
    if key.0 == "legacy" && !anime_season(&key.2) {
        return Ok(None);
    }
    let raw:Option<(String,Option<u64>)>=db.query_row(&format!("{PROGRESS_ROW} WHERE p.profile_id=?1 AND p.type=?2 AND p.id=?3"),params![profile,key.1,key.2],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(db_error)?;
    let Some((raw, count)) = raw else {
        return Ok(None);
    };
    let (record, corrected) = progress_row(&raw, count)?;
    let counts = key.0 == "shared" || anime_season(&key.2) || corrected;
    Ok(counts.then(|| Saved {
        key: key.clone(),
        added: None,
        updated: record.updated_at_millis,
        value: record,
        verified: false,
    }))
}

trait Lookup: Stored {
    fn card(&self) -> Card;
    fn retarget(self, c: Card) -> Self;
}
impl Lookup for Card {
    fn card(&self) -> Card {
        self.clone()
    }
    fn retarget(self, c: Card) -> Self {
        c
    }
}
impl Lookup for PlaybackRecord {
    fn card(&self) -> Card {
        self.card()
    }
    fn retarget(mut self, c: Card) -> Self {
        self.identity = c.identity.clone();
        self.parent_identity = c.parent_identity.clone();
        self.metadata_origin = c.metadata_origin.clone();
        self.provider_id = c.provider_id.clone();
        if self.series_title().is_none() {
            self.title = c.title.clone();
        }
        self.poster = c.poster.clone();
        self.landscape = c.landscape.clone();
        self.presentation = Some(c);
        self
    }
}
fn lookup<T: Lookup>(
    db: &Connection,
    profile: i64,
    kind: &str,
    card: &Card,
) -> Result<Option<Saved<T>>, ApiError> {
    let origin = card
        .metadata_origin
        .as_ref()
        .ok_or_else(invalid)?
        .key()
        .map_err(|_| invalid())?;
    let mut q=db.prepare("SELECT identity_scope,kind,identity_id,value,added_at_millis,updated_at_millis,verified,NULL FROM engine_scoped_records WHERE profile_id=?1 AND record_kind=?2 AND kind=?3 AND lookup_origin=?4 AND lookup_id=?5 UNION ALL SELECT r.identity_scope,r.kind,r.identity_id,r.value,r.added_at_millis,r.updated_at_millis,r.verified,b.card FROM engine_scoped_records r JOIN engine_verified_lookup_bindings b ON b.profile_id=r.profile_id AND b.kind=r.kind AND b.identity_scope=r.identity_scope AND b.identity_id=r.identity_id WHERE r.profile_id=?1 AND r.record_kind=?2 AND r.kind=?3 AND b.lookup_origin=?4 AND b.lookup_id=?5 LIMIT 100002").map_err(db_error)?;
    let results = q
        .query_map(
            params![profile, kind, card.identity.kind, origin, card.identity.id],
            |r| {
                Ok((
                    Key(r.get(0)?, r.get(1)?, r.get(2)?),
                    r.get::<_, String>(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get::<_, Option<String>>(7)?,
                ))
            },
        )
        .map_err(db_error)?;
    let mut candidates = BTreeMap::new();
    for result in results {
        let (key, value, added, updated, verified, binding) = result.map_err(db_error)?;
        let mut value = T::read(&value)?;
        if let Some(binding) = binding {
            value = value.retarget(decode(&binding)?)
        }
        if metadata_assertions_match(card, &value.card()) {
            candidates.insert(
                key.clone(),
                Saved {
                    key,
                    value,
                    added,
                    updated,
                    verified,
                },
            );
        }
    }
    if candidates.len() > 1 {
        return Err(conflict());
    }
    Ok(candidates.into_values().next())
}
fn lookup_for_write<T: Lookup>(
    db: &Connection,
    profile: i64,
    kind: &str,
    card: &Card,
    verified: bool,
    desired: &Key,
) -> Result<Option<Saved<T>>, ApiError> {
    let mut old = if verified {
        by_key::<T>(db, profile, kind, desired)?
    } else {
        None
    };
    if old.is_none() {
        old = lookup::<T>(db, profile, kind, card)?;
    }
    if verified {
        if let Some(saved) = &old {
            let compatible = (desired.0 == "shared" && saved.key == *desired)
                || metadata_assertions_match(&saved.value.card(), card);
            if !compatible {
                if saved.key == *desired {
                    return Err(conflict());
                }
                // A lost alias proof must not fall back to the shared record.
                old = None;
            }
        }
    }
    if old.is_none() && (!verified || desired.0 != "shared") {
        if by_key::<T>(db, profile, kind, desired)?.is_some() {
            return Err(conflict());
        }
    }
    Ok(old)
}
pub(crate) fn validate_current(db: &Connection, app: &App, profile: i64, card: &Card) -> Result<(), ApiError> {
    app.require_profile(db, profile)?;
    let lease = app.request_lease();
    lease.validate(db)?;
    origins::validate_db(
        db,
        lease.principal.account_id().ok_or_else(auth::forbidden)?,
        card.metadata_origin.as_ref().ok_or_else(invalid)?,
    )?;
    origins::validate_assignment_db(
        db,
        &lease,
        card.metadata_origin.as_ref().ok_or_else(invalid)?,
    )?;
    kids::scoped::require_card_db(db, &lease.principal, card)
}
fn evidence<'a>(
    db: &Connection,
    app: &App,
    profile: i64,
    e: &'a origins::MetadataEvidence,
) -> Result<(&'a Card, bool), ApiError> {
    let (card, verified) = match e {
        origins::MetadataEvidence::Verified(c, p) => {
            p.validate(db, &app.request_lease())?;
            (c, true)
        }
        origins::MetadataEvidence::Unverified(c) => (c, false),
    };
    validate_current(db, app, profile, card)?;
    Ok((card, verified))
}
fn remember(db: &Connection, profile: i64, key: &Key, card: &Card) -> Result<(), ApiError> {
    if key.0 != "shared" {
        return Ok(());
    }
    db.execute("INSERT INTO engine_verified_lookup_bindings VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9) ON CONFLICT(profile_id,lookup_origin,kind,lookup_id,identity_scope,identity_id) DO UPDATE SET lookup_identity=excluded.lookup_identity,card=excluded.card,verified_at=excluded.verified_at",params![profile,card.metadata_origin.as_ref().ok_or_else(invalid)?.key().map_err(|_|invalid())?,key.1,card.identity.id,key.0,key.2,encode(&card.identity)?,encode(card)?,now()]).map_err(db_error)?;
    let count: u64 = db
        .query_row(
            "SELECT count(*) FROM engine_verified_lookup_bindings WHERE profile_id=?1",
            [profile],
            |r| r.get(0),
        )
        .map_err(db_error)?;
    if count > 100000 {
        return Err("Library aliases exceed their bounded limit".into());
    }
    Ok(())
}
fn store<T: serde::Serialize>(
    db: &Connection,
    profile: i64,
    kind: &str,
    key: &Key,
    card: &Card,
    value: &T,
    added: Option<u64>,
    updated: u64,
    verified: bool,
) -> Result<(), ApiError> {
    db.execute("INSERT INTO engine_scoped_records VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12) ON CONFLICT(profile_id,record_kind,identity_scope,kind,identity_id) DO UPDATE SET lookup_origin=excluded.lookup_origin,lookup_id=excluded.lookup_id,lookup_identity=excluded.lookup_identity,value=excluded.value,updated_at_millis=excluded.updated_at_millis,verified=excluded.verified",params![profile,kind,key.0,key.1,key.2,card.metadata_origin.as_ref().ok_or_else(invalid)?.key().map_err(|_|invalid())?,card.identity.id,encode(&card.identity)?,encode(value)?,added,updated,verified]).map_err(db_error)?;
    if verified {
        remember(db, profile, key, card)?
    }
    Ok(())
}
pub(super) fn delete_key(db: &Connection, profile: i64, kind: &str, key: &Key) -> Result<usize, ApiError> {
    db.execute("DELETE FROM engine_scoped_records WHERE profile_id=?1 AND record_kind=?2 AND identity_scope=?3 AND kind=?4 AND identity_id=?5",params![profile,kind,key.0,key.1,key.2]).map_err(db_error)
}
fn clean(mut card: Card) -> Card {
    card.progress = None;
    card.added_at_millis = None;
    super::watched::strip(&mut card);
    card
}
pub(crate) fn save_db(
    db: &Connection,
    app: &App,
    profile: i64,
    e: &origins::MetadataEvidence,
) -> Result<Option<viptv_engine::identity::MediaIdentity>, ApiError> {
    let (card, verified) = evidence(db, app, profile, e)?;
    card.validate_library().map_err(|_| invalid())?;
    let desired = if verified { verified_key_db(db, profile, card)? } else { raw_key(card)? };
    let old = lookup_for_write::<Card>(db, profile, "favorite", card, verified, &desired)?
        .filter(|old| !verified || old.verified || metadata_assertions_match(&old.value, card));
    let key = match &old {
        Some(old) if !verified => old.key.clone(),
        _ => desired,
    };
    let mut c = clean(card.clone());
    if !verified {
        if let Some(old) = &old {
            c.identity = old.value.identity.clone();
            c.parent_identity = old.value.parent_identity.clone();
        }
    }
    super::art::fill(&mut c);
    let prior:Option<Option<u64>>=db.query_row("SELECT added_at_millis FROM engine_scoped_records WHERE profile_id=?1 AND record_kind='favorite' AND identity_scope=?2 AND kind=?3 AND identity_id=?4",params![profile,key.0,key.1,key.2],|r|r.get(0)).optional().map_err(db_error)?;
    let legacy: Option<Option<u64>> = if key.0 == "shared" {
        db.query_row(
            "SELECT added_at_millis FROM favorites WHERE profile_id=?1 AND type=?2 AND id=?3",
            params![profile, key.1, key.2],
            |r| r.get(0),
        )
        .optional()
        .map_err(db_error)?
    } else {
        None
    };
    let added_now = prior.is_none() && legacy.is_none() && old.is_none();
    let added = if let Some(added) = prior.or(legacy) {
        added
    } else if let Some(old) = &old {
        old.added
    } else {
        Some(now())
    };
    if count_db(db, profile, "favorite")? >= 10000 && prior.is_none() && old.is_none() {
        return Err("Library exceeds its bounded item limit".into());
    }
    if let Some(old) = old
        .as_ref()
        .filter(|o| verified && o.key != key && (!o.verified || promotable_simkl(card, &o.key)))
    {
        delete_key(db, profile, "favorite", &old.key)?;
    }
    if key.0 == "shared" {
        db.execute(
            "DELETE FROM library_removals WHERE profile_id=?1 AND type=?2 AND id=?3",
            params![profile, key.1, key.2],
        )
        .map_err(db_error)?;
    }
    let stored_verified = verified || old.is_some_and(|o| o.verified);
    store(
        db,
        profile,
        "favorite",
        &key,
        &c,
        &c,
        added,
        now(),
        stored_verified,
    )?;
    if !added_now {
        return Ok(None);
    }
    let mut tracking_identity = c.identity;
    if key.0 == "shared" {
        tracking_identity.kind = key.1;
        tracking_identity.id = key.2;
    }
    if !stored_verified && tracking_identity.id.starts_with("simkl:") {
        tracking_identity.ids.clear();
    }
    Ok(Some(tracking_identity))
}
pub(crate) fn remove_db(
    db: &Connection,
    app: &App,
    profile: i64,
    card: &Card,
) -> Result<Option<viptv_engine::identity::MediaIdentity>, ApiError> {
    app.require_profile(db, profile)?;
    app.request_lease().validate(db)?;
    card.validate_library().map_err(|_| invalid())?;
    card.metadata_origin
        .as_ref()
        .ok_or_else(invalid)?
        .validate()
        .map_err(|_| invalid())?;
    let saved = lookup::<Card>(db, profile, "favorite", card)?;
    let key = if let Some(saved) = &saved {
        kids::scoped::require_card_db(db, &app.identity(), &saved.value)?;
        saved.key.clone()
    } else {
        let key = raw_key(card)?;
        if key.0 != "shared" {
            return Ok(None);
        }
        kids::scoped::require_card_db(db, &app.identity(), card)?;
        imported_key(db, profile, card)?.unwrap_or(key)
    };
    let removed_scoped = delete_key(db, profile, "favorite", &key)? > 0;
    let mut removed_legacy = false;
    if key.0 == "shared" {
        db.execute(
            "INSERT OR IGNORE INTO library_removals(profile_id,type,id)VALUES(?1,?2,?3)",
            params![profile, key.1, key.2],
        )
        .map_err(db_error)?;
        let old:Option<String>=db.query_row("SELECT json_object('id',id,'type',type,'name',name,'poster',poster,'engine_favorite',json(context)) FROM favorites WHERE profile_id=?1 AND type=?2 AND id=?3",params![profile,key.1,key.2],|r|r.get(0)).optional().map_err(db_error)?;
        if let Some(old) = old {
            let item: Value = decode(&old)?;
            let public = super::library::card(&item)
                .is_some_and(|card| raw_key(&card).is_ok_and(|legacy| legacy == key));
            if public {
                removed_legacy = db.execute(
                    "DELETE FROM favorites WHERE profile_id=?1 AND type=?2 AND id=?3",
                    params![profile, key.1, key.2],
                )
                .map_err(db_error)?
                    > 0;
            }
        }
    }
    if !removed_scoped && !removed_legacy {
        return Ok(None);
    }
    let stored_verified = saved.as_ref().is_some_and(|s| s.verified);
    let mut tracking_identity = saved
        .map(|s| s.value.identity)
        .unwrap_or_else(|| card.identity.clone());
    if key.0 == "shared" {
        tracking_identity.kind = key.1;
        tracking_identity.id = key.2;
    }
    if !stored_verified && tracking_identity.id.starts_with("simkl:") {
        tracking_identity.ids.clear();
    }
    Ok(Some(tracking_identity))
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Recorded {
    Title,
    StandIn,
    ShortOpen,
    Corrected,
}
pub(crate) fn record_db(
    db: &Connection,
    app: &App,
    profile: i64,
    record: &PlaybackRecord,
    e: &origins::MetadataEvidence,
    place: Option<&str>,
    ended: bool,
) -> Result<Recorded, ApiError> {
    let (card, verified) = evidence(db, app, profile, e)?;
    let mut duration = record.duration_millis;
    let mut position = record.position_millis;
    viptv_engine::continuation::validate_identity(&card.identity).map_err(|_| invalid())?;
    if position > 604800000
        || duration > 604800000
        || (!ended && duration > 0 && position > duration.saturating_add(PAST_LENGTH_MILLIS))
    {
        return Err(invalid());
    }
    if position == 0 && !ended {
        return Ok(Recorded::Title);
    }
    let own = raw_key(card)?;
    let (desired, old) = if anime_season_episode(card) {
        let shown = verified_key_db(db, profile, card).or_else(|error| if verified { Err(error) } else { Ok(own.clone()) })?;
        let desired = if place == Some(shown.2.as_str()) { shown } else { own };
        let old = by_key::<PlaybackRecord>(db, profile, "playback", &desired)?;
        (desired, old)
    } else {
        let desired = if verified { verified_key_db(db, profile, card)? } else { own };
        let old = lookup_for_write::<PlaybackRecord>(db, profile, "playback", card, verified, &desired)?
            .filter(|old| !verified || old.verified || metadata_assertions_match(&old.value.card(), card));
        (desired, old)
    };
    let key = match &old {
        Some(old) if !verified => old.key.clone(),
        _ => desired,
    };
    crate::gateway::diagnostics::record_key(&key.0, &key.1, &key.2);
    let prior = by_key::<PlaybackRecord>(db, profile, "playback", &key)?
        .or(legacy_playback_key(db, profile, &key)?)
        .or_else(|| old.clone());
    let title = super::stand_in::Title::new(
        &card.identity,
        card.parent_identity.as_ref(),
        card.metadata.as_ref().and_then(|metadata| metadata.runtime_minutes),
    );
    let saved_length = prior
        .as_ref()
        .map(|prior| prior.value.duration_millis.max(prior.value.position_millis));
    if let Some(clip) = super::stand_in::detect(db, profile, &title, saved_length, duration)? {
        crate::gateway::diagnostics::stand_in("progress_write", duration, &clip);
        return Ok(Recorded::StandIn);
    }
    let held = prior.as_ref().map_or(&key, |prior| &prior.key);
    let at = event_time(record.updated_at_millis);
    if super::rewatch::corrected_since(db, profile, &held.1, &held.2, at)?
        || super::rewatch::corrected_since(db, profile, &card.identity.kind, &card.identity.id, at)?
    {
        return Ok(Recorded::Corrected);
    }
    if !ended && super::rewatch::short_open(db, profile, Some(&held.0), &held.1, &held.2, position, duration)? {
        return Ok(Recorded::ShortOpen);
    }
    (position, duration) = super::rewatch::known_length(
        position,
        duration,
        prior.as_ref().map_or(0, |prior| prior.value.duration_millis),
        ended,
    );
    let stored_finish: Option<(Option<bool>, Option<u64>)> = if let Some(prior) = &prior {
        db.query_row("SELECT json_extract(value,'$._current_completed'),json_extract(value,'$.completed_at_millis') FROM engine_scoped_records WHERE profile_id=?1 AND record_kind='playback' AND identity_scope=?2 AND kind=?3 AND identity_id=?4",params![profile,prior.key.0,prior.key.1,prior.key.2],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(db_error)?
    } else {
        None
    };
    let completed = ended || viptv_engine::playback::reached_completion(position, duration);
    let legacy = if completed { legacy_playback_key(db, profile, &key)? } else { None };
    let Some(updated) = super::rewatch::settles_at(prior.as_ref(), legacy.as_ref(), at, completed.then_some(position.max(duration))) else {
        if completed {
            past_watch_db(db, profile, held, at)?;
        }
        return Ok(Recorded::Title);
    };
    let mut c = clean(card.clone());
    if !verified {
        if let Some(old) = &old {
            c.identity = old.value.identity.clone();
            c.parent_identity = old.value.parent_identity.clone();
        }
    }
    super::art::fill(&mut c);
    let series_title = match e {
        origins::MetadataEvidence::Verified(_, proof) => proof.series_title.as_deref(),
        origins::MetadataEvidence::Unverified(_) => record.series_title(),
    };
    let (title, episode_title) =
        viptv_engine::playback::saved_titles(card, series_title, prior.as_ref().map(|prior| &prior.value));
    c.title = episode_title;
    let count = match &prior {
        None => Some(u64::from(completed)),
        Some(old) => old.value.times_watched.map(|n| {
            if completed
                && !stored_finish.and_then(|(completed, _)| completed).unwrap_or(viptv_engine::playback::reached_completion(
                    old.value.position_millis,
                    old.value.duration_millis,
                ))
            {
                n.saturating_add(1)
            } else {
                n
            }
        }),
    };
    let value = PlaybackRecord {
        identity: c.identity.clone(),
        parent_identity: c.parent_identity.clone(),
        metadata_origin: c.metadata_origin.clone(),
        provider_id: c.provider_id.clone(),
        title,
        poster: c.poster.clone(),
        landscape: c.landscape.clone(),
        presentation: Some(c.clone()),
        position_millis: position,
        duration_millis: duration,
        updated_at_millis: updated,
        completed_at_millis: if completed {
            Some(at)
        } else {
            match stored_finish {
                Some((_, finished_at)) => finished_at,
                None => prior.as_ref().and_then(|o| o.value.completed_at_millis),
            }
        },
        times_watched: count,
    };
    if prior.is_none() && count_db(db, profile, "playback")? >= 50000 {
        return Err("History exceeds its bounded item limit".into());
    }
    let saved = Saved { key, value, added: None, updated, verified: verified || old.as_ref().is_some_and(|old| old.verified) };
    let queued = parent_key(&saved)?.unwrap_or_else(|| saved.key.clone());
    let save = replay::Save { observed_at: observed_time(record.updated_at_millis), position_millis: position, completed };
    let removal = replay::Removal::read(db, app, profile, (queued, title_identity(&saved)), prior.as_ref(), save)?;
    if matches!(removal, replay::Removal::Untouched) {
        return Ok(Recorded::Title);
    }
    let Saved { key, value, verified: known, .. } = saved;
    if let Some(old) = old
        .as_ref()
        .filter(|o| verified && o.key != key && (!o.verified || promotable_simkl(card, &o.key)))
    {
        delete_key(db, profile, "playback", &old.key)?;
    }
    let mut stored = serde_json::to_value(&value).map_err(|_| invalid())?;
    stored["_current_completed"] = Value::Bool(completed);
    store(
        db,
        profile,
        "playback",
        &key,
        &c,
        &stored,
        None,
        updated,
        known,
    )?;
    removal.settle(db, app, profile, updated)?;
    Ok(Recorded::Title)
}
pub(super) fn past_watch_db(db: &Connection, profile: i64, key: &Key, at: u64) -> Result<(), ApiError> {
    db.execute("UPDATE engine_scoped_records SET value=json_set(value,'$.completed_at_millis',?1,'$.times_watched',CASE WHEN json_type(value,'$.times_watched')='integer' THEN json_extract(value,'$.times_watched')+1 ELSE json_extract(value,'$.times_watched') END) WHERE profile_id=?2 AND record_kind='playback' AND identity_scope=?3 AND kind=?4 AND identity_id=?5 AND json_extract(value,'$.completed_at_millis') IS NULL",params![at,profile,key.0,key.1,key.2]).map_err(db_error)?;
    if key.0 == "shared" {
        db.execute("UPDATE engine_watch_counts SET count=1 WHERE profile_id=?1 AND type=?2 AND id=?3 AND count=0",params![profile,key.1,key.2]).map_err(db_error)?;
    }
    Ok(())
}
pub(crate) fn last_save_db(
    db: &Connection,
    profile: i64,
    kind: &str,
    id: &str,
) -> Result<Option<Saved<PlaybackRecord>>, ApiError> {
    let key = Key("shared".into(), kind.into(), id.into());
    Ok(legacy_playback_key(db, profile, &key)?.or(by_key(db, profile, "playback", &key)?))
}
pub(crate) fn settle_progress_db(
    db: &Connection,
    profile: i64,
    kind: &str,
    id: &str,
    at: u64,
    finished_length: Option<u64>,
) -> Result<Option<i64>, ApiError> {
    let settled = progress_settles_db(db, profile, kind, id, at, finished_length)?;
    if settled.is_none() && finished_length.is_some() {
        past_watch_db(db, profile, &Key("shared".into(), kind.into(), id.into()), at)?;
    }
    Ok(settled)
}
pub(crate) fn progress_settles_db(
    db: &Connection,
    profile: i64,
    kind: &str,
    id: &str,
    at: u64,
    finished_length: Option<u64>,
) -> Result<Option<i64>, ApiError> {
    let key = Key("shared".into(), kind.into(), id.into());
    let row = legacy_playback_key(db, profile, &key)?;
    let record = by_key(db, profile, "playback", &key)?;
    Ok(super::rewatch::settles_at(row.as_ref(), record.as_ref(), at, finished_length)
        .map(|settled| settled_seconds(settled, at)))
}
pub(crate) fn saved_length_db(db: &Connection, profile: i64, kind: &str, id: &str) -> Result<u64, ApiError> {
    let row: Option<f64> = db
        .query_row(
            "SELECT duration FROM progress WHERE profile_id=?1 AND type=?2 AND id=?3 AND duration>0",
            params![profile, kind, id],
            |r| r.get(0),
        )
        .optional()
        .map_err(db_error)?;
    if let Some(seconds) = row {
        return Ok((seconds * 1000.0).round() as u64);
    }
    let record = by_key::<PlaybackRecord>(db, profile, "playback", &Key("shared".into(), kind.into(), id.into()))?;
    Ok(record.map_or(0, |saved| saved.value.duration_millis))
}
pub(super) fn settled_seconds(settled_at: u64, at: u64) -> i64 {
    (settled_at / 1000) as i64 + i64::from(settled_at > at)
}
pub(crate) fn finished(value: &Value, record: &PlaybackRecord) -> bool {
    value["_current_completed"]
        .as_bool()
        .unwrap_or_else(|| !record.can_resume() && record.completed_at_millis.is_some())
}
/// An app that shows an episode under its show may send the show's name for it.
pub(crate) fn episode_name(
    db: &Connection,
    profile: i64,
    kind: &str,
    id: &str,
    name: &str,
) -> Result<String, ApiError> {
    use rusqlite::OptionalExtension;
    let known = db.query_row("SELECT json_extract(value,'$.presentation.title') FROM engine_scoped_records WHERE profile_id=?1 AND record_kind='playback' AND kind=?2 AND (identity_id=?3 OR lookup_id=?3) AND json_extract(value,'$.title')=?4 ORDER BY updated_at_millis DESC LIMIT 1",params![profile, kind, id, name], |r| r.get::<_, Option<String>>(0)).optional().map_err(db_error)?;
    Ok(known.flatten().unwrap_or_else(|| name.to_owned()))
}
/// A correction rewrites the title's engine record; the returned seconds are what the correction settled on.
pub(crate) fn correct_db(
    db: &Connection,
    profile: i64,
    kind: &str,
    id: &str,
    position_millis: u64,
    duration_millis: u64,
    watched: bool,
    at_millis: u64,
) -> Result<Option<(f64, f64)>, ApiError> {
    let mut query = db.prepare("SELECT identity_scope,kind,identity_id,value FROM engine_scoped_records WHERE profile_id=?1 AND record_kind='playback' AND kind=?2 AND (identity_id=?3 OR lookup_id=?3) ORDER BY updated_at_millis DESC LIMIT 32").map_err(db_error)?;
    let rows = query
        .query_map(params![profile, kind, id], |r| {
            Ok((Key(r.get(0)?, r.get(1)?, r.get(2)?), r.get::<_, String>(3)?))
        })
        .map_err(db_error)?;
    let mut settled = None;
    for row in rows {
        let (key, raw) = row.map_err(db_error)?;
        let mut record: PlaybackRecord = decode(&raw)?;
        let was_completed = record.completed_at_millis.is_some();
        let duration = if duration_millis > 0 {
            duration_millis
        } else {
            record.duration_millis
        };
        let mut position = position_millis;
        if watched && position == 0 {
            position = duration;
        }
        if duration > 0 {
            position = position.min(duration);
        }
        let completed = watched || viptv_engine::playback::reached_completion(position, duration);
        record.times_watched = record.times_watched.map(|n| match (was_completed, completed) {
            (false, true) => n.saturating_add(1),
            (true, false) => n.saturating_sub(1),
            _ => n,
        });
        record.completed_at_millis = if completed {
            record.completed_at_millis.or(Some(at_millis))
        } else {
            None
        };
        record.position_millis = position;
        record.duration_millis = duration;
        record.updated_at_millis = at_millis;
        let mut value = serde_json::to_value(&record).map_err(|_| invalid())?;
        value["_current_completed"] = Value::Bool(completed);
        db.execute("UPDATE engine_scoped_records SET value=?1,updated_at_millis=?2 WHERE profile_id=?3 AND record_kind='playback' AND identity_scope=?4 AND kind=?5 AND identity_id=?6",params![value.to_string(),at_millis,profile,key.0,key.1,key.2]).map_err(db_error)?;
        settled.get_or_insert((position as f64 / 1000.0, duration as f64 / 1000.0));
    }
    Ok(settled)
}
pub(crate) fn playback_db(
    db: &Connection,
    app: &App,
    profile: i64,
) -> Result<Vec<Saved<PlaybackRecord>>, ApiError> {
    let principal = app.identity();
    let restricted = kids::restricted(db, &principal)?;
    let mut records = rows::<PlaybackRecord>(db, profile, "playback", 50000)?;
    corrections::adopt_db(db, profile, &mut records)?;
    records.retain(|s| kids::scoped::require_card(db, &principal, restricted, &s.value.card()).is_ok());
    Ok(records)
}
pub(crate) fn favorites_db(
    db: &Connection,
    app: &App,
    profile: i64,
) -> Result<Vec<Saved<Card>>, ApiError> {
    let principal = app.identity();
    let restricted = kids::restricted(db, &principal)?;
    let mut records = rows::<Card>(db, profile, "favorite", 10000)?;
    records.retain(|s| kids::scoped::require_card(db, &principal, restricted, &s.value).is_ok());
    for s in &mut records {
        s.value.added_at_millis = s.added;
        s.value.progress = None;
        super::art::fill(&mut s.value);
    }
    Ok(records)
}
pub(crate) fn membership_db(
    db: &Connection,
    app: &App,
    profile: i64,
    result: &mut LibraryMembershipSnapshot,
    mut logical_keys: std::collections::BTreeSet<Key>,
) -> Result<(), ApiError> {
    use viptv_engine::{identity::MediaIdentity, origin::MetadataOrigin};
    let principal = app.identity();
    let restricted = kids::restricted(db, &principal)?;
    let mut seen = std::collections::BTreeSet::new();
    let mut bytes = 0usize;
    // Read only the bounded identity columns: full cards for 10k memberships do not fit.
    let mut q=db.prepare("SELECT identity_scope,kind,identity_id,lookup_origin,lookup_identity,json_extract(value,'$.parent_identity') FROM engine_scoped_records WHERE profile_id=?1 AND record_kind='favorite' ORDER BY identity_scope,kind,identity_id LIMIT 10001").map_err(db_error)?;
    let mut count = 0;
    for row in q
        .query_map([profile], |r| {
            Ok((
                Key(r.get(0)?, r.get(1)?, r.get(2)?),
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<String>>(5)?,
            ))
        })
        .map_err(db_error)?
    {
        count += 1;
        if count > 10000 {
            return Err("Library exceeds its bounded item limit".into());
        }
        let (key, raw_origin, raw_identity, raw_parent) = row.map_err(db_error)?;
        let origin: MetadataOrigin = decode(&raw_origin)?;
        let identity: MediaIdentity = decode(&raw_identity)?;
        let parent: Option<MediaIdentity> = raw_parent.as_deref().map(decode).transpose()?;
        bytes += raw_origin.len() + raw_identity.len() + raw_parent.as_ref().map_or(0, String::len);
        if bytes > 16 * 1024 * 1024 {
            return Err(invalid());
        }
        if kids::scoped::require_identity(
            db,
            &principal,
            restricted,
            &origin,
            &identity,
            parent.as_ref(),
        )
        .is_err()
        {
            continue;
        }
        logical_keys.insert(key.clone());
        if key.0 == "shared" {
            let mut shared = identity.clone();
            shared.id = key.2;
            shared.kind = key.1;
            shared.ids.clear();
            result.identities.push(shared);
        }
        seen.insert((raw_origin, raw_identity));
        result.scoped_identities.push(ScopedMediaIdentity {
            metadata_origin: origin,
            identity,
        });
    }
    let mut q=db.prepare("SELECT b.lookup_origin,b.lookup_identity,json_extract(b.card,'$.parent_identity') FROM engine_verified_lookup_bindings b JOIN engine_scoped_records r ON r.profile_id=b.profile_id AND r.record_kind='favorite' AND r.kind=b.kind AND r.identity_scope=b.identity_scope AND r.identity_id=b.identity_id WHERE b.profile_id=?1 ORDER BY b.lookup_origin,b.lookup_id,b.identity_id LIMIT 100001").map_err(db_error)?;
    let mut count = 0;
    for row in q
        .query_map([profile], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })
        .map_err(db_error)?
    {
        count += 1;
        if count > 100000 {
            return Err(invalid());
        }
        let (raw_origin, raw_identity, raw_parent) = row.map_err(db_error)?;
        bytes += raw_origin.len() + raw_identity.len() + raw_parent.as_ref().map_or(0, String::len);
        if bytes > 16 * 1024 * 1024 {
            return Err(invalid());
        }
        let origin: MetadataOrigin = decode(&raw_origin)?;
        let identity: MediaIdentity = decode(&raw_identity)?;
        let parent: Option<MediaIdentity> = raw_parent.as_deref().map(decode).transpose()?;
        if kids::scoped::require_identity(
            db,
            &principal,
            restricted,
            &origin,
            &identity,
            parent.as_ref(),
        )
        .is_ok()
            && seen.insert((raw_origin, raw_identity))
        {
            result.scoped_identities.push(ScopedMediaIdentity {
                metadata_origin: origin,
                identity,
            });
        }
        if seen.len() > 100000 {
            return Err(invalid());
        }
    }
    result
        .identities
        .sort_by(|a, b| (&a.kind, &a.id).cmp(&(&b.kind, &b.id)));
    result
        .identities
        .dedup_by(|a, b| a.kind == b.kind && a.id == b.id);
    if logical_keys.len() > 10000 || encode(result)?.len() > 16 * 1024 * 1024 {
        return Err("Library exceeds its bounded item limit".into());
    }
    Ok(())
}
pub(crate) fn entries_db(
    db: &Connection,
    app: &App,
    profile: i64,
) -> Result<Vec<(Key, Entry)>, ApiError> {
    let history = playback_db(db, app, profile)?;
    let mut by_title: BTreeMap<Key, Vec<&Saved<PlaybackRecord>>> = BTreeMap::new();
    for record in &history {
        by_title.entry(record.key.clone()).or_default().push(record);
        if let Some(parent) = parent_key(record)? {
            if parent != record.key {
                by_title.entry(parent).or_default().push(record);
            }
        }
    }
    favorites_db(db, app, profile)?
        .into_iter()
        .map(|s| {
            let mut statistics = LibraryStatistics::empty(s.value.identity.clone());
            statistics.metadata_origin = s.value.metadata_origin.clone();
            let matched = by_title.get(&s.key).map(Vec::as_slice).unwrap_or(&[]);
            statistics.last_watched_millis = matched
                .iter()
                .filter(|p| p.value.position_millis > 0 || p.value.completed_at_millis.is_some())
                .map(|p| p.updated)
                .max();
            statistics.watched = matched
                .iter()
                .any(|p| p.value.completed_at_millis.is_some());
            let episodes = matched.iter().any(|p| p.value.identity.episode.is_some());
            statistics.times_watched = if episodes {
                None
            } else {
                matched.iter().try_fold(0u64, |n, p| {
                    p.value.times_watched.map(|v| n.saturating_add(v))
                })
            };
            if episodes {
                statistics.watched_episode_count = Some(
                    matched
                        .iter()
                        .filter(|p| p.value.completed_at_millis.is_some())
                        .count() as u64,
                )
            }
            Ok((
                s.key,
                Entry {
                    card: s.value,
                    statistics,
                },
            ))
        })
        .collect()
}
fn parent_key(s: &Saved<PlaybackRecord>) -> Result<Option<Key>, ApiError> {
    let Some(parent) = &s.value.parent_identity else {
        return Ok(None);
    };
    if let Some(show) = season_show(parent).filter(|_| unplaced(s)) {
        return Ok(Some(show));
    }
    if s.key.0 == "shared" {
        let mut identity = s.value.identity.clone();
        identity.id = s.key.2.clone();
        if shared_identity(&identity) && identity.episode.is_some() {
            let parts = identity.id.rsplitn(3, ':').collect::<Vec<_>>();
            if parts.len() == 3 {
                return Ok(Some(Key("shared".into(), "series".into(), parts[2].into())));
            }
        }
    }
    let mut card = s.value.card();
    card.identity = parent.clone();
    card.parent_identity = None;
    Ok(Some(if s.verified {
        verified_key(&card)?
    } else {
        raw_key(&card)?
    }))
}
pub(crate) fn continuation_key_db(
    db: &Connection,
    profile: i64,
    entry: &ContinuationEntry,
) -> Result<Key, ApiError> {
    let mut record = entry.record.clone();
    if record.metadata_origin.is_none() {
        record.metadata_origin = entry.card.metadata_origin.clone();
    }
    let card = record.card();
    let imported = if shared_identity(&card.identity) {
        imported_key(db, profile, &card)?
    } else {
        None
    };
    let own = raw_key(&card)?;
    let saved = Saved {
        key: match imported {
            Some(shown) if !anime_season_episode(&card) || !newer_db(db, profile, &own, &shown)? => shown,
            _ => own,
        },
        updated: record.updated_at_millis,
        value: record,
        added: None,
        verified: false,
    };
    Ok(parent_key(&saved)?.unwrap_or(saved.key))
}
fn removed_db(db: &Connection, profile: i64) -> Result<HashMap<Key, releases::Removed>, ApiError> {
    let mut q = db
        .prepare(
            "SELECT t.identity_scope,t.kind,t.identity_id,t.removed_at_millis,EXISTS(SELECT 1 FROM engine_scoped_queue_hidden h WHERE h.profile_id=t.profile_id AND h.identity_scope=t.identity_scope AND h.kind=t.kind AND h.identity_id=t.identity_id) FROM engine_scoped_queue_hidden_times t WHERE t.profile_id=?1",
        )
        .map_err(db_error)?;
    let rows = q
        .query_map([profile], |r| {
            Ok((
                Key(r.get(0)?, r.get(1)?, r.get(2)?),
                releases::Removed { at_millis: r.get(3)?, hidden: r.get(4)? },
            ))
        })
        .map_err(db_error)?
        .collect::<Result<HashMap<_, _>, _>>()
        .map_err(db_error)?;
    Ok(rows)
}
pub(crate) fn hidden_since_db(db: &Connection, profile: i64, key: &Key) -> Result<Option<u64>, ApiError> {
    if matches!(key.0.as_str(), "legacy" | "shared") {
        return crate::continuation::hidden_since(db, profile, &key.1, &key.2).map_err(db_error);
    }
    Ok(removed_db(db, profile)?.remove(key).filter(|removed| removed.hidden).map(|removed| removed.at_millis))
}
pub(crate) type Titles = BTreeMap<Key, Vec<Saved<PlaybackRecord>>>;

pub(crate) fn queue_key(record: &PlaybackRecord, title: &str) -> Key {
    let kind = &record.identity.kind;
    record
        .parent_identity
        .as_ref()
        .and_then(season_show)
        .or_else(|| shared_title(kind, title))
        .unwrap_or_else(|| Key("legacy".into(), kind.clone(), title.into()))
}

pub(crate) fn queued_seasons_db(
    db: &Connection,
    profile: i64,
    title: &viptv_engine::identity::MediaIdentity,
) -> Result<Vec<Key>, ApiError> {
    let Some(show) = season_show(title).or_else(|| shared_title(&title.kind, &title.id)).filter(|show| show.1 == "series") else {
        return Ok(Vec::new());
    };
    let queue = crate::continuation::queue_items(db, profile, 0, 50000, true)?;
    let mut keys: Vec<Key> = queue["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let title = item["queue_title_id"].as_str()?;
            let belongs = anime_season(title) && queue_key(&super::history::record(item)?, title) == show;
            belongs.then(|| Key("legacy".into(), "series".into(), title.into()))
        })
        .collect();
    if season_show(title).is_some() {
        keys.push(show);
    }
    Ok(keys)
}

/// Titles removed in the middle and not played since, whichever store holds the newest activity.
pub(crate) fn dropped_db(
    db: &Connection,
    profile: i64,
    queue: &[Value],
    titles: &Titles,
) -> Result<HashSet<Key>, ApiError> {
    let mut removed: HashMap<Key, u64> = removed_db(db, profile)?
        .into_iter()
        .filter(|(_, removed)| removed.hidden)
        .map(|(key, removed)| (key, removed.at_millis))
        .collect();
    let mut queued = HashMap::new();
    for item in queue {
        let (Some(hidden_at), Some(record)) = (item["queue_hidden_at"].as_u64(), super::history::record(item)) else {
            continue;
        };
        let key = queue_key(&record, item["queue_title_id"].as_str().unwrap_or_default());
        removed.entry(key.clone()).or_insert(hidden_at.saturating_mul(1000));
        let paused = super::continuation::state(item, &record) == ContinuationStatus::Resume;
        if queued.get(&key).is_none_or(|(played_at, _)| *played_at < record.updated_at_millis) {
            queued.insert(key, (record.updated_at_millis, paused));
        }
    }
    Ok(removed
        .into_iter()
        .filter(|(key, removed_at)| {
            let scoped = titles
                .get(key)
                .and_then(|records| records.iter().max_by_key(|saved| saved.updated))
                .map(|saved| (saved.updated, standing(&saved.value) == Some(ContinuationStatus::Resume)));
            [scoped, queued.get(key).copied()]
                .into_iter()
                .flatten()
                .max_by_key(|(played_at, _)| *played_at)
                .is_some_and(|(played_at, paused)| paused && played_at <= *removed_at)
        })
        .map(|(key, _)| key)
        .collect())
}

pub(crate) fn all_dropped_db(db: &Connection, app: &App, profile: i64) -> Result<HashSet<Key>, ApiError> {
    let titles = titles_db(db, app, profile)?;
    let queue = crate::continuation::queue_items(db, profile, 0, 50000, true)?;
    dropped_db(db, profile, queue["items"].as_array().map_or(&[][..], Vec::as_slice), &titles)
}

pub(crate) fn keep_dropped_db(
    db: &Connection,
    app: &App,
    profile: i64,
    dropped: &HashSet<Key>,
    changed_at: u64,
) -> Result<(), ApiError> {
    if dropped.is_empty() {
        return Ok(());
    }
    let removed_at = now().max(changed_at);
    for key in dropped.difference(&all_dropped_db(db, app, profile)?) {
        match key.0.as_str() {
            "legacy" | "shared" => crate::continuation::hide_at(db, profile, &key.1, &key.2, removed_at),
            _ => set_removal_db(db, profile, key, removed_at, true),
        }
        .map_err(db_error)?;
    }
    Ok(())
}

pub(crate) fn keep_removed_db(
    db: &Connection,
    app: &App,
    profile: i64,
    (kind, title): (&str, &str),
    dropped: &HashSet<Key>,
    corrected_at: u64,
) -> Result<(), ApiError> {
    keep_dropped_db(db, app, profile, dropped, corrected_at)?;
    let own: Option<u64> = db
        .query_row(
            "SELECT MAX(t.removed_at_millis) FROM engine_scoped_queue_hidden h JOIN engine_scoped_queue_hidden_times t USING(profile_id,identity_scope,kind,identity_id) WHERE h.profile_id=?1 AND h.identity_scope!='shared' AND h.kind=?2 AND h.identity_id=?3",
            params![profile, kind, title],
            |r| r.get(0),
        )
        .map_err(db_error)?;
    match own {
        Some(removed_at) => crate::continuation::hide_at(db, profile, kind, title, removed_at).map_err(db_error),
        None => Ok(()),
    }
}

pub(crate) fn finished_since_db(
    db: &Connection,
    profile: i64,
    key: &Key,
    played_at: u64,
) -> Result<bool, ApiError> {
    let row = legacy_playback_key(db, profile, key).ok().flatten();
    let record = by_key::<PlaybackRecord>(db, profile, "playback", key)?;
    Ok([row, record].into_iter().flatten().any(|saved| {
        saved.updated > played_at && saved.value.completed_at_millis.is_some() && !saved.value.can_resume()
    }))
}

pub(crate) fn titles_db(db: &Connection, app: &App, profile: i64) -> Result<Titles, ApiError> {
    let mut titles = Titles::new();
    for saved in playback_db(db, app, profile)? {
        let key = parent_key(&saved)?.unwrap_or_else(|| saved.key.clone());
        titles.entry(key).or_default().push(saved);
    }
    Ok(titles)
}

fn standing(record: &PlaybackRecord) -> Option<ContinuationStatus> {
    if record.can_resume() {
        return Some(ContinuationStatus::Resume);
    }
    record.identity.episode.as_ref()?;
    Some(if record.completed_at_millis.is_some() || record.position_millis > 0 {
        ContinuationStatus::Pending
    } else {
        ContinuationStatus::Resume
    })
}

pub(crate) fn anchors(
    titles: &Titles,
    playing_since: u64,
    facts: &releases::Facts,
) -> Result<Vec<PlaybackRecord>, ApiError> {
    let mut anchors = Vec::new();
    for saved in titles.values().filter_map(|records| series_point(records)) {
        let record = &saved.value;
        let wanted = match standing(record) {
            Some(ContinuationStatus::Resume) => {
                saved.updated >= playing_since
                    || record.series_title().is_none() && !facts.titled(record)?
            }
            status => status.is_some(),
        };
        if wanted {
            anchors.push(record.clone());
        }
    }
    Ok(anchors)
}

struct Onward {
    status: ContinuationStatus,
    next: Option<(Card, releases::UpNext)>,
    upcoming: Option<NextEpisode>,
}

struct Outlook<'a> {
    db: &'a Connection,
    principal: auth::Principal,
    restricted: bool,
    profile: i64,
    facts: &'a releases::Facts<'a>,
    now_millis: u64,
}

impl<'a> Outlook<'a> {
    fn read(
        db: &'a Connection,
        app: &App,
        profile: i64,
        facts: &'a releases::Facts<'a>,
        now_millis: u64,
    ) -> Result<Self, ApiError> {
        let principal = app.identity();
        let restricted = kids::restricted(db, &principal)?;
        Ok(Self { db, principal, restricted, profile, facts, now_millis })
    }

    fn onward(
        &self,
        key: &Key,
        records: &[Saved<PlaybackRecord>],
        anchor: &Saved<PlaybackRecord>,
    ) -> Result<Option<Onward>, ApiError> {
        let record = &anchor.value;
        let watched = releases::Watched::read(
            self.db,
            self.profile,
            (key.0 == "shared").then_some(key.2.as_str()),
            records.iter().map(|saved| (&saved.value, unplaced(saved))),
            unplaced(anchor),
        )?;
        let Some(verdict) = self.facts.verdict(record, &watched, self.now_millis)? else {
            return Ok(None);
        };
        let mut status = verdict.status;
        let next = verdict.next.and_then(|found| {
            let next = releases::present_scoped(&found, record);
            let allowed = next.metadata_origin == record.metadata_origin
                && kids::scoped::require_card(self.db, &self.principal, self.restricted, &next).is_ok();
            if !allowed {
                status = ContinuationStatus::Unavailable;
            }
            allowed.then_some((next, found))
        });
        let upcoming = verdict.upcoming.filter(|next| {
            record.metadata_origin.as_ref().is_some_and(|origin| {
                kids::scoped::require_identity(
                    self.db,
                    &self.principal,
                    self.restricted,
                    origin,
                    &next.identity,
                    record.parent_identity.as_ref(),
                )
                .is_ok()
            })
        });
        Ok(Some(Onward { status, next, upcoming }))
    }
}

pub(crate) fn bring_back_db(
    db: &Connection,
    app: &App,
    profile: i64,
    titles: &Titles,
    dropped: &HashSet<Key>,
    facts: &releases::Facts,
    now_millis: u64,
) -> Result<(), ApiError> {
    let outlook = Outlook::read(db, app, profile, facts, now_millis)?;
    for (key, removed) in removed_db(db, profile)?
        .iter()
        .filter(|(key, removed)| removed.hidden && !dropped.contains(key))
    {
        let Some((records, record)) = titles.get(key).and_then(|records| {
            let record = series_point(records)?;
            standing(&record.value).map(|_| (records, record))
        }) else {
            continue;
        };
        let returned = outlook
            .onward(key, records, record)?
            .and_then(|onward| onward.next)
            .is_some_and(|(_, found)| removed.returned_at(&found).is_some());
        if !returned {
            continue;
        }
        if key.0 == "shared" {
            crate::continuation::bring_back(db, profile, &key.1, &key.2, (removed.at_millis / 1000) as i64)
        } else {
            db.unchecked_transaction().and_then(|tx| {
                unhide_db(&tx, profile, key)?;
                tx.commit()
            })
        }
        .map_err(db_error)?;
    }
    Ok(())
}

pub(crate) fn continuation_db(
    db: &Connection,
    app: &App,
    profile: i64,
    titles: &Titles,
    dropped: &HashSet<Key>,
    facts: &releases::Facts,
    now_millis: u64,
) -> Result<Vec<(Key, u64, ContinuationEntry)>, ApiError> {
    let outlook = Outlook::read(db, app, profile, facts, now_millis)?;
    let removed = removed_db(db, profile)?;
    let mut entries = Vec::new();
    for (key, records) in titles.iter().filter(|(key, _)| !dropped.contains(key)) {
        let played_at = records.iter().map(|saved| saved.updated).max().unwrap_or_default();
        let Some(anchor) = series_point(records) else {
            continue;
        };
        let record = anchor.value.clone();
        let Some(mut status) = standing(&record) else {
            continue;
        };
        let mut card = record.card();
        let mut previous_identity = None;
        let mut next_episode = None;
        let mut found = None;
        if status == ContinuationStatus::Pending {
            card.progress = None;
            card.subtitle = None;
            if let Some(onward) = outlook.onward(key, records, anchor)? {
                status = onward.status;
                next_episode = onward.upcoming;
                if let Some((next, up_next)) = onward.next {
                    previous_identity = Some(record.identity.clone());
                    card = next;
                    found = Some(up_next);
                }
            }
        }
        let Some(order) = releases::place(removed.get(key), found.as_ref(), played_at) else {
            continue;
        };
        entries.push((
            key.clone(),
            order,
            ContinuationEntry {
                card,
                record,
                status,
                previous_identity,
                next_episode,
            },
        ));
    }
    Ok(entries)
}

fn series_point(records: &[Saved<PlaybackRecord>]) -> Option<&Saved<PlaybackRecord>> {
    let newest = records.iter().max_by_key(|saved| saved.updated)?;
    let own = unplaced(newest);
    let counted_alike = |saved: &&Saved<PlaybackRecord>| {
        unplaced(saved) == own
            && (!own || title_identity(saved).id == title_identity(newest).id)
    };
    let order = (!newest.value.can_resume())
        .then(|| newest.value.identity.episode.as_ref().map(|e| e.order.clone()))
        .flatten();
    records.iter().filter(counted_alike).max_by_key(|saved| {
        let episode = order.as_ref().and_then(|order| {
            saved.value.identity.episode.as_ref().filter(|e| &e.order == order)
        });
        (episode.map(|e| (e.season_number(), e.episode)), saved.updated)
    })
}

#[cfg(test)]
#[path = "scoped_library_tests.rs"]
mod tests;

fn played_title_db(
    db: &Connection,
    profile: i64,
    card: &Card,
) -> Result<Option<Saved<PlaybackRecord>>, ApiError> {
    let (Some(origin), Some(parent)) = (&card.metadata_origin, &card.parent_identity) else {
        return Ok(None);
    };
    let title = |parent: &viptv_engine::identity::MediaIdentity| {
        let mut title = card.clone();
        title.identity = parent.clone();
        title.parent_identity = None;
        title
    };
    let expected = title(parent);
    let mut query = db.prepare("SELECT identity_scope,kind,identity_id FROM engine_scoped_records WHERE profile_id=?1 AND record_kind='playback' AND kind=?2 AND lookup_origin=?3 AND json_extract(value,'$.parent_identity.id')=?4 ORDER BY updated_at_millis DESC").map_err(db_error)?;
    let keys = query
        .query_map(
            params![profile, parent.kind, origin.key().map_err(|_| invalid())?, parent.id],
            |r| Ok(Key(r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(db_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(db_error)?;
    let mut found: Option<(Option<Key>, Saved<PlaybackRecord>)> = None;
    for key in keys {
        let Some(saved) = by_key::<PlaybackRecord>(db, profile, "playback", &key)? else {
            continue;
        };
        if saved
            .value
            .parent_identity
            .as_ref()
            .is_none_or(|known| !metadata_assertions_match(&expected, &title(known)))
        {
            continue;
        }
        let key = parent_key(&saved)?;
        match &found {
            Some((held, _)) if *held != key => return Err(conflict()),
            Some(_) => {}
            None => found = Some((key, saved)),
        }
    }
    Ok(found.map(|(_, saved)| saved))
}

fn title_identity(saved: &Saved<PlaybackRecord>) -> &viptv_engine::identity::MediaIdentity {
    saved.value.parent_identity.as_ref().unwrap_or(&saved.value.identity)
}

pub(crate) fn queued_card_db(
    db: &Connection,
    app: &App,
    profile: i64,
    card: &Card,
) -> Result<Option<(Key, viptv_engine::identity::MediaIdentity)>, ApiError> {
    app.require_profile(db, profile)?;
    app.request_lease().validate(db)?;
    card.metadata_origin
        .as_ref()
        .ok_or_else(invalid)?
        .validate()
        .map_err(|_| invalid())?;
    let mut saved = lookup::<PlaybackRecord>(db, profile, "playback", card)?;
    if saved.is_none() {
        for alias in crate::simkl::key::aliases(&card.identity.kind, &card.identity.id) {
            if alias == card.identity.id {
                continue;
            }
            let mut legacy = card.clone();
            legacy.identity.id = alias;
            if let Some(found) = lookup::<PlaybackRecord>(db, profile, "playback", &legacy)? {
                if saved.replace(found).is_some() {
                    return Err(conflict());
                }
            }
        }
    }
    if saved.is_none() {
        saved = played_title_db(db, profile, card)?;
    }
    let Some(saved) = saved else {
        return Ok(None);
    };
    kids::scoped::require_card_db(db, &app.identity(), &saved.value.card())?;
    let key = parent_key(&saved)?.unwrap_or_else(|| saved.key.clone());
    Ok(Some((key, title_identity(&saved).clone())))
}

pub(crate) fn queued_identity_db(
    db: &Connection,
    app: &App,
    profile: i64,
    kind: &str,
    id: &str,
    hidden: bool,
) -> Result<Option<(Key, viptv_engine::identity::MediaIdentity)>, ApiError> {
    let titles = titles_db(db, app, profile)?;
    let named = |key: &Key| {
        let records = titles.get(key).filter(|_| key.1 == kind)?;
        let saved = records
            .iter()
            .find(|saved| key.2 == id || title_identity(saved).id == id)?;
        Some((key.clone(), title_identity(saved).clone()))
    };
    if let Some(found) = titles.keys().filter(|key| key.0 == "shared").find_map(named) {
        return Ok(Some(found));
    }
    if hidden {
        return Ok(None);
    }
    let mut query = db.prepare("SELECT h.identity_scope,h.kind,h.identity_id FROM engine_scoped_queue_hidden h JOIN engine_scoped_queue_hidden_times t USING(profile_id,identity_scope,kind,identity_id) WHERE h.profile_id=?1 AND h.kind=?2 ORDER BY t.removed_at_millis DESC,h.rowid DESC").map_err(db_error)?;
    let keys = query
        .query_map(params![profile, kind], |r| Ok(Key(r.get(0)?, r.get(1)?, r.get(2)?)))
        .map_err(db_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(db_error)?;
    Ok(keys.iter().find_map(named))
}

pub(crate) fn set_hidden_db(
    db: &Connection,
    profile: i64,
    key: &Key,
    hidden: bool,
) -> rusqlite::Result<()> {
    if hidden {
        return set_removal_db(db, profile, key, now(), true);
    }
    db.execute(
        "DELETE FROM engine_scoped_queue_hidden WHERE profile_id=?1 AND identity_scope=?2 AND kind=?3 AND identity_id=?4",
        params![profile, key.0, key.1, key.2],
    )?;
    Ok(())
}

pub(crate) fn set_removal_db(
    db: &Connection,
    profile: i64,
    key: &Key,
    at_millis: u64,
    hidden: bool,
) -> rusqlite::Result<()> {
    if hidden {
        db.execute(
            "INSERT OR IGNORE INTO engine_scoped_queue_hidden VALUES(?1,?2,?3,?4)",
            params![profile, key.0, key.1, key.2],
        )?;
    } else {
        set_hidden_db(db, profile, key, false)?;
    }
    db.execute(
        "INSERT INTO engine_scoped_queue_hidden_times(profile_id,identity_scope,kind,identity_id,removed_at_millis) VALUES(?1,?2,?3,?4,?5) ON CONFLICT(profile_id,identity_scope,kind,identity_id) DO UPDATE SET removed_at_millis=excluded.removed_at_millis",
        params![profile, key.0, key.1, key.2, at_millis],
    )?;
    Ok(())
}

pub(crate) fn unhide_db(db: &Connection, profile: i64, key: &Key) -> rusqlite::Result<()> {
    let removed_at: Option<u64> = db
        .query_row(
            "SELECT removed_at_millis FROM engine_scoped_queue_hidden_times WHERE profile_id=?1 AND identity_scope=?2 AND kind=?3 AND identity_id=?4",
            params![profile, key.0, key.1, key.2],
            |r| r.get(0),
        )
        .optional()?;
    match removed_at {
        Some(at) => set_removal_db(db, profile, key, at, false),
        None => set_hidden_db(db, profile, key, false),
    }
}

fn refusal_reason(status: StatusCode) -> &'static str {
    match status {
        StatusCode::CONFLICT => "conflict",
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => "forbidden",
        StatusCode::NOT_FOUND => "not_found",
        StatusCode::TOO_MANY_REQUESTS => "rate_limited",
        status if status.is_server_error() => "unavailable",
        _ => "refused",
    }
}

pub(crate) fn resume_refused(
    error: ApiError,
    lookup: Option<&Key>,
) -> ApiError {
    let tag = lookup
        .map(|key| crate::gateway::diagnostics::record_tag(&key.0, &key.1, &key.2))
        .unwrap_or_default();
    crate::gateway::diagnostics::resume(refusal_reason(error.0), 0.0, "", &tag);
    error
}

fn resume_logged(
    db: &Connection,
    profile: i64,
    card: &Card,
    lookup: impl FnOnce() -> Result<ResumeOutcome, ApiError>,
) -> Result<ResumeOutcome, ApiError> {
    let tag = |key: &Key| crate::gateway::diagnostics::record_tag(&key.0, &key.1, &key.2);
    match lookup() {
        Ok(outcome) => {
            crate::gateway::diagnostics::resume(
                outcome.reason,
                outcome.position,
                &outcome.record.as_ref().map(tag).unwrap_or_default(),
                &tag(&outcome.lookup),
            );
            Ok(outcome)
        }
        Err(error) => Err(resume_refused(
            error,
            stored_key_db(db, profile, card).ok().as_ref(),
        )),
    }
}

pub(crate) fn resume_db(
    db: &Connection,
    app: &App,
    profile: i64,
    card: &Card,
) -> Result<f64, ApiError> {
    let outcome = resume_logged(db, profile, card, || {
        validate_current(db, app, profile, card)?;
        resume_outcome_db(db, profile, card)
    })?;
    Ok(outcome.position)
}

pub(crate) struct ResumeOutcome {
    pub position: f64,
    pub reason: &'static str,
    pub saved_at_millis: Option<u64>,
    pub record: Option<Key>,
    pub lookup: Key,
}

pub(crate) fn resume_outcome_db(
    db: &Connection,
    profile: i64,
    card: &Card,
) -> Result<ResumeOutcome, ApiError> {
    let desired = stored_key_db(db, profile, card)?;
    let mut prior = by_key::<PlaybackRecord>(db, profile, "playback", &desired)?;
    if let Some(saved) = &prior {
        if desired.0 != "shared" && !metadata_assertions_match(&origins::counted_like(&saved.value.card(), card), card) {
            return Err(conflict());
        }
    }
    if prior.is_none() && anime_season_episode(card) {
        prior = legacy_playback_key(db, profile, &desired)?;
    }
    let mut mismatch = None;
    if prior.is_none() {
        let found = lookup::<PlaybackRecord>(db, profile, "playback", card)?;
        let (matched, other) = match found {
            Some(saved) if saved.key == desired || metadata_assertions_match(&saved.value.card(), card) => (Some(saved), None),
            other => (None, other.map(|saved| saved.key)),
        };
        prior = matched;
        mismatch = other;
    }
    if prior.is_none() {
        prior = legacy_playback_key(db, profile, &desired)?;
    }
    if prior.is_none() {
        prior = legacy_playback_key(db, profile, &raw_key(card)?)?;
    }
    if prior.is_none() && mismatch.is_none() {
        if let Some(raw) = raw_key(card).ok().filter(|raw| *raw != desired) {
            if by_key::<PlaybackRecord>(db, profile, "playback", &raw)?.is_some() {
                mismatch = Some(raw);
            }
        }
    }
    let saved_at_millis = prior
        .as_ref()
        .map(|saved| saved.value.updated_at_millis.max(saved.value.completed_at_millis.unwrap_or(0)));
    let (position, reason, record) = match prior {
        Some(saved) if saved.value.can_resume() => (saved.value.position_millis as f64 / 1000.0, "found", Some(saved.key)),
        Some(saved) => (0.0, "not_resumable", Some(saved.key)),
        None if mismatch.is_some() => (0.0, "key_mismatch", mismatch),
        None => (0.0, "no_record", None),
    };
    Ok(ResumeOutcome { position, reason, saved_at_millis, record, lookup: desired })
}

pub(crate) fn resume_outcome_checked_db(
    db: &Connection,
    app: &App,
    profile: i64,
    card: &Card,
) -> Result<ResumeOutcome, ApiError> {
    resume_logged(db, profile, card, || {
        if card.metadata_origin.is_some() {
            validate_current(db, app, profile, card)?;
        } else {
            app.require_profile(db, profile)?;
            let lease = app.request_lease();
            lease.validate(db)?;
            kids::scoped::require_card_db(db, &lease.principal, card)?;
        }
        resume_outcome_db(db, profile, card)
    })
}

/// The keys an episode's state can be under, the show's first.
pub(crate) struct PlaybackKeys<'a> {
    db: &'a Connection,
    profile: i64,
    places: Places<'a>,
    imports: HashMap<(String, String), Option<Import>>,
}

impl<'a> PlaybackKeys<'a> {
    pub(crate) fn new(db: &'a Connection, profile: i64) -> Self {
        Self { db, profile, places: Places::new(db, profile), imports: HashMap::new() }
    }

    pub(crate) fn of(&mut self, card: &Card) -> Vec<Key> {
        let shown = if anime_season_episode(card) {
            shown_key(&mut self.places, card)
        } else {
            self.verified(card).map(Some)
        };
        let mut keys: Vec<Key> = shown.ok().flatten().into_iter().collect();
        keys.extend(raw_key(card).ok().filter(|raw| !keys.contains(raw)));
        keys
    }

    fn verified(&mut self, card: &Card) -> Result<Key, ApiError> {
        let Some(title) = import_lookup(card) else {
            return verified_key(card);
        };
        let import = match self.imports.entry((title.kind.clone(), title.id.clone())) {
            Slot::Occupied(import) => import.into_mut(),
            Slot::Vacant(import) => import.insert(import_db(self.db, self.profile, title)?),
        };
        let imported = import.as_ref().map(|import| imported_as(import, title, card)).transpose()?.flatten();
        imported.map_or_else(|| verified_key(card), Ok)
    }
}

pub(crate) fn home_favorites_db(
    db: &Connection,
    app: &App,
    profile: i64,
) -> Result<Vec<Card>, ApiError> {
    app.require_profile(db, profile)?;
    app.request_lease().validate(db)?;
    let principal = app.identity();
    let restricted = kids::restricted(db, &principal)?;
    let allowed = kids::sql_allowed("favorites.type", "favorites.id", "?1");
    let mut q=db.prepare(&format!("SELECT id,type,name,poster,context,added_at_millis FROM favorites WHERE profile_id=?1 AND {allowed} ORDER BY added_at_millis DESC,name COLLATE NOCASE,type,id LIMIT 12")).map_err(db_error)?;
    let items=q.query_map([profile],|r|Ok(json!({"id":r.get::<_,String>(0)?,"type":r.get::<_,String>(1)?,"name":r.get::<_,String>(2)?,"poster":r.get::<_,Option<String>>(3)?,"engine_favorite":serde_json::from_str::<Value>(&r.get::<_,String>(4)?).unwrap_or(Value::Null),"added_at_millis":r.get::<_,Option<u64>>(5)?}))).map_err(db_error)?.collect::<Result<Vec<_>,_>>().map_err(db_error)?;
    let mut cards: BTreeMap<Key, Card> = super::library::cards(db, &principal, items)?
        .into_iter()
        .map(|c| Ok((raw_key(&c)?, c)))
        .collect::<Result<_, ApiError>>()?;
    let mut accepted = 0;
    let mut stmt = db
        .prepare(
            "SELECT identity_scope,kind,identity_id,value,added_at_millis FROM engine_scoped_records WHERE profile_id=?1 AND record_kind='favorite' ORDER BY added_at_millis DESC,json_extract(value,'$.title') COLLATE NOCASE,kind,identity_id",
        )
        .map_err(db_error)?;
    let mut rows = stmt.query([profile]).map_err(db_error)?;
    while let Some(row) = rows.next().map_err(db_error)? {
        let key = Key(
            row.get(0).map_err(db_error)?,
            row.get(1).map_err(db_error)?,
            row.get(2).map_err(db_error)?,
        );
        let raw: String = row.get(3).map_err(db_error)?;
        let added: Option<u64> = row.get(4).map_err(db_error)?;
        let mut card: Card = decode(&raw)?;
        if kids::scoped::require_card(db, &principal, restricted, &card).is_err() {
            continue;
        }
        card.added_at_millis = added;
        card.progress = None;
        cards.insert(key, card);
        accepted += 1;
        if accepted == 12 {
            break;
        }
    }
    let mut cards = cards.into_iter().collect::<Vec<_>>();
    cards.sort_by(|(ka, a), (kb, b)| {
        b.added_at_millis
            .cmp(&a.added_at_millis)
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
            .then_with(|| ka.cmp(kb))
    });
    Ok(cards.into_iter().take(12).map(|(_, c)| c).collect())
}
