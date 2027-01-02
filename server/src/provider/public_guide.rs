use super::*;
use crate::source_http::{Fetched, Validators};
use std::sync::LazyLock;

#[cfg_attr(test, allow(dead_code))]
const EPGSHARE01: [&str; 25] = [
    "AR1", "BR1", "BR2", "CA2", "CL1", "CO1", "CR1", "DO1", "EC1", "ES1", "FR1", "IE1", "IT1",
    "JM1", "MX1", "NL1", "PA1", "PE1", "PH2", "PT1", "UK1", "US2", "US_LOCALS1", "US_SPORTS1",
    "UY1",
];
#[cfg_attr(test, allow(dead_code))]
const IMJH: [&str; 4] = ["Plex/us", "PlutoTV/us", "SamsungTVPlus/us", "Roku/all"];
const MAX_FEED: usize = 128 * 1024 * 1024;
const MAX_FEED_REDIRECTS: usize = 3;
const MAX_ROWS: usize = 1_000_000;
const REFRESH_SECONDS: i64 = 24 * 60 * 60;
const RETRY_SECONDS: i64 = 60 * 60;
const PAST_SECONDS: i64 = 2 * 60 * 60;
const AHEAD_SECONDS: i64 = 36 * 60 * 60;

static REFRESHING: LazyLock<Mutex<bool>> = LazyLock::new(Default::default);

#[cfg(test)]
thread_local! {
    pub(super) static TEST_FEEDS: std::cell::RefCell<Vec<(String, String)>> = Default::default();
}

