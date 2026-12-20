use super::*;
use crate::provider::public_guide;
use std::collections::HashSet;
use std::sync::LazyLock;

#[cfg_attr(test, allow(dead_code))]
const MAX_XMLTV: usize = 96 * 1024 * 1024;
const MAX_ROWS: usize = 400_000;
const REFRESH_SECONDS: i64 = 24 * 60 * 60;
pub(super) const RETRY_SECONDS: i64 = 60 * 60;
const PAST_SECONDS: i64 = 2 * 60 * 60;
const AHEAD_SECONDS: i64 = 36 * 60 * 60;

static REFRESHING: LazyLock<std::sync::Mutex<HashSet<String>>> = LazyLock::new(Default::default);

#[cfg(not(test))]
fn refreshing(source: &str) -> String {
    source.to_owned()
}

#[cfg(test)]
fn refreshing(source: &str) -> String {
    format!("{source}@{:?}", std::thread::current().id())
}

#[cfg(test)]
pub(super) fn refresh_running(source: &str) -> bool {
    REFRESHING.lock().unwrap().contains(&refreshing(source))
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_RESPONSES: std::cell::RefCell<HashMap<String, (u16, Option<String>, Vec<u8>)>> = Default::default();
    pub(super) static TEST_REQUESTS: std::cell::RefCell<Vec<(String, Option<String>)>> = Default::default();
}

pub(super) struct Row {
    epg_id: String,
    start: i64,
    stop: i64,
    title: String,
    description: Option<String>,
    new: bool,
}

pub(super) fn index(app: &App, source: &str, channels: &[PrivateChannel]) {
    let rows: Vec<public_guide::IndexedChannel> = channels
        .iter()
        .map(|c| {
            (
                c.channel.id.clone(),
                c.channel.card.title.clone(),
                c.epg_id.clone().filter(|id| !id.trim().is_empty()),
                c.channel.group_name.clone(),
            )
        })
        .collect();
    let (app, source) = (app.clone(), source.to_owned());
    tokio::spawn(async move {
        let db = app.db.clone();
        let indexed = source.clone();
        let changed = tokio::task::spawn_blocking(move || {
            let mut db = db.lock().map_err(|_| "Database unavailable".to_owned())?;
            public_guide::index_source(&mut db, &indexed, &rows)
        })
        .await;
        if matches!(changed, Ok(Ok(true))) {
            app.providers.rematch_public_guide(Some(source));
        }
    });
}

fn programme(value: &Value) -> Option<LiveProgram> {
    Some(LiveProgram {
        id: value["id"].as_str()?.into(),
        title: value["title"].as_str()?.into(),
        description: value["description"].as_str().map(str::to_owned),
        start_millis: u64::try_from(value["start"].as_i64()?).ok()?.checked_mul(1000)?,
        end_millis: u64::try_from(value["end"].as_i64()?).ok()?.checked_mul(1000)?,
        new: value["new"].as_bool().unwrap_or(false),
    })
}

fn guide(channel_id: &str, programs: &[Value], reason: &str) -> LiveGuide {
    let programs: Vec<LiveProgram> = programs.iter().filter_map(programme).collect();
    let empty = programs.is_empty();
    LiveGuide {
        channel_id: channel_id.into(),
        programs,
        availability: if empty { Availability::Unsupported } else { Availability::Available },
        reason: empty.then(|| reason.into()),
    }
}

pub(super) fn serve(app: &App, source: &str, channel: &PrivateChannel) -> Result<Option<LiveGuide>, ApiError> {
    let now = util::now();
    let id = &channel.channel.id;
    {
        let db = app.db.lock().map_err(|_| ApiError::from("Database unavailable"))?;
        if let Some(epg) = channel.epg_id.as_deref().filter(|e| !e.trim().is_empty()) {
            if let Some(programs) = stored(&db, source, epg, now - PAST_SECONDS)? {
                return Ok(Some(guide(id, &programs, "No programme guide for this channel")));
            }
        }
        if let Some(programs) = public_guide::stored(&db, id, now - PAST_SECONDS, i64::MAX)? {
            return Ok(Some(guide(id, &programs, "No programme guide for this channel")));
        }
    }
    Ok(crate::provider::event_guide(id, &channel.channel.card.title, now).map(|value| {
        let reason = if value["nothing_scheduled"] == true { "Nothing scheduled" } else { "No programme guide for this channel" };
        guide(id, value["programs"].as_array().map_or(&[][..], Vec::as_slice), reason)
    }))
}

