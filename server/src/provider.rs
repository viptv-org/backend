use futures::{stream, StreamExt};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::time::Duration;
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
};
use tokio::sync::Semaphore;
use url::Url;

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
pub(crate) use schedule::start as start_schedules;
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

const MAX_RESPONSE: usize = 64 * 1024 * 1024;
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
    for column in ["enable_live", "enable_movies", "enable_series"] {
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
    let has_alternates = db
        .prepare("PRAGMA table_info(provider_vod)")?
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .iter()
        .any(|name| name == "alternates");
    if !has_alternates {
        db.execute_batch(
            "ALTER TABLE provider_vod ADD COLUMN alternates TEXT NOT NULL DEFAULT '[]';",
        )?;
    }
    catalog_v2::init(db)?;
    credentials_v2::init(db)?;
    refresh_v2::init(db)?;
    schedule::init(db)?;
    public_guide::init(db)?;
    Ok(())
}