pub(super) fn init(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS public_guide_feed_v1 (
            feed TEXT PRIMARY KEY, checked_at INTEGER NOT NULL, fetched_at INTEGER,
            etag TEXT, last_modified TEXT, failure TEXT
        );
        CREATE TABLE IF NOT EXISTS public_guide_channel_v1 (
            feed TEXT NOT NULL, guide_id TEXT NOT NULL, names TEXT NOT NULL, scheduled INTEGER NOT NULL,
            PRIMARY KEY(feed,guide_id)
        );
        CREATE TABLE IF NOT EXISTS public_guide_programme_v1 (
            feed TEXT NOT NULL, guide_id TEXT NOT NULL, start INTEGER NOT NULL, stop INTEGER NOT NULL,
            title TEXT NOT NULL, description TEXT,
            PRIMARY KEY(feed,guide_id,start)
        );
        CREATE INDEX IF NOT EXISTS idx_public_guide_programme_v1_guide_lower
            ON public_guide_programme_v1(lower(guide_id), start, stop);
        CREATE TABLE IF NOT EXISTS public_guide_match_v2 (
            live_id TEXT PRIMARY KEY, source TEXT NOT NULL, feed TEXT NOT NULL,
            guide_id TEXT NOT NULL, shift_seconds INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS public_guide_match_source ON public_guide_match_v2(source);
        CREATE INDEX IF NOT EXISTS idx_public_guide_match_feed_guide ON public_guide_match_v2(feed, guide_id);
        CREATE TABLE IF NOT EXISTS public_guide_repair_v1 (
            live_id TEXT PRIMARY KEY REFERENCES public_guide_match_v2(live_id) ON DELETE CASCADE,
            source TEXT NOT NULL, account_id INTEGER NOT NULL, epg_id TEXT
        );
        CREATE TABLE IF NOT EXISTS live_source_channel_v1 (
            source TEXT NOT NULL, channel_id TEXT NOT NULL, name TEXT NOT NULL, epg_id TEXT, group_name TEXT,
            PRIMARY KEY(source,channel_id)
        );
        CREATE TABLE IF NOT EXISTS live_source_index_v1 (source TEXT PRIMARY KEY, digest TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS public_guide_station_v1 (
            live_id TEXT PRIMARY KEY REFERENCES public_guide_match_v2(live_id) ON DELETE CASCADE,
            source TEXT NOT NULL, name TEXT NOT NULL, epg_id TEXT, group_name TEXT
        );
        CREATE TRIGGER IF NOT EXISTS bind_public_guide_station AFTER INSERT ON public_guide_match_v2
        BEGIN
            INSERT OR REPLACE INTO public_guide_station_v1(live_id,source,name,epg_id,group_name)
            SELECT id,'provider:'||provider_id,name,epg_channel_id,category FROM provider_live
             WHERE id=NEW.live_id AND NEW.source IN ('provider:'||provider_id,'epg_janitor')
            UNION ALL
            SELECT channel_id,source,name,epg_id,group_name FROM live_source_channel_v1
             WHERE channel_id=NEW.live_id AND source=NEW.source;
        END;
        CREATE TRIGGER IF NOT EXISTS invalidate_replaced_provider_guide AFTER INSERT ON provider_live
        BEGIN
            DELETE FROM public_guide_match_v2 WHERE live_id=NEW.id AND NOT EXISTS(
                SELECT 1 FROM public_guide_station_v1 b WHERE b.live_id=NEW.id
                AND b.source='provider:'||NEW.provider_id AND b.name=NEW.name
                AND b.epg_id IS NEW.epg_channel_id AND b.group_name IS NEW.category);
        END;
        CREATE TRIGGER IF NOT EXISTS invalidate_changed_provider_guide
        AFTER UPDATE OF provider_id,name,epg_channel_id,category ON provider_live
        WHEN OLD.provider_id<>NEW.provider_id OR OLD.name<>NEW.name
          OR OLD.epg_channel_id IS NOT NEW.epg_channel_id OR OLD.category IS NOT NEW.category
        BEGIN
            DELETE FROM public_guide_match_v2 WHERE live_id=OLD.id;
        END;
        CREATE TRIGGER IF NOT EXISTS invalidate_replaced_private_guide AFTER INSERT ON live_source_channel_v1
        BEGIN
            DELETE FROM public_guide_match_v2 WHERE live_id=NEW.channel_id AND source=NEW.source AND NOT EXISTS(
                SELECT 1 FROM public_guide_station_v1 b WHERE b.live_id=NEW.channel_id
                AND b.source=NEW.source AND b.name=NEW.name AND b.epg_id IS NEW.epg_id AND b.group_name IS NEW.group_name);
        END;
        CREATE INDEX IF NOT EXISTS live_source_channel_epg ON live_source_channel_v1(source,lower(epg_id));
        CREATE INDEX IF NOT EXISTS provider_live_epg ON provider_live(provider_id,lower(epg_channel_id));
        CREATE TABLE IF NOT EXISTS live_source_schedule_v1 (
            source TEXT NOT NULL, epg_id TEXT NOT NULL, start INTEGER NOT NULL, stop INTEGER NOT NULL,
            title TEXT NOT NULL, description TEXT,
            PRIMARY KEY(source,epg_id,start)
        );
        CREATE INDEX IF NOT EXISTS idx_live_source_schedule_v1_epg_lower
            ON live_source_schedule_v1(lower(epg_id), start, stop);
        CREATE TABLE IF NOT EXISTS live_source_fetch_v1 (
            source TEXT PRIMARY KEY, checked_at INTEGER NOT NULL, fetched_at INTEGER,
            etag TEXT, last_modified TEXT, failure TEXT
        );",
    )?;
    super::schedule::ensure_new_column(db, "public_guide_programme_v1")?;
    super::schedule::ensure_new_column(db, "live_source_schedule_v1")?;
    if !db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('public_guide_match_v2') WHERE name='shared_epg_id')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        db.execute("ALTER TABLE public_guide_match_v2 ADD COLUMN shared_epg_id TEXT", [])?;
    }
    Ok(())
}