pub(super) fn fetched(app: &App, source: &str) -> bool {
    app.db.lock().is_ok_and(|db| {
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM live_source_fetch_v1 WHERE source=?1 AND fetched_at IS NOT NULL)",
            [source],
            |r| r.get::<_, bool>(0),
        )
        .unwrap_or(false)
    })
}

fn stored(db: &Connection, source: &str, epg: &str, from: i64) -> Result<Option<Vec<Value>>, ApiError> {
    let epg = epg.to_lowercase();
    let has: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM live_source_schedule_v1 WHERE source=?1 AND epg_id=?2)",
            params![source, epg],
            |r| r.get(0),
        )
        .map_err(db_error)?;
    if !has {
        return Ok(None);
    }
    let mut statement = db
        .prepare("SELECT start,stop,title,description,is_new FROM live_source_schedule_v1 WHERE source=?1 AND epg_id=?2 AND stop>?3 ORDER BY start LIMIT 200")
        .map_err(db_error)?;
    let rows = statement
        .query_map(params![source, epg, from], |r| {
            let start: i64 = r.get(0)?;
            Ok(json!({"id":format!("{epg}:{start}"),"title":r.get::<_,String>(2)?,
                "description":r.get::<_,Option<String>>(3)?,"start":start,"end":r.get::<_,i64>(1)?,"new":r.get::<_,bool>(4)?}))
        })
        .map_err(db_error)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(db_error)?;
    Ok(Some(rows))
}

pub(super) fn due(db: &Connection, source: &str, now: i64) -> bool {
    let guided = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM live_source_channel_v1 WHERE source=?1 AND COALESCE(epg_id,'')<>'')",
            [source],
            |r| r.get::<_, bool>(0),
        )
        .unwrap_or(false);
    if !guided {
        return false;
    }
    let last: Option<(i64, Option<String>)> = rusqlite::OptionalExtension::optional(db.query_row(
        "SELECT checked_at,failure FROM live_source_fetch_v1 WHERE source=?1",
        [source],
        |r| Ok((r.get(0)?, r.get(1)?)),
    ))
    .unwrap_or(None);
    match last {
        None => true,
        Some((checked, None)) => now - checked >= REFRESH_SECONDS,
        Some((checked, Some(_))) => now - checked >= RETRY_SECONDS,
    }
}

fn record(db: &Connection, source: &str, now: i64, failure: Option<&str>) {
    let _ = db.execute(
        "INSERT INTO live_source_fetch_v1(source,checked_at,failure) VALUES(?1,?2,?3)
         ON CONFLICT(source) DO UPDATE SET checked_at=excluded.checked_at,failure=excluded.failure",
        params![source, now, failure],
    );
}

