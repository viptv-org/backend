use super::anime_show::{AnimeShow, TvdbEpisode};
use super::*;
use std::collections::{BTreeMap, BTreeSet};
use viptv_engine::identity::{EpisodeCoordinates, ExternalId, MediaIdentity};

mod moves;
use moves::{key, Row, Store};
use scoped_library::Key;

const MAX_ROWS: usize = 20_000;

pub(crate) fn start(app: App) {
    tokio::spawn(async move {
        if let Err(error) = run(&app).await {
            tracing::warn!(message = %error.1, "Anime show migration stopped");
        }
    });
}

pub(crate) async fn run(app: &App) -> Result<(), ApiError> {
    for (profile, account) in owners(app)? {
        let mut scoped = app.clone();
        scoped.addons = app.addons.clone().for_account(account);
        migrate(&scoped, profile).await?;
    }
    Ok(())
}

fn owners(app: &App) -> Result<Vec<(i64, i64)>, ApiError> {
    let db = app
        .db
        .lock()
        .map_err(|_| ApiError::from("Database unavailable"))?;
    let mut query = db
        .prepare("SELECT p.id,po.account_id FROM profiles p JOIN profile_owners po ON po.profile_id=p.id ORDER BY p.id")
        .map_err(db_error)?;
    let rows = query
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(db_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(db_error);
    rows
}

struct Episode {
    store: Store,
    key: Key,
    id: String,
    release: String,
    coordinates: EpisodeCoordinates,
    stored: Value,
}

struct SavedTitle {
    store: Store,
    key: Key,
    release: String,
    stored: Value,
}

struct Removal {
    scope: String,
    title: String,
    release: String,
}

#[derive(Default)]
struct Seasons {
    releases: BTreeMap<String, MediaIdentity>,
    episodes: Vec<Episode>,
    saved: Vec<SavedTitle>,
    removals: Vec<Removal>,
    in_scoped_store: BTreeSet<String>,
}
impl Seasons {
    fn of(&mut self, store: Store, release: MediaIdentity) -> String {
        let id = release.id.clone();
        if store == Store::Scoped {
            self.in_scoped_store.insert(id.clone());
        }
        self.releases.entry(id.clone()).or_insert(release);
        id
    }

    /// The scoped store shares public ids only, and one title's rows must not part.
    fn can_move(&self, release: &str, show: &str) -> bool {
        scoped_library::shared_title("series", show).is_some() || !self.in_scoped_store.contains(release)
    }
}

pub(super) fn settle(tx: &Connection, profile: i64, release: &str, show: &AnimeShow) -> Result<(), ApiError> {
    let seasons = seasons(tx, profile, Some(release))?;
    let id = show.identity().id.clone();
    if seasons.can_move(release, &id) {
        unite(tx, profile, &id, &[Placed { release, show: show.clone(), known: true }], &seasons)?;
    }
    tx.execute(
        "DELETE FROM continuation_releases WHERE profile_id=?1 AND instr('|'||series_id||'|','|'||?2||'|')>0",
        params![profile, release],
    )
    .map_err(db_error)?;
    Ok(())
}

struct Placed<'a> {
    release: &'a str,
    show: AnimeShow,
    /// Reads find an episode under the show only where the season's place is known.
    known: bool,
}

struct Target {
    id: String,
    show: String,
    ids: Vec<ExternalId>,
}
impl Target {
    fn identity(&self) -> MediaIdentity {
        MediaIdentity {
            id: self.show.clone(),
            kind: "series".into(),
            ids: self.ids.clone(),
            episode: None,
            edition: None,
        }
    }
}