pub(super) fn feeds() -> Vec<(String, String)> {
    #[cfg(test)]
    {
        TEST_FEEDS.with(|feeds| feeds.borrow().clone())
    }
    #[cfg(not(test))]
    {
        EPGSHARE01
            .iter()
            .map(|code| {
                (
                    format!("epgshare01/{code}"),
                    format!("https://epgshare01.online/epgshare01/epg_ripper_{code}.xml.gz"),
                )
            })
            .chain(IMJH.iter().map(|path| (format!("imjh/{path}"), format!("https://i.mjh.nz/{path}.xml.gz"))))
            .collect()
    }
}

pub(super) struct Parsed {
    pub(super) channels: Vec<(live_xmltv::GuideChannel, bool)>,
    pub(super) rows: Vec<super::schedule::Row>,
}

pub(super) fn parse(body: &[u8], now: i64) -> Result<Parsed, String> {
    let window = live_xmltv::Window {
        from: chrono::DateTime::from_timestamp(now - PAST_SECONDS, 0).ok_or("clock_unavailable")?,
        to: chrono::DateTime::from_timestamp(now + AHEAD_SECONDS, 0).ok_or("clock_unavailable")?,
    };
    let mut channels = Vec::new();
    let mut scheduled = HashSet::new();
    let mut rows = Vec::new();
    for item in super::xmltv_items(body).within(window) {
        match item.map_err(|_| "public_guide_invalid")? {
            live_xmltv::Item::Channel(channel) => channels.push(channel),
            live_xmltv::Item::Programme(p) => {
                let Some(stop) = p.stop.filter(|stop| *stop > p.start) else {
                    continue;
                };
                if p.title.is_empty() || rows.len() >= MAX_ROWS {
                    continue;
                }
                scheduled.insert(p.channel.clone());
                rows.push(super::schedule::Row {
                    epg_id: p.channel,
                    start: p.start.timestamp(),
                    stop: stop.timestamp(),
                    title: p.title,
                    description: p.description,
                    new: p.new,
                });
            }
        }
    }
    let channels = channels
        .into_iter()
        .map(|channel| {
            let has = scheduled.contains(&channel.id);
            (channel, has)
        })
        .collect();
    Ok(Parsed { channels, rows })
}