pub(super) fn parse(body: &[u8], epg_ids: &HashSet<String>, now: i64) -> Result<Vec<Row>, String> {
    let window = live_xmltv::Window {
        from: chrono::DateTime::from_timestamp(now - PAST_SECONDS, 0).ok_or("clock_unavailable")?,
        to: chrono::DateTime::from_timestamp(now + AHEAD_SECONDS, 0).ok_or("clock_unavailable")?,
    };
    let wanted = epg_ids.clone();
    let mut rows = Vec::new();
    for item in crate::provider::xmltv_items(body)
        .programmes_for(move |id| wanted.contains(&id.to_lowercase()))
        .within(window)
    {
        let live_xmltv::Item::Programme(p) = item.map_err(|_| "guide_invalid")? else {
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

pub(super) fn xtream_url(credentials: &XtreamConfiguration) -> Option<String> {
    let mut url = viptv_provider::normalize::endpoint(&credentials.server_url, "xmltv.php").ok()?;
    url.query_pairs_mut()
        .append_pair("username", &credentials.username)
        .append_pair("password", &credentials.password);
    Some(url.into())
}

pub(super) fn refresh_if_due(
    app: &App,
    lease: &ResourceLease,
    profile: i64,
    revision: u64,
    connection: &IntegrationConnection,
    url: Option<String>,
) {
    let Some(url) = url.filter(|u| !u.is_empty()) else {
        return;
    };
    let source = connection.id.clone();
    let now = util::now();
    if !app.db.lock().is_ok_and(|db| due(&db, &source, now)) {
        return;
    }
    let key = refreshing(&source);
    if !REFRESHING.lock().is_ok_and(|mut set| set.insert(key.clone())) {
        return;
    }
    let (app, lease, connection) = (app.clone(), lease.clone(), connection.clone());
    tokio::spawn(async move {
        if let Err(code) = refresh(&app, &lease, profile, revision, &connection, &url).await {
            tracing::warn!(source = %connection.id, code = %code, "live guide refresh failed");
        }
        if let Ok(mut set) = REFRESHING.lock() {
            set.remove(&key);
        }
    });
}

struct Fetched {
    status: u16,
    etag: Option<String>,
    last_modified: Option<String>,
    body: Vec<u8>,
}

#[cfg(not(test))]
async fn fetch(
    app: &App,
    lease: &ResourceLease,
    profile: i64,
    revision: u64,
    connection: &IntegrationConnection,
    url: &str,
    validators: (Option<String>, Option<String>),
) -> Result<Fetched, String> {
    let owner = app.clone();
    let scoped = (lease.clone(), connection.clone());
    let authorize: std::sync::Arc<dyn Fn() -> bool + Send + Sync> = std::sync::Arc::new(move || {
        if super::super::configuration::validate_revision(&owner, profile, revision).is_err() {
            return false;
        }
        let Ok(db) = owner.db.lock() else { return false };
        scoped.0.validate(&db).is_ok() && configuration::available_private(&db, &scoped.0, &scoped.1)
    });
    let uri = url::Url::parse(url).map_err(|_| "invalid_guide_endpoint")?;
    let mut input = viptv_engine::egress::HttpRequest::get(uri);
    input.timeout = Some(Duration::from_secs(40));
    input.max_redirects = Some(4);
    if let Some(etag) = validators.0 {
        input.headers.insert("if-none-match".into(), etag);
    }
    if let Some(modified) = validators.1 {
        input.headers.insert("if-modified-since".into(), modified);
    }
    let response = viptv_engine::egress::ScopedHttp::new(authorize)
        .fetch(input, MAX_XMLTV, false)
        .await
        .map_err(|error| if error == viptv_engine::Error::TooLarge { "guide_too_large" } else { "guide_unavailable" })?;
    Ok(Fetched {
        status: response.status,
        etag: response.headers.get("etag").cloned(),
        last_modified: response.headers.get("last-modified").cloned(),
        body: response.body,
    })
}

#[cfg(test)]
async fn fetch(
    _: &App,
    _: &ResourceLease,
    _: i64,
    _: u64,
    connection: &IntegrationConnection,
    _: &str,
    validators: (Option<String>, Option<String>),
) -> Result<Fetched, String> {
    TEST_REQUESTS.with(|r| r.borrow_mut().push((connection.id.clone(), validators.0.clone())));
    let (status, etag, body) = TEST_RESPONSES
        .with(|r| r.borrow().get(&connection.id).cloned())
        .ok_or("guide_unavailable")?;
    if status == 200 && etag.is_some() && etag == validators.0 {
        return Ok(Fetched { status: 304, etag: None, last_modified: None, body: vec![] });
    }
    Ok(Fetched { status, etag, last_modified: None, body })
}

pub(super) async fn refresh(
    app: &App,
    lease: &ResourceLease,
    profile: i64,
    revision: u64,
    connection: &IntegrationConnection,
    url: &str,
) -> Result<usize, String> {
    let now = util::now();
    let source = connection.id.clone();
    let result = refresh_inner(app, lease, profile, revision, connection, url, now).await;
    if let Err(code) = &result {
        if let Ok(db) = app.db.lock() {
            record(&db, &source, now, Some(code));
        }
    }
    result
}

async fn refresh_inner(
    app: &App,
    lease: &ResourceLease,
    profile: i64,
    revision: u64,
    connection: &IntegrationConnection,
    url: &str,
    now: i64,
) -> Result<usize, String> {
    let source = connection.id.clone();
    let (validators, ids) = {
        let db = app.db.lock().map_err(|_| "database_unavailable")?;
        let validators = rusqlite::OptionalExtension::optional(db.query_row(
            "SELECT etag,last_modified FROM live_source_fetch_v1 WHERE source=?1 AND fetched_at IS NOT NULL",
            [&source],
            |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?)),
        ))
        .map_err(|_| "database_unavailable")?
        .unwrap_or_default();
        let ids = db
            .prepare("SELECT DISTINCT lower(epg_id) FROM live_source_channel_v1 WHERE source=?1 AND COALESCE(epg_id,'')<>''")
            .and_then(|mut s| s.query_map([&source], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<HashSet<_>>>())
            .map_err(|_| "database_unavailable")?;
        (validators, ids)
    };
    let fetched = fetch(app, lease, profile, revision, connection, url, validators).await?;
    if fetched.status == 304 {
        if let Ok(db) = app.db.lock() {
            record(&db, &source, now, None);
        }
        return Ok(0);
    }
    if !(200..300).contains(&fetched.status) {
        return Err("guide_unavailable".into());
    }
    let body = fetched.body;
    let tagged = !ids.is_empty();
    let rows = tokio::task::spawn_blocking(move || parse(&body, &ids, now))
        .await
        .map_err(|_| "guide_invalid")??;
    if rows.is_empty() && tagged {
        let db = app.db.lock().map_err(|_| "database_unavailable")?;
        db.execute(
            "INSERT INTO live_source_fetch_v1(source,checked_at,fetched_at,failure) VALUES(?1,?2,?2,'guide_empty')
             ON CONFLICT(source) DO UPDATE SET checked_at=excluded.checked_at,fetched_at=COALESCE(fetched_at,excluded.fetched_at),failure=excluded.failure",
            params![source, now],
        )
        .map_err(|_| "database_unavailable")?;
        return Err("guide_empty".into());
    }
    let count = rows.len();
    let db = app.db.clone();
    let (etag, modified) = (fetched.etag, fetched.last_modified);
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        {
            let mut db = db.lock().map_err(|_| "database_unavailable")?;
            let tx = db.transaction().map_err(|_| "database_unavailable")?;
            tx.execute("DELETE FROM live_source_schedule_v1 WHERE source=?1", [&source])
                .map_err(|_| "database_unavailable")?;
            tx.commit().map_err(|_| "database_unavailable")?;
        }
        for chunk in rows.chunks(5000) {
            let mut db = db.lock().map_err(|_| "database_unavailable")?;
            let tx = db.transaction().map_err(|_| "database_unavailable")?;
            {
                let mut insert = tx
                    .prepare_cached("INSERT OR IGNORE INTO live_source_schedule_v1(source,epg_id,start,stop,title,description,is_new) VALUES(?1,?2,?3,?4,?5,?6,?7)")
                    .map_err(|_| "database_unavailable")?;
                for row in chunk {
                    insert
                        .execute(params![source, row.epg_id, row.start, row.stop, row.title, row.description, row.new])
                        .map_err(|_| "database_unavailable")?;
                }
            }
            tx.commit().map_err(|_| "database_unavailable")?;
        }
        let db = db.lock().map_err(|_| "database_unavailable")?;
        db.execute(
            "INSERT INTO live_source_fetch_v1(source,checked_at,fetched_at,etag,last_modified,failure) VALUES(?1,?2,?2,?3,?4,NULL)
             ON CONFLICT(source) DO UPDATE SET checked_at=excluded.checked_at,fetched_at=excluded.fetched_at,etag=excluded.etag,last_modified=excluded.last_modified,failure=NULL",
            params![source, now, etag, modified],
        )
        .map_err(|_| "database_unavailable")?;
        Ok(())
    })
    .await
    .map_err(|_| "database_unavailable")??;
    Ok(count)
}
