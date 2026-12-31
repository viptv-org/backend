use super::*;
use crate::source_http::{Fetched, Validators};
use std::sync::LazyLock;

const MAX_XMLTV: usize = 96 * 1024 * 1024;
const MAX_ROWS: usize = 400_000;
const REFRESH_SECONDS: i64 = 24 * 60 * 60;
const RETRY_SECONDS: i64 = 60 * 60;
pub(super) const PAST_SECONDS: i64 = 2 * 60 * 60;
const AHEAD_SECONDS: i64 = 36 * 60 * 60;

static REFRESHING: LazyLock<Mutex<HashSet<i64>>> = LazyLock::new(Default::default);

pub(super) fn init(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS provider_schedule_v1 (
            provider_id INTEGER NOT NULL, epg_id TEXT NOT NULL, start INTEGER NOT NULL,
            stop INTEGER NOT NULL, title TEXT NOT NULL, description TEXT,
            PRIMARY KEY(provider_id,epg_id,start),
            FOREIGN KEY(provider_id) REFERENCES providers(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_provider_schedule_v1_epg_lower
            ON provider_schedule_v1(lower(epg_id), provider_id, start, stop);
        CREATE TABLE IF NOT EXISTS provider_schedule_fetch_v1 (
            provider_id INTEGER PRIMARY KEY, checked_at INTEGER NOT NULL, fetched_at INTEGER,
            etag TEXT, last_modified TEXT, failure TEXT,
            FOREIGN KEY(provider_id) REFERENCES providers(id) ON DELETE CASCADE
        );",
    )?;
    ensure_new_column(db, "provider_schedule_v1")?;
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Row {
    pub(super) epg_id: String,
    pub(super) start: i64,
    pub(super) stop: i64,
    pub(super) title: String,
    pub(super) description: Option<String>,
    pub(super) new: bool,
}

pub(crate) fn xmltv_items(body: &[u8]) -> live_xmltv::Items<std::io::BufReader<Box<dyn std::io::Read + '_>>> {
    let reader: Box<dyn std::io::Read + '_> = if body.starts_with(&[0x1f, 0x8b]) {
        Box::new(flate2::read::GzDecoder::new(body))
    } else {
        Box::new(body)
    };
    live_xmltv::from_reader(reader)
}

pub(super) fn parse(xmltv: &[u8], epg_ids: &HashSet<String>, now: i64) -> Result<Vec<Row>, String> {
    let window = live_xmltv::Window {
        from: chrono::DateTime::from_timestamp(now - PAST_SECONDS, 0).ok_or("clock_unavailable")?,
        to: chrono::DateTime::from_timestamp(now + AHEAD_SECONDS, 0).ok_or("clock_unavailable")?,
    };
    let wanted = epg_ids.clone();
    let mut rows = Vec::new();
    for item in xmltv_items(xmltv)
        .programmes_for(move |id| wanted.contains(&id.to_lowercase()))
        .within(window)
    {
        let live_xmltv::Item::Programme(p) = item.map_err(|_| "provider_guide_invalid")? else {
            continue;
        };
        let Some(stop) = p.stop.filter(|stop| *stop > p.start) else {
            continue;
        };
        if p.title.is_empty() || rows.len() >= MAX_ROWS {
            continue;
        }
        rows.push(Row {
            epg_id: p.channel.to_lowercase(),
            start: p.start.timestamp(),
            stop: stop.timestamp(),
            title: p.title,
            description: p.description,
            new: p.new,
        });
    }
    Ok(rows)
}

pub(crate) fn stored(
    db: &Connection,
    source: &str,
    epg_id: &str,
    from: i64,
    to: i64,
) -> Result<Option<Vec<Value>>, String> {
    let provider = source.strip_prefix("provider:").and_then(|s| s.parse::<i64>().ok());
    let (query, exists, key): (_, _, &dyn rusqlite::ToSql) = match &provider {
        Some(id) => (
            "SELECT start,stop,title,description,is_new FROM provider_schedule_v1 WHERE provider_id=?1 AND epg_id=?2 AND stop>?3 AND start<?4 ORDER BY start LIMIT 200",
            "SELECT EXISTS(SELECT 1 FROM provider_schedule_v1 WHERE provider_id=?1 AND epg_id=?2)",
            id,
        ),
        None => (
            "SELECT start,stop,title,description,is_new FROM live_source_schedule_v1 WHERE source=?1 AND epg_id=?2 AND stop>?3 AND start<?4 ORDER BY start LIMIT 200",
            "SELECT EXISTS(SELECT 1 FROM live_source_schedule_v1 WHERE source=?1 AND epg_id=?2)",
            &source,
        ),
    };
    let epg = epg_id.to_lowercase();
    let epg_id = if provider.is_some() { epg_id } else { &epg };
    let mut statement = db.prepare_cached(query).map_err(db_error)?;
    let rows = statement
        .query_map(params![key, epg, from, to], |r| {
            let start: i64 = r.get(0)?;
            Ok(json!({"id":format!("{epg_id}:{start}"),"title":r.get::<_,String>(2)?,
                "description":r.get::<_,Option<String>>(3)?,"start":start,"end":r.get::<_,i64>(1)?,"new":r.get::<_,bool>(4)?}))
        })
        .map_err(db_error)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(db_error)?;
    if rows.is_empty() && !db.prepare_cached(exists).map_err(db_error)?
        .query_row(params![key, epg], |r| r.get::<_, bool>(0)).map_err(db_error)?
    {
        return Ok(None);
    }
    Ok(Some(rows))
}