async fn migrate(app: &App, profile: i64) -> Result<(), ApiError> {
    let seasons = {
        let db = app
            .db
            .lock()
            .map_err(|_| ApiError::from("Database unavailable"))?;
        crate::continuation::complete_removals(&db, profile, "series").map_err(db_error)?;
        seasons(&db, profile, None)?
    };
    let mut shows: BTreeMap<String, Vec<Placed>> = BTreeMap::new();
    let mut left = 0;
    for release in seasons.releases.values() {
        let known = anime_show::known_show(app, release).await;
        left += usize::from(known.is_none());
        let (show, known) = match known {
            Some(show) => (show, true),
            None => match anime_show::resolve(app, release).await {
                Some(show) => (show, false),
                None => continue,
            },
        };
        let id = show.identity().id.clone();
        if !seasons.can_move(&release.id, &id) {
            continue;
        }
        shows.entry(id).or_default().push(Placed { release: &release.id, show, known });
    }
    if left > 0 {
        tracing::info!(profile, seasons = left, "Anime seasons without a known place keep their episodes");
    }
    for (show, releases) in shows {
        let mut db = app
            .db
            .lock()
            .map_err(|_| ApiError::from("Database unavailable"))?;
        let tx = db.transaction().map_err(db_error)?;
        unite(&tx, profile, &show, &releases, &seasons)?;
        tx.commit().map_err(db_error)?;
    }
    Ok(())
}

fn unite(
    tx: &Connection,
    profile: i64,
    show: &str,
    releases: &[Placed],
    seasons: &Seasons,
) -> Result<(), ApiError> {
    let of = |release: &str| releases.iter().find(|placed| placed.release == release);
    for removal in seasons.removals.iter().filter(|removal| of(&removal.release).is_some()) {
        crate::continuation::move_removal(tx, profile, "series", (&removal.scope, &removal.title), show)
            .map_err(db_error)?;
    }
    let mut rows = Vec::new();
    for episode in &seasons.episodes {
        let Some(Placed { show, known, .. }) = of(&episode.release) else {
            continue;
        };
        if !known && !show.names(&episode.id) {
            continue;
        }
        let Some(tvdb) = show.place(&episode.release, &episode.id, &episode.coordinates) else {
            continue;
        };
        if let Ok(Some(row)) = Row::read(tx, profile, episode.store, &episode.key) {
            rows.push((row, episode, episode_target(show, &episode.stored, tvdb), tvdb));
        }
    }
    let moved: BTreeMap<String, String> = rows
        .iter()
        .map(|(_, episode, target, _)| (episode.id.clone(), target.id.clone()))
        .collect();
    for (row, ..) in &mut rows {
        row.follow(&moved);
    }
    rows.sort_by_key(|(row, ..)| row.turn());
    for (row, episode, target, tvdb) in &rows {
        moves::episode(tx, profile, episode.store, &episode.key, row, target, *tvdb)?;
    }
    for saved in &seasons.saved {
        if let Some(Placed { show, .. }) = of(&saved.release) {
            moves::saved_title(tx, profile, saved.store, &saved.key, &target(show, &saved.stored))?;
        }
    }
    Ok(())
}

