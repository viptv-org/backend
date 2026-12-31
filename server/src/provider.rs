use futures::{stream, StreamExt};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::time::Duration;
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
};
use tokio::sync::Semaphore;
use url::Url;

pub(crate) mod adult_filter;
pub(crate) mod egress;

mod candidates;
pub(crate) mod catalog_v2;
pub(crate) mod connections_v2;
pub(crate) mod credentials_v2;
pub(crate) mod discovery_v2;
mod http;
mod live;
mod normalize;
pub(crate) mod public_guide;
pub(crate) use live::{event_guide, EVENT_ZONE};
mod schedule;
pub(crate) use schedule::{start as start_schedules, stored as stored_schedule, xmltv_items};
pub(crate) mod refresh_v2;
mod service;
mod streams;
mod sync;
mod transport_v2;
pub(crate) mod v2;
pub(crate) mod v2_http;

#[cfg(test)]
mod connections_v2_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod v2_http_tests;

pub use self::service::ProviderService;
use candidates::*;
use normalize::*;
use service::*;

const MAX_RESPONSE: usize = 256 * 1024 * 1024;
const MAX_LAZY_DETAILS: usize = 8;

pub fn init(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS providers (
            id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL,
            url TEXT NOT NULL, username TEXT NOT NULL, password TEXT NOT NULL,
            enabled INTEGER NOT NULL DEFAULT 1
        );
        CREATE TABLE IF NOT EXISTS provider_live (
            id TEXT PRIMARY KEY, provider_id INTEGER NOT NULL,
            stream_id TEXT NOT NULL, name TEXT NOT NULL, logo TEXT,
            category TEXT, category_id TEXT, epg_channel_id TEXT,
            FOREIGN KEY(provider_id) REFERENCES providers(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS provider_live_provider ON provider_live(provider_id);
        CREATE TABLE IF NOT EXISTS provider_vod (
            id TEXT PRIMARY KEY, provider_id INTEGER NOT NULL, stream_id TEXT NOT NULL,
            kind TEXT NOT NULL, name TEXT NOT NULL, normalized TEXT NOT NULL,
            year INTEGER, imdb_id TEXT, tmdb_id TEXT, extension TEXT NOT NULL,
            poster TEXT,
            FOREIGN KEY(provider_id) REFERENCES providers(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS provider_vod_lookup ON provider_vod(kind, normalized, year);
        CREATE INDEX IF NOT EXISTS provider_vod_provider ON provider_vod(provider_id);
        CREATE INDEX IF NOT EXISTS provider_vod_imdb ON provider_vod(imdb_id);
        CREATE INDEX IF NOT EXISTS provider_vod_tmdb ON provider_vod(tmdb_id);
        CREATE TABLE IF NOT EXISTS provider_matches (
            vod_id TEXT PRIMARY KEY, metadata_id TEXT NOT NULL, kind TEXT NOT NULL,
            FOREIGN KEY(vod_id) REFERENCES provider_vod(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS provider_matches_metadata ON provider_matches(metadata_id);
        CREATE TABLE IF NOT EXISTS provider_cache (
            provider_id INTEGER NOT NULL, cache_key TEXT NOT NULL, expires_at INTEGER NOT NULL,
            payload TEXT NOT NULL, PRIMARY KEY(provider_id,cache_key),
            FOREIGN KEY(provider_id) REFERENCES providers(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS provider_cache_expiry ON provider_cache(expires_at);",
    )?;
    let has_limit = db
        .prepare("PRAGMA table_info(providers)")?
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .iter()
        .any(|name| name == "max_connections");
    if !has_limit {
        db.execute_batch(
            "ALTER TABLE providers ADD COLUMN max_connections INTEGER NOT NULL DEFAULT 1;",
        )?;
    }
    for column in ["enable_live", "enable_movies", "enable_series", "filter_adult"] {
        let exists = db
            .prepare("PRAGMA table_info(providers)")?
            .query_map([], |r| r.get::<_, String>(1))?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .iter()
            .any(|name| name == column);
        if !exists {
            db.execute_batch(&format!(
                "ALTER TABLE providers ADD COLUMN {column} INTEGER NOT NULL DEFAULT 1;"
            ))?;
        }
    }
    let live_columns = db
        .prepare("PRAGMA table_info(provider_live)")?
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if !live_columns.iter().any(|name| name == "is_adult") {
        db.execute_batch(
            "ALTER TABLE provider_live ADD COLUMN is_adult INTEGER NOT NULL DEFAULT 0;",
        )?;
    }
    let vod_columns = db
        .prepare("PRAGMA table_info(provider_vod)")?
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if !vod_columns.iter().any(|name| name == "is_adult") {
        db.execute_batch(
            "ALTER TABLE provider_vod ADD COLUMN is_adult INTEGER NOT NULL DEFAULT 0;",
        )?;
    }
    if !vod_columns.iter().any(|name| name == "category_id") {
        db.execute_batch("ALTER TABLE provider_vod ADD COLUMN category_id TEXT;")?;
    }
    if !vod_columns.iter().any(|name| name == "alternates") {
        db.execute_batch(
            "ALTER TABLE provider_vod ADD COLUMN alternates TEXT NOT NULL DEFAULT '[]';",
        )?;
    }
    if !vod_columns.iter().any(|name| name == "details") {
        db.execute_batch("ALTER TABLE provider_vod ADD COLUMN details TEXT NOT NULL DEFAULT '{}';")?;
    }
    db.execute_batch(
        "CREATE INDEX IF NOT EXISTS provider_vod_browse ON provider_vod(provider_id,kind,normalized,id);",
    )?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS provider_vod_categories_v2(
            provider_id INTEGER NOT NULL REFERENCES providers(id) ON DELETE CASCADE,
            kind TEXT NOT NULL,
            id TEXT NOT NULL,
            name TEXT NOT NULL,
            is_adult INTEGER NOT NULL DEFAULT 0,
            ordinal INTEGER NOT NULL,
            PRIMARY KEY(provider_id, kind, id)
        );
        CREATE INDEX IF NOT EXISTS provider_vod_categories_page_v2
            ON provider_vod_categories_v2(provider_id, kind, ordinal, id);
        CREATE TABLE IF NOT EXISTS provider_account_info_v2(
            provider_id INTEGER PRIMARY KEY REFERENCES providers(id) ON DELETE CASCADE,
            status TEXT,
            exp_date INTEGER,
            is_trial INTEGER NOT NULL DEFAULT 0,
            active_cons INTEGER,
            max_connections INTEGER,
            created_at INTEGER,
            allowed_output_formats TEXT NOT NULL DEFAULT '[]',
            server_host TEXT,
            server_protocol TEXT,
            server_timezone TEXT,
            checked_at INTEGER NOT NULL
        );",
    )?;
    catalog_v2::init(db)?;
    credentials_v2::init(db)?;
    refresh_v2::init(db)?;
    schedule::init(db)?;
    public_guide::init(db)?;
    if let Ok(Some(vault)) = crate::secret_store::Vault::from_environment() {
        migrate_xtream_connections(db, &vault)?;
    }
    Ok(())
}

/// Move private profile-scoped Xtream connections into the account provider
/// tables so Xtream has one representation. The credential envelope is opened
/// with the legacy `xtream-profile` domain and re-sealed under `xtream`.
pub(crate) fn migrate_xtream_connections(
    db: &Connection,
    vault: &crate::secret_store::Vault,
) -> rusqlite::Result<()> {
    let present: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='engine_xtream_connections')",
        [],
        |row| row.get(0),
    )?;
    if !present {
        return Ok(());
    }
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS provider_ownership(provider_id INTEGER PRIMARY KEY REFERENCES providers(id) ON DELETE CASCADE,account_id INTEGER NOT NULL REFERENCES auth_accounts(id) ON DELETE CASCADE);
         CREATE INDEX IF NOT EXISTS provider_ownership_account ON provider_ownership(account_id,provider_id);",
    )?;
    let rows = db
        .prepare("SELECT id,account_id,profile_id,enabled,secret FROM engine_xtream_connections ORDER BY id")?
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, bool>(3)?,
                row.get::<_, String>(4)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (legacy_id, account, profile, enabled, envelope) in rows {
        let Ok(secret) = vault.open(
            account,
            "xtream-profile",
            &format!("{profile}:{legacy_id}"),
            &envelope,
        ) else {
            continue;
        };
        let Ok(credentials) = serde_json::from_slice::<viptv_engine::live::XtreamConfiguration>(
            secret.expose(),
        ) else {
            continue;
        };
        let name = Url::parse(&credentials.server_url)
            .ok()
            .and_then(|url| url.host_str().map(str::to_owned))
            .unwrap_or_else(|| "Xtream".to_owned());
        let tx = db.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO providers(name,url,username,password,enabled,enable_live,enable_movies,enable_series,credentials_version,max_connections,filter_adult) VALUES(?1,'','','',?2,1,0,0,1,1,1)",
            params![name, enabled],
        )?;
        let provider = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO provider_ownership(provider_id,account_id) VALUES(?1,?2)",
            params![provider, account],
        )?;
        let sealed = vault
            .seal(
                account,
                "xtream",
                &provider.to_string(),
                &serde_json::to_vec(&credentials_v2::Credentials {
                    url: credentials.server_url.clone(),
                    username: credentials.username.clone(),
                    password: credentials.password.clone(),
                })
                .map_err(|_| {
                    rusqlite::Error::InvalidParameterName("xtream_credentials".to_owned())
                })?,
            )
            .map_err(|_| {
                rusqlite::Error::InvalidParameterName("xtream_credentials".to_owned())
            })?;
        tx.execute(
            "INSERT INTO provider_credentials_v2(provider_id,account_id,secret) VALUES(?1,?2,?3)",
            params![provider, account, sealed],
        )?;
        assign_migrated_profile(&tx, account, profile, legacy_id, provider)?;
        tx.execute("DELETE FROM engine_xtream_connections WHERE id=?1", [legacy_id])?;
        tx.commit()?;
    }
    Ok(())
}

fn assign_migrated_profile(
    db: &Connection,
    account: i64,
    profile: i64,
    legacy_id: i64,
    provider: i64,
) -> rusqlite::Result<()> {
    let present: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='engine_profile_configuration')",
        [],
        |row| row.get(0),
    )?;
    if !present {
        return Ok(());
    }
    let stored: Option<(i64, String)> = db
        .query_row(
            "SELECT revision,value FROM engine_profile_configuration WHERE profile_id=?1 AND account_id=?2",
            params![profile, account],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((revision, value)) = stored else {
        return Ok(());
    };
    let Ok(mut configuration) =
        serde_json::from_str::<viptv_engine::profile::ProfileConfiguration>(&value)
    else {
        return Ok(());
    };
    configuration
        .assignments
        .retain(|assignment| assignment.connection_id != format!("xtream:{legacy_id}"));
    let connection_id = format!("iptv:{provider}");
    let enabled = crate::engine_v3::iptv_catalog::capabilities(true, true);
    if let Some(assignment) = configuration
        .assignments
        .iter_mut()
        .find(|assignment| assignment.connection_id == connection_id)
    {
        assignment.enabled = enabled;
    } else {
        configuration
            .assignments
            .push(viptv_engine::profile::ProfileAssignment {
                connection_id,
                enabled,
            });
    }
    configuration.scope.revision = (revision as u64).saturating_add(1);
    db.execute(
        "UPDATE engine_profile_configuration SET revision=?3,value=?4 WHERE profile_id=?1 AND account_id=?2",
        params![
            profile,
            account,
            configuration.scope.revision as i64,
            serde_json::to_string(&configuration).map_err(|_| {
                rusqlite::Error::InvalidParameterName("profile_configuration".to_owned())
            })?
        ],
    )?;
    Ok(())
}