fn due(db: &Connection, provider: i64, now: i64) -> Result<bool, String> {
    let guided: bool = db
        .query_row("SELECT EXISTS(SELECT 1 FROM provider_live WHERE provider_id=?1 AND COALESCE(epg_channel_id,'')<>'')", [provider], |r| r.get(0))
        .map_err(db_error)?;
    if !guided {
        return Ok(false);
    }
    let last: Option<(i64, Option<String>)> = rusqlite::OptionalExtension::optional(db.query_row(
        "SELECT checked_at,failure FROM provider_schedule_fetch_v1 WHERE provider_id=?1",
        [provider],
        |r| Ok((r.get(0)?, r.get(1)?)),
    ))
    .map_err(db_error)?;
    Ok(match last {
        None => true,
        Some((checked, None)) => now - checked >= REFRESH_SECONDS,
        Some((checked, Some(_))) => now - checked >= RETRY_SECONDS,
    })
}

fn epg_ids(db: &Connection, provider: i64) -> Result<HashSet<String>, String> {
    let mut statement = db
        .prepare("SELECT DISTINCT lower(epg_channel_id) FROM provider_live WHERE provider_id=?1 AND COALESCE(epg_channel_id,'')<>''")
        .map_err(db_error)?;
    let ids = statement
        .query_map([provider], |r| r.get::<_, String>(0))
        .map_err(db_error)?
        .collect::<rusqlite::Result<HashSet<_>>>()
        .map_err(db_error)?;
    Ok(ids)
}

fn record(db: &Connection, provider: i64, now: i64, failure: Option<&str>) {
    let _ = db.execute(
        "INSERT INTO provider_schedule_fetch_v1(provider_id,checked_at,failure) SELECT ?1,?2,?3 WHERE EXISTS(SELECT 1 FROM providers WHERE id=?1)
         ON CONFLICT(provider_id) DO UPDATE SET checked_at=excluded.checked_at,failure=excluded.failure",
        params![provider, now, failure],
    );
}

pub(crate) fn start(service: &ProviderService) {
    if service.vault.is_none() {
        return;
    }
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let db = Arc::downgrade(&service.db);
    let (client, vault, network) = (service.client.clone(), service.vault.clone(), service.semaphore.clone());
    runtime.spawn(async move {
        let mut first = true;
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            let Some(db) = db.upgrade() else { break };
            let mut service = ProviderService::new(db, client.clone());
            service.vault = vault.clone();
            service.semaphore = network.clone();
            service.refresh_due_schedules();
            let _ = service
                .blocking(|s| super::public_guide::prune_sources(&*s.lock()?))
                .await;
            if std::mem::take(&mut first) {
                service.rematch_public_guide(None);
            } else {
                service.refresh_public_guide_if_due();
            }
            drop(service);
            tokio::time::sleep(std::time::Duration::from_secs(14 * 60)).await;
        }
    });
}

impl ProviderService {
    fn refresh_due_schedules(&self) {
        let ids: Vec<i64> = self
            .lock()
            .and_then(|db| {
                let mut statement = db
                    .prepare("SELECT id FROM providers WHERE enabled=1 AND enable_live=1")
                    .map_err(db_error)?;
                let ids = statement
                    .query_map([], |r| r.get(0))
                    .map_err(db_error)?
                    .filter_map(Result::ok)
                    .collect();
                Ok(ids)
            })
            .unwrap_or_default();
        for id in ids {
            if let Ok(provider) = self.provider(id) {
                self.refresh_schedule_if_due(&provider);
            }
        }
    }

    pub(super) fn refresh_schedule_if_due(&self, provider: &Provider) {
        let now = crate::util::now();
        let Ok(true) = self.lock().and_then(|db| due(&db, provider.id, now)) else {
            return;
        };
        if !REFRESHING.lock().is_ok_and(|mut set| set.insert(provider.id)) {
            return;
        }
        let service = self.clone();
        let provider = provider.clone();
        tokio::spawn(async move {
            if let Err(code) = service.refresh_schedule(&provider).await {
                tracing::warn!(provider = provider.id, code = %code, "provider guide refresh failed");
            }
            if let Ok(mut set) = REFRESHING.lock() {
                set.remove(&provider.id);
            }
        });
    }

