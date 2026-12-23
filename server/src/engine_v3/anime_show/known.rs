use super::*;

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