fn seasons(db: &Connection, profile: i64, only: Option<&str>) -> Result<Seasons, ApiError> {
    let wanted = |release: &MediaIdentity| only.is_none_or(|only| only == release.id);
    let mut seasons = Seasons::default();
    let mut query = db
        .prepare("SELECT id,title_id,context FROM progress WHERE profile_id=?1 AND type='series' AND (?3 IS NULL OR instr(id||' '||title_id||' '||context,?3)>0) ORDER BY rowid LIMIT ?2")
        .map_err(db_error)?;
    let mut rows = query.query(params![profile, MAX_ROWS as i64, only]).map_err(db_error)?;
    while let Some(row) = rows.next().map_err(db_error)? {
        let id: String = row.get(0).map_err(db_error)?;
        let title: String = row.get(1).map_err(db_error)?;
        let context = json_column(row, 2)?;
        let Some((release, coordinates)) = release_episode(&id, &title, &context).filter(|(release, _)| wanted(release)) else {
            continue;
        };
        let release = seasons.of(Store::Progress, release);
        let stored = context["engine_parent_identity"]["ids"].clone();
        seasons.episodes.push(Episode { store: Store::Progress, key: key(&id), id, release, coordinates, stored });
    }
    let mut query = db
        .prepare("SELECT id,context FROM favorites WHERE profile_id=?1 AND type='series' AND (?3 IS NULL OR instr(id||' '||context,?3)>0) ORDER BY rowid LIMIT ?2")
        .map_err(db_error)?;
    let mut rows = query.query(params![profile, MAX_ROWS as i64, only]).map_err(db_error)?;
    while let Some(row) = rows.next().map_err(db_error)? {
        let id: String = row.get(0).map_err(db_error)?;
        let context = json_column(row, 1)?;
        let Some(release) = release_of_saved_title(&id, &context).filter(wanted) else {
            continue;
        };
        let release = seasons.of(Store::Progress, release);
        let stored = context["identity"]["ids"].clone();
        seasons.saved.push(SavedTitle { store: Store::Progress, key: key(&id), release, stored });
    }
    let mut query = db
        .prepare("SELECT record_kind,identity_id,value,identity_scope FROM engine_scoped_records WHERE profile_id=?1 AND record_kind IN ('playback','favorite') AND kind='series' AND (identity_scope!='shared' OR (identity_id>='simkl:anime:' AND identity_id<'simkl:anime;')) AND (?3 IS NULL OR instr(identity_id||' '||value,?3)>0) ORDER BY rowid LIMIT ?2")
        .map_err(db_error)?;
    let mut rows = query.query(params![profile, MAX_ROWS as i64, only]).map_err(db_error)?;
    while let Some(row) = rows.next().map_err(db_error)? {
        let playback = row.get::<_, String>(0).map_err(db_error)? == "playback";
        let id: String = row.get(1).map_err(db_error)?;
        let value = json_column(row, 2)?;
        let key = Key(row.get(3).map_err(db_error)?, "series".into(), id.clone());
        let title = &value[if playback { "parent_identity" } else { "identity" }];
        let named = title["id"].as_str().filter(|_| key.0 != "shared").unwrap_or(&id);
        let Some(release) = release_id(named, &json!({"identity":title})).filter(wanted) else {
            continue;
        };
        let release = seasons.of(Store::Scoped, release);
        let stored = title["ids"].clone();
        let held = || serde_json::from_value(value["identity"]["episode"].clone()).ok();
        if !playback {
            seasons.saved.push(SavedTitle { store: Store::Scoped, key, release, stored });
        } else if let Some(coordinates) = held().filter(|_| key.0 != "shared").or_else(|| coordinates_of(&id)) {
            seasons.episodes.push(Episode { store: Store::Scoped, key, id, release, coordinates, stored });
        }
    }
    for (scope, title, scoped) in crate::continuation::removed_titles(db, profile, "series").map_err(db_error)? {
        let Some(release) = release_id(&title, &Value::Null).filter(wanted) else {
            continue;
        };
        let store = if scoped { Store::Scoped } else { Store::Progress };
        let release = seasons.of(store, release);
        seasons.removals.push(Removal { scope, title, release });
    }
    Ok(seasons)
}

fn json_column(row: &rusqlite::Row, index: usize) -> Result<Value, ApiError> {
    let raw: String = row.get(index).map_err(db_error)?;
    Ok(serde_json::from_str(&raw).unwrap_or(Value::Null))
}

fn coordinates_of(id: &str) -> Option<EpisodeCoordinates> {
    let mut parts = id.rsplit(':');
    let episode = parts.next()?.parse().ok()?;
    let season = parts.next()?.parse().ok()?;
    Some(EpisodeCoordinates {
        order: "aired".into(),
        season: Some(season),
        episode,
    })
}