    pub(super) async fn refresh_schedule(&self, provider: &Provider) -> Result<usize, String> {
        let now = crate::util::now();
        let result = self.fetch_schedule(provider, now).await;
        if let Err(code) = &result {
            record(&*self.lock()?, provider.id, now, Some(code));
        }
        result
    }

    async fn fetch_schedule(&self, provider: &Provider, now: i64) -> Result<usize, String> {
        let id = provider.id;
        let snapshot = provider.clone();
        let (validators, ids) = self
            .blocking(move |s| {
                s.provider_for_kind(id, "live")?;
                let db = s.lock()?;
                s.require_owner(&db, id)?;
                snapshot.ensure_current(&db)?;
                if egress::enabled(&db, id)? {
                    return Err("source_route_migration_required".into());
                }
                let validators = rusqlite::OptionalExtension::optional(db.query_row(
                    "SELECT etag,last_modified FROM provider_schedule_fetch_v1 WHERE provider_id=?1 AND fetched_at IS NOT NULL",
                    [id],
                    |r| Ok(Validators { etag: r.get(0)?, last_modified: r.get(1)? }),
                ))
                .map_err(db_error)?
                .unwrap_or_default();
                Ok((validators, epg_ids(&db, id)?))
            })
            .await?;
        let mut url = transport_v2::base(&provider.url, self.fixture_transport())?
            .join("xmltv.php")
            .map_err(|_| "invalid_provider_endpoint")?;
        url.query_pairs_mut()
            .append_pair("username", &provider.username)
            .append_pair("password", &provider.password);
        let fetched = crate::source_http::conditional_bytes(
            url,
            MAX_XMLTV,
            Duration::from_secs(120),
            self.fixture_transport(),
            0,
            &validators,
        )
        .await
        .map_err(|e| e.provider_code().to_owned())?;
        let body = match fetched {
            Fetched::NotModified => {
                record(&*self.lock()?, id, now, None);
                return Ok(0);
            }
            Fetched::Body(body) => body,
        };
        let validators = body.validators;
        let rows = tokio::task::spawn_blocking(move || parse(&body.response.body, &ids, now))
            .await
            .map_err(|_| "provider_guide_invalid")??;
        if rows.is_empty() {
            return Err("provider_guide_empty".into());
        }
        let count = rows.len();
        let snapshot = provider.clone();
        self.blocking(move |s| {
            {
                let mut db = s.lock()?;
                s.require_owner(&db, id)?;
                snapshot.ensure_current(&db)?;
                let tx = db.transaction().map_err(db_error)?;
                tx.execute("DELETE FROM provider_schedule_v1 WHERE provider_id=?1", [id])
                    .map_err(db_error)?;
                tx.commit().map_err(db_error)?;
            }
            for chunk in rows.chunks(5000) {
                let mut db = s.lock()?;
                let tx = db.transaction().map_err(db_error)?;
                {
                    let mut insert = tx
                        .prepare_cached("INSERT OR IGNORE INTO provider_schedule_v1(provider_id,epg_id,start,stop,title,description,is_new) VALUES(?1,?2,?3,?4,?5,?6,?7)")
                        .map_err(db_error)?;
                    for row in chunk {
                        insert
                            .execute(params![id, row.epg_id, row.start, row.stop, row.title, row.description, row.new])
                            .map_err(db_error)?;
                    }
                }
                tx.commit().map_err(db_error)?;
            }
            let db = s.lock()?;
            db.execute(
                "INSERT INTO provider_schedule_fetch_v1(provider_id,checked_at,fetched_at,etag,last_modified,failure) VALUES(?1,?2,?2,?3,?4,NULL)
                 ON CONFLICT(provider_id) DO UPDATE SET checked_at=excluded.checked_at,fetched_at=excluded.fetched_at,etag=excluded.etag,last_modified=excluded.last_modified,failure=NULL",
                params![id, now, validators.etag, validators.last_modified],
            )
            .map_err(db_error)?;
            Ok(())
        })
        .await?;
        Ok(count)
    }
}

#[cfg(test)]
#[path = "schedule_tests.rs"]
mod tests;

pub(crate) fn ensure_new_column(db: &Connection, table: &str) -> rusqlite::Result<()> {
    let present: bool = db.query_row(
        &format!("SELECT EXISTS(SELECT 1 FROM pragma_table_info('{table}') WHERE name='is_new')"),
        [],
        |r| r.get(0),
    )?;
    if !present {
        db.execute(&format!("ALTER TABLE {table} ADD COLUMN is_new INTEGER NOT NULL DEFAULT 0"), [])?;
    }
    Ok(())
}