pub(crate) fn stored(
    db: &Connection,
    source: &str,
    live_id: &str,
    working_epg: Option<&str>,
    from: i64,
    to: i64,
) -> Result<Option<Vec<Value>>, String> {
    let matched: Option<(String, String, i64)> = db.prepare_cached(
        "SELECT m.feed,m.guide_id,m.shift_seconds FROM public_guide_match_v2 m
         WHERE m.live_id=?1 AND (m.source=?2 OR (m.source='epg_janitor' AND EXISTS(
            SELECT 1 FROM public_guide_repair_v1 r WHERE r.live_id=m.live_id AND r.source=?2)))
           AND (?3 IS NULL OR (m.shared_epg_id=lower(?3) AND m.shift_seconds=0))
           AND EXISTS(SELECT 1 FROM public_guide_programme_v1 p WHERE p.feed=m.feed AND p.guide_id=m.guide_id)",
    )
    .map_err(db_error)?
    .query_row(params![live_id, source, working_epg], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
    .optional()
    .map_err(db_error)?;
    let Some((feed, guide_id, shift)) = matched else {
        return Ok(None);
    };
    programmes(db, live_id, &feed, &guide_id, shift, from, to).map(Some)
}

pub(crate) fn programmes(
    db: &Connection,
    live_id: &str,
    feed: &str,
    guide_id: &str,
    shift: i64,
    from: i64,
    to: i64,
) -> Result<Vec<Value>, String> {
    let mut statement = db
        .prepare_cached("SELECT start+?3,stop+?3,title,description,is_new FROM public_guide_programme_v1 WHERE feed=?1 AND guide_id=?2 AND stop>(?4-?3) AND start<(?5-?3) ORDER BY start LIMIT 200")
        .map_err(db_error)?;
    let rows = statement
        .query_map(params![feed, guide_id, shift, from, to], |r| {
            let start: i64 = r.get(0)?;
            Ok(json!({"id":format!("{live_id}:public:{start}"),"title":r.get::<_,String>(2)?,
                "description":r.get::<_,Option<String>>(3)?,"start":start,"end":r.get::<_,i64>(1)?,"new":r.get::<_,bool>(4)?}))
        })
        .map_err(db_error)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(db_error)?;
    Ok(rows)
}

pub(crate) fn stream_guide(
    db: &Connection,
    source: &str,
    live_id: &str,
    epg: Option<&str>,
    from: i64,
    to: i64,
) -> Result<Option<(Vec<Value>, &'static str)>, String> {
    let epg = epg.map(str::trim).filter(|id| !id.is_empty());
    let direct = match epg {
        Some(id) => super::schedule::stored(db, source, id, from, to)?,
        None => None,
    };
    let working = epg.filter(|_| direct.as_ref().is_some_and(|rows| !rows.is_empty()));
    let public = stored(db, source, live_id, working, from, to)?;
    if let Some(rows) = public.filter(|rows| !rows.is_empty() || direct.is_none()) {
        return Ok(Some((rows, "public_guide")));
    }
    let label = if source.starts_with("provider:") { "provider_guide" } else { "source_guide" };
    Ok(direct.map(|rows| (rows, label)))
}

type GuideRow = (String, String, String, bool);
type LiveRow = (String, String, String, Option<String>, Option<String>);

fn rematch_inputs(db: &Connection, source: Option<&str>) -> Result<(Vec<GuideRow>, Vec<LiveRow>), String> {
    let channels = db
        .prepare("SELECT feed,guide_id,names,scheduled FROM public_guide_channel_v1")
        .map_err(db_error)?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .map_err(db_error)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(db_error)?;
    let live = db
        .prepare("SELECT l.id,'provider:'||l.provider_id,l.name,l.epg_channel_id,l.category FROM provider_live l JOIN providers p ON p.id=l.provider_id
                  WHERE p.enabled=1 AND p.enable_live=1 AND (?1 IS NULL OR 'provider:'||l.provider_id=?1)
                  UNION ALL SELECT channel_id,source,name,epg_id,group_name FROM live_source_channel_v1 WHERE ?1 IS NULL OR source=?1")
        .map_err(db_error)?
        .query_map([source], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
        .map_err(db_error)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(db_error)?;
    Ok((channels, live))
}

fn catalog_versions(db: &Connection, source: Option<&str>) -> Result<Vec<(String, String)>, String> {
    let mut stmt = db.prepare_cached(
        "SELECT 'provider:'||p.id, CAST(COALESCE(g.generation,0) AS TEXT)
         FROM providers p LEFT JOIN provider_live_generations g ON g.provider_id=p.id
         WHERE p.enabled=1 AND p.enable_live=1 AND (?1 IS NULL OR 'provider:'||p.id=?1)
         UNION ALL SELECT source,digest FROM live_source_index_v1 WHERE ?1 IS NULL OR source=?1
         ORDER BY 1",
    ).map_err(db_error)?;
    let rows = stmt.query_map([source], |r| Ok((r.get(0)?, r.get(1)?))).map_err(db_error)?;
    rows.collect::<rusqlite::Result<_>>().map_err(db_error)
}

pub(crate) fn rematch(service: &ProviderService, source: Option<&str>) -> Result<usize, String> {
    rematch_with_repairs(service, source).map(|result| result.applied)
}

struct Rematch {
    applied: usize,
    repairs: HashSet<(String, String)>,
}

fn rematch_with_repairs(service: &ProviderService, source: Option<&str>) -> Result<Rematch, String> {
    for _ in 0..2 {
        if let Some(result) = rematch_current(service, source)? {
            return Ok(result);
        }
    }
    Err("source_configuration_changed".into())
}

fn rematch_current(service: &ProviderService, source: Option<&str>) -> Result<Option<Rematch>, String> {
    let (versions, (channels, live)) = {
        let db = service.lock()?;
        (catalog_versions(&db, source)?, rematch_inputs(&db, source)?)
    };
    let mut index = live_match::GuideIndex::default();
    let order: HashMap<String, usize> = feeds().into_iter().enumerate().map(|(i, (feed, _))| (feed, i)).collect();
    let mut channels = channels;
    channels.sort_by_cached_key(|(feed, id, _, scheduled)| (!scheduled, order.get(feed).copied().unwrap_or(usize::MAX), id.clone()));
    for (feed, id, names, scheduled) in channels {
        let names: Vec<String> = serde_json::from_str(&names).unwrap_or_default();
        let channel = live_xmltv::GuideChannel { id: id.clone(), names, icon: None };
        if feed.starts_with("imjh/") {
            index.add_fast(&feed, &channel);
        } else {
            index.add(&feed, &channel);
        }
        if scheduled {
            index.mark_scheduled(&id);
        }
    }
    let east_ids: HashSet<_> = live.iter().filter_map(|(_, source, name, epg, group)| {
        let epg = epg.as_deref()?;
        let key = crate::engine_v3::live::matcher::us_guide_key(name, group.as_deref())?;
        (key.feed == live_match::Feed::East).then(|| (source.clone(), epg.to_ascii_lowercase(), key.base))
    }).collect();
    let mut matches = Vec::new();
    for (id, origin, name, epg, group) in live {
        if live_events::parse(&name).is_some() {
            continue;
        }
        let channel = live_model::Channel {
            tvg_id: epg.filter(|id| !id.trim().is_empty()),
            group,
            ..live_model::Channel::named(id.clone(), name)
        };
        if let Some(found) = live_match::best(&channel, &index)
            .filter(|m| m.confidence() == live_match::Confidence::High)
        {
            let shared_epg = channel.tvg_id.as_deref().and_then(|epg| {
                if found.matcher != live_match::Matcher::CountryName || found.shift_hours != 0
                    || !index.is_scheduled(&found.guide.id) || found.guide.country.as_deref() != Some("us")
                {
                    return None;
                }
                let key = crate::engine_v3::live::matcher::us_guide_key(&channel.name, channel.group.as_deref())?;
                let epg = epg.to_ascii_lowercase();
                (key.feed == live_match::Feed::West && east_ids.contains(&(origin.clone(), epg.clone(), key.base)))
                    .then_some(epg)
            });
            matches.push((id, origin, found.guide.feed, found.guide.id, i64::from(found.shift_hours) * 3600, shared_epg));
        }
    }
    let mut db = service.lock()?;
    let tx = db.transaction().map_err(db_error)?;
    if catalog_versions(&tx, source)? != versions {
        return Ok(None);
    }
    tx.execute("DELETE FROM public_guide_match_v2 WHERE (?1 IS NULL OR source=?1) AND source<>'epg_janitor'", [source])
        .map_err(db_error)?;
    {
        let mut insert = tx
            .prepare("INSERT OR REPLACE INTO public_guide_match_v2(live_id,source,feed,guide_id,shift_seconds,shared_epg_id) VALUES(?1,?2,?3,?4,?5,?6)")
            .map_err(db_error)?;
        for (id, origin, feed, guide_id, shift, shared_epg) in &matches {
            insert.execute(params![id, origin, feed, guide_id, shift, shared_epg]).map_err(db_error)?;
        }
    }
    let repairs = crate::engine_v3::live::epg_janitor::revalidate_public_repairs(&tx).map_err(db_error)?;
    request_missing(&tx, &repairs, true)?;
    tx.commit().map_err(db_error)?;
    Ok(Some(Rematch { applied: matches.len(), repairs }))
}

fn request_missing(db: &Connection, repairs: &HashSet<(String, String)>, include_links: bool) -> Result<usize, String> {
    db.execute(
        "WITH wanted(feed,guide_id) AS (
            SELECT feed,guide_id FROM public_guide_match_v2 WHERE ?2
            UNION ALL SELECT value->>0,value->>1 FROM json_each(?1)
         )
         UPDATE public_guide_feed_v1 SET checked_at=CASE WHEN failure IS NULL THEN 0 ELSE checked_at END,
            etag=NULL,last_modified=NULL WHERE feed IN (
            SELECT DISTINCT m.feed FROM wanted m JOIN public_guide_channel_v1 c ON c.feed=m.feed AND c.guide_id=m.guide_id
            WHERE c.scheduled=1 AND NOT EXISTS(SELECT 1 FROM public_guide_programme_v1 p WHERE p.feed=m.feed AND p.guide_id=m.guide_id))",
        params![json!(repairs).to_string(), include_links],
    )
    .map_err(db_error)
}

fn due(db: &Connection, feed: &str, now: i64) -> Result<bool, String> {
    let last: Option<(i64, Option<String>)> = rusqlite::OptionalExtension::optional(db.query_row(
        "SELECT checked_at,failure FROM public_guide_feed_v1 WHERE feed=?1",
        [feed],
        |r| Ok((r.get(0)?, r.get(1)?)),
    ))
    .map_err(db_error)?;
    Ok(match last {
        None => true,
        Some((checked, None)) => now - checked >= REFRESH_SECONDS,
        Some((checked, Some(_))) => now - checked >= RETRY_SECONDS,
    })
}

fn record(db: &Connection, feed: &str, now: i64, failure: Option<&str>) {
    let _ = db.execute(
        "INSERT INTO public_guide_feed_v1(feed,checked_at,failure) VALUES(?1,?2,?3)
         ON CONFLICT(feed) DO UPDATE SET checked_at=excluded.checked_at,failure=excluded.failure",
        params![feed, now, failure],
    );
}

impl ProviderService {
    pub(crate) fn refresh_repair_candidates(&self) {
        let service = self.clone();
        tokio::spawn(async move {
            let needed = service.blocking(|s| {
                let db = s.lock()?;
                let repairs = crate::engine_v3::live::epg_janitor::wanted_repair_guides(&db).map_err(db_error)?;
                request_missing(&db, &repairs, false)
            }).await;
            if needed.is_ok_and(|count| count > 0) {
                service.refresh_public_guide_if_due();
            }
        });
    }

    pub(crate) fn rematch_public_guide(&self, source: Option<String>) {
        let service = self.clone();
        tokio::spawn(async move {
            let _ = service.blocking(move |s| rematch(&s, source.as_deref())).await;
            service.refresh_public_guide_if_due();
        });
    }

    pub(super) fn refresh_public_guide_if_due(&self) {
        let now = crate::util::now();
        let wanted = self.lock().is_ok_and(|db| {
            db.query_row("SELECT EXISTS(SELECT 1 FROM provider_live) OR EXISTS(SELECT 1 FROM live_source_channel_v1)", [], |r| r.get::<_, bool>(0))
                .unwrap_or(false)
                && feeds().iter().any(|(feed, _)| due(&db, feed, now).unwrap_or(false))
        });
        if !wanted || !REFRESHING.lock().is_ok_and(|mut busy| !std::mem::replace(&mut *busy, true)) {
            return;
        }
        let service = self.clone();
        let feeds = feeds();
        tokio::spawn(async move {
            let mut changed = false;
            for (feed, url) in feeds {
                match service.refresh_feed(&feed, &url).await {
                    Ok(updated) => changed |= updated,
                    Err(code) => tracing::warn!(feed = %feed, code = %code, "public guide refresh failed"),
                }
            }
            if changed {
                let _ = service.blocking(|s| rematch(&s, None)).await;
            }
            if let Ok(mut busy) = REFRESHING.lock() {
                *busy = false;
            }
        });
    }

    pub(super) async fn refresh_feed(&self, feed: &str, url: &str) -> Result<bool, String> {
        let now = crate::util::now();
        let name = feed.to_owned();
        let validators = self
            .blocking(move |s| {
                let db = s.lock()?;
                if !due(&db, &name, now)? {
                    return Ok(None);
                }
                rusqlite::OptionalExtension::optional(db.query_row(
                    "SELECT etag,last_modified FROM public_guide_feed_v1 WHERE feed=?1 AND fetched_at IS NOT NULL",
                    [&name],
                    |r| Ok(Validators { etag: r.get(0)?, last_modified: r.get(1)? }),
                ))
                .map(|found| Some(found.unwrap_or_default()))
                .map_err(db_error)
            })
            .await?;
        let Some(validators) = validators else {
            return Ok(false);
        };
        let result = self.fetch_feed(feed, url, now, &validators).await;
        if let Err(code) = &result {
            record(&*self.lock()?, feed, now, Some(code));
        }
        result
    }

    async fn fetch_feed(&self, feed: &str, url: &str, now: i64, validators: &Validators) -> Result<bool, String> {
        let target = url::Url::parse(url).map_err(|_| "public_guide_invalid")?;
        let fetched = crate::source_http::conditional_bytes(
            target,
            MAX_FEED,
            Duration::from_secs(180),
            self.fixture_transport(),
            MAX_FEED_REDIRECTS,
            validators,
        )
        .await
        .map_err(|e| e.provider_code().to_owned())?;
        let body = match fetched {
            Fetched::NotModified if validators.etag.is_none() && validators.last_modified.is_none() => {
                return Err("public_guide_invalid".into());
            }
            Fetched::NotModified => {
                record(&*self.lock()?, feed, now, None);
                return Ok(false);
            }
            Fetched::Body(body) => body,
        };
        let validators = body.validators;
        let parsed = tokio::task::spawn_blocking(move || parse(&body.response.body, now))
            .await
            .map_err(|_| "public_guide_invalid")??;
        self.store_feed(feed, parsed, now, validators).await?;
        Ok(true)
    }

    pub(super) async fn store_feed(&self, feed: &str, parsed: Parsed, now: i64, validators: Validators) -> Result<(), String> {
        let feed = feed.to_owned();
        self.blocking(move |s| {
            {
                let mut db = s.lock()?;
                let tx = db.transaction().map_err(db_error)?;
                tx.execute("DELETE FROM public_guide_channel_v1 WHERE feed=?1", [&feed]).map_err(db_error)?;
                {
                    let mut insert = tx
                        .prepare("INSERT OR IGNORE INTO public_guide_channel_v1(feed,guide_id,names,scheduled) VALUES(?1,?2,?3,?4)")
                        .map_err(db_error)?;
                    for (channel, scheduled) in &parsed.channels {
                        insert
                            .execute(params![feed, channel.id, json!(channel.names).to_string(), scheduled])
                            .map_err(db_error)?;
                    }
                }
                tx.commit().map_err(db_error)?;
            }
            let repairs = rematch_with_repairs(&s, None)?.repairs;
            let mut wanted: HashSet<String> = {
                let db = s.lock()?;
                let mut statement = db
                    .prepare_cached("SELECT DISTINCT guide_id FROM public_guide_match_v2 WHERE feed=?1")
                    .map_err(db_error)?;
                let ids = statement
                    .query_map([&feed], |r| r.get(0))
                    .map_err(db_error)?
                    .collect::<rusqlite::Result<_>>()
                    .map_err(db_error)?;
                ids
            };
            wanted.extend(repairs.into_iter().filter_map(|(f, id)| (f == feed).then_some(id)));
            {
                let mut db = s.lock()?;
                let tx = db.transaction().map_err(db_error)?;
                tx.execute("DELETE FROM public_guide_programme_v1 WHERE feed=?1", [&feed]).map_err(db_error)?;
                tx.commit().map_err(db_error)?;
            }
            let filtered: Vec<_> = parsed
                .rows
                .iter()
                .filter(|row| wanted.contains(&row.epg_id))
                .collect();
            for chunk in filtered.chunks(5000) {
                let mut db = s.lock()?;
                let tx = db.transaction().map_err(db_error)?;
                {
                    let mut insert = tx
                        .prepare_cached("INSERT OR IGNORE INTO public_guide_programme_v1(feed,guide_id,start,stop,title,description,is_new) VALUES(?1,?2,?3,?4,?5,?6,?7)")
                        .map_err(db_error)?;
                    for row in chunk {
                        insert
                            .execute(params![feed, row.epg_id, row.start, row.stop, row.title, row.description, row.new])
                            .map_err(db_error)?;
                    }
                }
                tx.commit().map_err(db_error)?;
            }
            let db = s.lock()?;
            db.execute(
                "INSERT INTO public_guide_feed_v1(feed,checked_at,fetched_at,etag,last_modified,failure) VALUES(?1,?2,?2,?3,?4,NULL)
                 ON CONFLICT(feed) DO UPDATE SET checked_at=excluded.checked_at,fetched_at=excluded.fetched_at,etag=excluded.etag,last_modified=excluded.last_modified,failure=NULL",
                params![feed, now, validators.etag, validators.last_modified],
            )
            .map_err(db_error)?;
            Ok(())
        })
        .await
    }
}

#[cfg(test)]
#[path = "public_guide_tests.rs"]
mod tests;

#[cfg_attr(not(feature = "live-runtime"), allow(dead_code))]
pub(crate) type IndexedChannel = (String, String, Option<String>, Option<String>);

#[cfg_attr(not(feature = "live-runtime"), allow(dead_code))]
pub(crate) fn index_source(db: &mut Connection, source: &str, channels: &[IndexedChannel]) -> Result<bool, String> {
    use sha2::Digest;
    let mut hash = sha2::Sha256::new();
    for (id, name, epg, group) in channels {
        for part in [id.as_str(), name, epg.as_deref().unwrap_or(""), group.as_deref().unwrap_or("")] {
            hash.update(part.as_bytes());
            hash.update([0]);
        }
    }
    let digest = format!("{:x}", hash.finalize());
    let known: Option<String> = rusqlite::OptionalExtension::optional(db.query_row(
        "SELECT digest FROM live_source_index_v1 WHERE source=?1",
        [source],
        |r| r.get(0),
    ))
    .map_err(db_error)?;
    if known.as_deref() == Some(digest.as_str()) {
        return Ok(false);
    }
    let tx = db.transaction().map_err(db_error)?;
    tx.execute("DELETE FROM live_source_channel_v1 WHERE source=?1", [source]).map_err(db_error)?;
    {
        let mut insert = tx
            .prepare("INSERT OR IGNORE INTO live_source_channel_v1(source,channel_id,name,epg_id,group_name) VALUES(?1,?2,?3,?4,?5)")
            .map_err(db_error)?;
        for (id, name, epg, group) in channels {
            insert.execute(params![source, id, name, epg, group]).map_err(db_error)?;
        }
    }
    tx.execute(
        "INSERT INTO live_source_index_v1(source,digest) VALUES(?1,?2) ON CONFLICT(source) DO UPDATE SET digest=excluded.digest",
        params![source, digest],
    )
    .map_err(db_error)?;
    tx.commit().map_err(db_error)?;
    Ok(true)
}

pub(crate) fn prune_sources(db: &Connection) -> Result<(), String> {
    let gone = "(source LIKE 'xtream:%' AND CAST(substr(source,8) AS INTEGER) NOT IN (SELECT id FROM engine_xtream_connections WHERE enabled=1))
        OR (source LIKE 'm3u:%' AND CAST(substr(source,5) AS INTEGER) NOT IN (SELECT id FROM engine_m3u_connections WHERE enabled=1))";
    for table in ["live_source_channel_v1", "live_source_index_v1", "live_source_schedule_v1", "live_source_fetch_v1", "public_guide_match_v2"] {
        db.execute(&format!("DELETE FROM {table} WHERE {gone}"), []).map_err(db_error)?;
    }
    Ok(())
}