fn release_episode(
    id: &str,
    title: &str,
    context: &Value,
) -> Option<(MediaIdentity, EpisodeCoordinates)> {
    let parent = &context["engine_parent_identity"];
    let coordinates = EpisodeCoordinates {
        order: "aired".into(),
        season: context["season"]
            .as_u64()
            .or(context["engine_identity"]["episode"]["season"].as_u64())
            .and_then(|season| u32::try_from(season).ok()),
        episode: context["episode"]
            .as_u64()
            .or(context["engine_identity"]["episode"]["episode"].as_u64())
            .and_then(|episode| u32::try_from(episode).ok())?,
    };
    let release = parent["id"]
        .as_str()
        .or(context["series_id"].as_str())
        .and_then(|id| release_id(id, context))
        .or_else(|| release_id(id, context))
        .or_else(|| release_id(title, context))?;
    Some((release, coordinates))
}

fn release_of_saved_title(id: &str, context: &Value) -> Option<MediaIdentity> {
    context["identity"]["id"]
        .as_str()
        .and_then(|id| release_id(id, context))
        .or_else(|| release_id(id, context))
}

fn release_id(candidate: &str, context: &Value) -> Option<MediaIdentity> {
    let without_episode = title_of(candidate);
    let id = without_episode
        .as_deref()
        .into_iter()
        .chain(std::iter::once(candidate))
        .find(|id| anime_show::anime_release(id))?
        .to_owned();
    let mut identity = MediaIdentity {
        id,
        kind: "series".into(),
        ids: Vec::new(),
        episode: None,
        edition: None,
    };
    for stored in [
        &context["engine_parent_identity"]["ids"],
        &context["identity"]["ids"],
    ] {
        merge_stored(&mut identity.ids, stored);
    }
    Some(identity)
}

fn title_of(id: &str) -> Option<String> {
    let parts: Vec<&str> = id.split(':').collect();
    let season = parts.get(parts.len().checked_sub(2)?)?;
    let episode = parts.last()?;
    (parts.len() > 2
        && season.bytes().all(|b| b.is_ascii_digit())
        && !episode.is_empty()
        && episode.bytes().all(|b| b.is_ascii_digit()))
    .then(|| parts[..parts.len() - 2].join(":"))
}

fn merge_stored(ids: &mut Vec<ExternalId>, stored: &Value) {
    for id in stored.as_array().into_iter().flatten() {
        if ids.len() == 32 {
            return;
        }
        let Ok(id) = serde_json::from_value::<ExternalId>(id.clone()) else {
            continue;
        };
        if ids.iter().any(|existing| existing.namespace == id.namespace) {
            continue;
        }
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
}

fn target(show: &AnimeShow, stored: &Value) -> Target {
    let identity = show.identity();
    let mut ids = identity.ids.clone();
    merge_stored(&mut ids, stored);
    Target {
        id: identity.id.clone(),
        show: identity.id.clone(),
        ids,
    }
}

fn episode_target(show: &AnimeShow, stored: &Value, tvdb: TvdbEpisode) -> Target {
    let mut target = target(show, stored);
    target.id = format!("{0}:{1}:{2}", target.show, tvdb.season, tvdb.episode);
    target
}

fn identity(id: &str, ids: &[ExternalId], episode: Option<(u32, u32)>) -> Value {
    json!({
        "id":id,
        "kind":"series",
        "ids":ids,
        "episode":episode.map(|(season, episode)| json!({"order":"aired","season":season,"episode":episode})),
        "edition":null,
    })
}

fn episode_context(context: &Value, target: &Target, tvdb: TvdbEpisode) -> Value {
    let mut context = context.clone();
    context["series_id"] = json!(target.show);
    context["season"] = json!(tvdb.season);
    context["episode"] = json!(tvdb.episode);
    context["engine_identity"] = identity(
        &target.id,
        &target.ids,
        Some((tvdb.season, tvdb.episode)),
    );
    context["engine_parent_identity"] = identity(&target.show, &target.ids, None);
    context
}
