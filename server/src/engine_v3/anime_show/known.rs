use super::*;
use std::collections::hash_map::Entry;

pub(crate) fn init(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS anime_season_places(account_id INTEGER NOT NULL REFERENCES auth_accounts(id) ON DELETE CASCADE,release TEXT NOT NULL,place TEXT NOT NULL,PRIMARY KEY(account_id,release));",
    )
}

fn stored(db: &Connection, account: i64, release: &str) -> Result<Option<String>, ApiError> {
    db.query_row(
        "SELECT place FROM anime_season_places WHERE account_id=?1 AND release=?2",
        params![account, release],
        |row| row.get(0),
    )
    .optional()
    .map_err(db_error)
}

pub(super) fn read(app: &App, release: &str) -> Option<AnimeShow> {
    let raw = stored(&*app.db.lock().ok()?, app.addons.account(), release).ok()??;
    serde_json::from_str(&raw).ok()
}

pub(crate) fn seasons_of(app: &App, show: &str) -> Result<Vec<String>, ApiError> {
    let db = app.db.lock().map_err(|_| ApiError::from("Database unavailable"))?;
    let mut query = db
        .prepare("SELECT release FROM anime_season_places WHERE account_id=?1 AND json_extract(place,'$.identity.id')=?2 ORDER BY release")
        .map_err(db_error)?;
    let seasons = query.query_map(params![app.addons.account(), show], |row| row.get(0)).map_err(db_error)?;
    seasons.collect::<Result<_, _>>().map_err(db_error)
}

pub(super) fn write(app: &App, release: &str, show: Option<&AnimeShow>) {
    if let Err(error) = replace(app, release, show) {
        tracing::warn!(release, message = %error.1, "The place of an anime season wasn't stored");
    }
}

fn replace(app: &App, release: &str, show: Option<&AnimeShow>) -> Result<(), ApiError> {
    let account = app.addons.account();
    let mut db = app.db.lock().map_err(|_| ApiError::from("Database unavailable"))?;
    let held = stored(&db, account, release)?;
    let Some(mut show) = show.cloned() else {
        if held.is_some() {
            db.execute(
                "DELETE FROM anime_season_places WHERE account_id=?1 AND release=?2",
                params![account, release],
            )
            .map_err(db_error)?;
        }
        return Ok(());
    };
    if let Some(known) = held.as_deref().and_then(|held| serde_json::from_str::<AnimeShow>(held).ok()) {
        if show.listed.is_empty() && known.identity.id == show.identity.id {
            show.listed = known.listed;
        }
        for (id, number) in known.numbers.by_id {
            show.numbers.by_id.entry(id).or_insert(number);
        }
    }
    let place = serde_json::to_string(&show).map_err(|_| ApiError::from("Invalid season place"))?;
    if held.as_ref() == Some(&place) {
        return Ok(());
    }
    let tx = db.transaction().map_err(db_error)?;
    tx.execute(
        "INSERT INTO anime_season_places(account_id,release,place) VALUES(?1,?2,?3) ON CONFLICT(account_id,release) DO UPDATE SET place=excluded.place",
        params![account, release, place],
    )
    .map_err(db_error)?;
    let profiles = tx
        .prepare("SELECT profile_id FROM profile_owners WHERE account_id=?1")
        .and_then(|mut query| query.query_map([account], |row| row.get(0))?.collect::<Result<Vec<i64>, _>>())
        .map_err(db_error)?;
    for profile in profiles {
        anime_show_migration::settle(&tx, profile, release, &show)?;
    }
    tx.commit().map_err(db_error)
}

pub(crate) struct Places<'a> {
    db: &'a Connection,
    profile: i64,
    seasons: HashMap<String, Option<AnimeShow>>,
}

impl<'a> Places<'a> {
    pub(crate) fn new(db: &'a Connection, profile: i64) -> Self {
        Self { db, profile, seasons: HashMap::new() }
    }

    pub(crate) fn episode(&mut self, card: &Card) -> Result<Option<(String, TvdbEpisode)>, ApiError> {
        let title = card.parent_identity.as_ref().unwrap_or(&card.identity);
        let Some(held) = &card.identity.episode else {
            return Ok(None);
        };
        let show = match self.seasons.entry(title.id.clone()) {
            Entry::Occupied(season) => season.into_mut(),
            Entry::Vacant(season) => season.insert(of_profile(self.db, self.profile, &title.id)?),
        };
        Ok(show.as_ref().and_then(|show| Some((show.identity.id.clone(), show.place(&title.id, &card.identity.id, held)?))))
    }
}

fn of_profile(db: &Connection, profile: i64, release: &str) -> Result<Option<AnimeShow>, ApiError> {
    let raw: Option<String> = db
        .query_row(
            "SELECT p.place FROM profile_owners o JOIN anime_season_places p ON p.account_id=o.account_id WHERE o.profile_id=?1 AND p.release=?2",
            params![profile, release],
            |row| row.get(0),
        )
        .optional()
        .map_err(db_error)?;
    Ok(raw.and_then(|raw| serde_json::from_str(&raw).ok()))
}
