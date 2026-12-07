use super::*;
use chrono::{DateTime, NaiveDate};
use std::collections::{HashMap, HashSet};
use std::time::Instant;
use viptv_engine::{
    identity::{EpisodeCoordinates, ExternalId},
    playback::PlaybackRecord,
};

pub(crate) const MAX_SERIES: usize = 50;
const CONCURRENCY: usize = 4;
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(8);
const DEADLINE: Duration = Duration::from_secs(12);
const TTL: Duration = Duration::from_secs(30 * 60);
pub(crate) const PARTIAL_TTL: Duration = Duration::from_secs(15);
pub(crate) const HORIZON_MILLIS: u64 = 180 * 24 * 3_600_000;
const CACHED_PROFILES: usize = 1024;

#[derive(Clone)]
pub(crate) struct Episode {
    pub(crate) series: Card,
    pub(crate) episode: Card,
    pub(crate) released_at_millis: u64,
    pub(crate) released_at_date: Option<String>,
    pub(crate) keys: Vec<String>,
}

pub(crate) struct Episodes {
    pub(crate) episodes: Vec<Episode>,
    pub(crate) pending: bool,
    failed: bool,
}

#[derive(Clone, PartialEq)]
struct CacheKey {
    account: i64,
    configuration: u64,
    addon_revision: String,
    simkl: bool,
    series: Vec<(String, String)>,
    window: Option<(NaiveDate, NaiveDate)>,
}
type Slot = tokio::sync::Mutex<Option<(Instant, CacheKey, Arc<Episodes>)>>;
/// The `Weak` keeps the database's allocation alive, so its address cannot name another database.
type Slots = HashMap<(usize, i64), (std::sync::Weak<std::sync::Mutex<Connection>>, Arc<Slot>)>;

fn cache() -> &'static std::sync::Mutex<Slots> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<Slots>> = std::sync::OnceLock::new();
    CACHE.get_or_init(Default::default)
}

pub(crate) fn is_episodic_kind(kind: &str) -> bool {
    !kind.is_empty()
        && kind.len() <= 64
        && kind
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
        && !matches!(
            kind.to_ascii_lowercase().as_str(),
            "movie" | "live" | "channel"
        )
}

fn valid_episodic_identity(identity: &MediaIdentity) -> bool {
    let bounded = |value: &str, max: usize| {
        !value.is_empty() && value.len() <= max && !value.chars().any(char::is_control)
    };
    bounded(&identity.id, 512)
        && is_episodic_kind(&identity.kind)
        && identity.episode.is_none()
        && identity.ids.len() <= 32
        && identity
            .ids
            .iter()
            .all(|id| bounded(&id.namespace, 64) && bounded(&id.value, 512))
        && identity.edition.as_ref().is_none_or(|v| bounded(v, 512))
}

fn parent_id_from_progress(id: &str, title_id: &str, context: &Value) -> String {
    if !title_id.is_empty() {
        return title_id.to_owned();
    }
    if let Some(series_id) = context["series_id"].as_str().filter(|s| !s.is_empty()) {
        return series_id.to_owned();
    }
    let parts: Vec<&str> = id.rsplitn(3, ':').collect();
    if parts.len() == 3
        && !parts[0].is_empty()
        && !parts[1].is_empty()
        && parts[0].bytes().all(|b| b.is_ascii_digit())
        && parts[1].bytes().all(|b| b.is_ascii_digit())
        && !parts[2].is_empty()
    {
        return parts[2].to_owned();
    }
    let prefix_parts: Vec<&str> = id.split(':').collect();
    if prefix_parts.len() == 3
        && matches!(prefix_parts[0], "kitsu" | "mal" | "anilist" | "anidb")
        && !prefix_parts[1].is_empty()
        && !prefix_parts[2].is_empty()
        && prefix_parts[2].bytes().all(|b| b.is_ascii_digit())
    {
        return format!("{}:{}", prefix_parts[0], prefix_parts[1]);
    }
    id.to_owned()
}

pub(crate) fn has_series_db(db: &Connection, profile: i64) -> Result<bool, ApiError> {
    Ok(!series_db(db, profile)?.is_empty())
}

fn push_unique(
    out: &mut Vec<Card>,
    seen: &mut HashSet<(String, String)>,
    card: Card,
) {
    if out.len() >= MAX_SERIES || !valid_episodic_identity(&card.identity) {
        return;
    }
    let key = (card.identity.kind.clone(), card.identity.id.clone());
    if seen.insert(key) {
        out.push(card);
    }
}

fn series_db(db: &Connection, profile: i64) -> Result<Vec<Card>, ApiError> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    let mut fav_query = db
        .prepare("SELECT id,type,name,poster,context,added_at_millis FROM favorites WHERE profile_id=?1 AND lower(type) NOT IN ('movie','live','channel') ORDER BY added_at_millis IS NULL,added_at_millis DESC,id LIMIT ?2")
        .map_err(db_error)?;
    let fav_items = fav_query
        .query_map(params![profile, MAX_SERIES as i64], |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "type": r.get::<_, String>(1)?,
                "name": r.get::<_, String>(2)?,
                "poster": r.get::<_, Option<String>>(3)?,
                "added_at_millis": r.get::<_, Option<u64>>(5)?,
                "engine_favorite": serde_json::from_str::<Value>(&r.get::<_, Option<String>>(4)?.unwrap_or_default()).unwrap_or(Value::Null),
            }))
        })
        .map_err(db_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(db_error)?;
    for item in &fav_items {
        if let Some(card) = super::super::library::card(item) {
            push_unique(&mut out, &mut seen, card);
        }
    }

    if out.len() < MAX_SERIES {
        let mut scoped_fav = db
            .prepare("SELECT value,added_at_millis FROM engine_scoped_records WHERE profile_id=?1 AND record_kind='favorite' AND lower(kind) NOT IN ('movie','live','channel') ORDER BY added_at_millis IS NULL,added_at_millis DESC,identity_id LIMIT ?2")
            .map_err(db_error)?;
        let rows = scoped_fav
            .query_map(params![profile, MAX_SERIES as i64], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<u64>>(1)?))
            })
            .map_err(db_error)?;
        for row in rows {
            let (raw, added) = row.map_err(db_error)?;
            if let Ok(mut card) = serde_json::from_str::<Card>(&raw) {
                card.added_at_millis = added;
                card.progress = None;
                push_unique(&mut out, &mut seen, card);
            }
        }
    }

    if out.len() < MAX_SERIES {
        let mut hidden_stmt = db
            .prepare("SELECT type,title_id FROM queue_hidden WHERE profile_id=?1")
            .map_err(db_error)?;
        let queue_hidden: HashSet<(String, String)> = hidden_stmt
            .query_map([profile], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(db_error)?
            .collect::<Result<HashSet<_>, _>>()
            .map_err(db_error)?;
        let mut progress_query = db
            .prepare(
                "SELECT id,type,name,poster,position,context,title_id FROM progress WHERE profile_id=?1 AND lower(type) NOT IN ('movie','live','channel') ORDER BY updated_at DESC,rowid DESC LIMIT 500",
            )
            .map_err(db_error)?;
        let rows = progress_query
            .query_map([profile], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, f64>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, String>(6)?,
                ))
            })
            .map_err(db_error)?;
        for row in rows {
            if out.len() >= MAX_SERIES {
                break;
            }
            let (id, kind, name, poster, position, raw_context, title_id) = row.map_err(db_error)?;
            let context = raw_context
                .as_deref()
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                .unwrap_or(Value::Null);
            if context["stremio_completion_only"] == true
                || (position <= 0.0 && context["progress_corrected"] != true)
            {
                continue;
            }
            let series_id = parent_id_from_progress(&id, &title_id, &context);
            if queue_hidden.contains(&(kind.clone(), series_id.clone()))
                || queue_hidden.contains(&(kind.clone(), id.clone()))
            {
                continue;
            }
            let show_name = context["seriesName"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or(&name);
            let item = json!({
                "id": series_id,
                "type": kind,
                "name": show_name,
                "poster": poster,
            });
            if let Some(mut card) = super::super::library::card(&item) {
                if let Some(parent_id) = context
                    .get("parent_identity")
                    .and_then(|v| serde_json::from_value::<MediaIdentity>(v.clone()).ok())
                    .filter(valid_episodic_identity)
                {
                    card.identity = parent_id;
                }
                push_unique(&mut out, &mut seen, card);
            }
        }
    }

    if out.len() < MAX_SERIES {
        let mut hidden_stmt = db
            .prepare("SELECT identity_scope,kind,identity_id FROM engine_scoped_queue_hidden WHERE profile_id=?1")
            .map_err(db_error)?;
        let hidden: HashSet<(String, String, String)> = hidden_stmt
            .query_map([profile], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map_err(db_error)?
            .collect::<Result<HashSet<_>, _>>()
            .map_err(db_error)?;
        let mut scoped_playback = db
            .prepare("SELECT identity_scope,kind,identity_id,value FROM engine_scoped_records WHERE profile_id=?1 AND record_kind='playback' AND lower(kind) NOT IN ('movie','live','channel') ORDER BY updated_at_millis DESC,identity_id LIMIT 200")
            .map_err(db_error)?;
        let rows = scoped_playback
            .query_map([profile], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })
            .map_err(db_error)?;
        for row in rows {
            if out.len() >= MAX_SERIES {
                break;
            }
            let (scope, kind, identity_id, raw) = row.map_err(db_error)?;
            let Ok(record) = serde_json::from_str::<PlaybackRecord>(&raw) else {
                continue;
            };
            let parent = record.parent_identity.clone().unwrap_or_else(|| {
                let mut id = record.identity.clone();
                id.episode = None;
                id
            });
            if hidden.contains(&(scope.clone(), parent.kind.clone(), parent.id.clone()))
                || hidden.contains(&(scope, kind, identity_id))
            {
                continue;
            }
            let mut card = record.card();
            card.identity = parent;
            card.parent_identity = None;
            card.progress = None;
            card.category
                .get_or_insert_with(|| card.identity.kind.clone());
            push_unique(&mut out, &mut seen, card);
        }
    }

    Ok(out)
}

fn cache_window(now: u64, start: NaiveDate, end: NaiveDate) -> Option<(NaiveDate, NaiveDate)> {
    let start_millis = start
        .and_hms_opt(0, 0, 0)
        .and_then(|dt| u64::try_from(dt.and_utc().timestamp_millis()).ok())?;
    let end_millis = end
        .and_hms_opt(23, 59, 59)
        .and_then(|dt| u64::try_from(dt.and_utc().timestamp_millis()).ok())?;
    let within_horizon = start_millis.abs_diff(now) <= HORIZON_MILLIS
        && end_millis.abs_diff(now) <= HORIZON_MILLIS;
    (!within_horizon).then_some((start, end))
}

fn in_window(
    at: u64,
    released_at_date: &Option<String>,
    now: u64,
    window: Option<(NaiveDate, NaiveDate)>,
) -> bool {
    if at.abs_diff(now) <= HORIZON_MILLIS {
        return true;
    }
    let Some((start, end)) = window else {
        return false;
    };
    let day = released_at_date
        .as_deref()
        .and_then(|raw| NaiveDate::parse_from_str(raw, "%Y-%m-%d").ok())
        .or_else(|| DateTime::from_timestamp_millis(at as i64).map(|dt| dt.date_naive()));
    day.is_some_and(|day| day >= start && day <= end)
}

pub(crate) async fn episodes(
    app: &App,
    lease: &ResourceLease,
    profile: i64,
    simkl: bool,
    start: NaiveDate,
    end: NaiveDate,
) -> Result<Arc<Episodes>, ApiError> {
    let now = util::now_millis().max(0) as u64;
    let window = cache_window(now, start, end);
    let (key, series) = {
        let db = app
            .db
            .lock()
            .map_err(|_| ApiError::from("Database unavailable"))?;
        lease.validate(&db)?;
        app.require_profile(&db, profile)?;
        if crate::kids::restricted(&db, &lease.principal)? {
            return Err(auth::forbidden());
        }
        let series = series_db(&db, profile)?;
        let key = CacheKey {
            account: lease.principal.account_id().ok_or_else(auth::forbidden)?,
            configuration: configuration_revision(&db, profile)?,
            addon_revision: app.addons.revision_db(&db)?,
            simkl,
            series: series
                .iter()
                .map(|card| (card.identity.kind.clone(), card.identity.id.clone()))
                .collect(),
            window,
        };
        (key, series)
    };
    if series.is_empty() {
        return Ok(Arc::new(Episodes {
            episodes: vec![],
            pending: false,
            failed: false,
        }));
    }
    let slot = {
        let mut slots = cache()
            .lock()
            .map_err(|_| ApiError::from("Calendar unavailable"))?;
        let id = (Arc::as_ptr(&app.db) as usize, profile);
        if slots.len() >= CACHED_PROFILES && !slots.contains_key(&id) {
            slots.retain(|_, (db, slot)| db.strong_count() > 0 && Arc::strong_count(slot) > 1);
        }
        if slots.len() >= CACHED_PROFILES && !slots.contains_key(&id) {
            Arc::default()
        } else {
            slots
                .entry(id)
                .or_insert_with(|| (Arc::downgrade(&app.db), Default::default()))
                .1
                .clone()
        }
    };
    let mut cached = slot.lock().await;
    if let Some((_, _, value)) = cached.as_ref().filter(|(at, cached_key, value)| {
        let partial = value.pending || value.failed;
        *cached_key == key && at.elapsed() < if partial { PARTIAL_TTL } else { TTL }
    }) {
        return Ok(value.clone());
    }
    let value = Arc::new(fetch(app, lease, profile, simkl, series, window).await);
    configuration::validate_revision(app, profile, key.configuration)?;
    *cached = Some((Instant::now(), key, value.clone()));
    Ok(value)
}

pub(crate) fn identity_keys<'a>(cards: impl IntoIterator<Item = &'a Card>) -> Vec<String> {
    let mut keys = Vec::new();
    for card in cards {
        let id = &card.identity.id;
        keys.push(id.clone());
        if id.starts_with("tt") {
            keys.push(format!("imdb:{id}"));
        }
        for external in &card.identity.ids {
            keys.push(format!("{}:{}", external.namespace, external.value));
        }
    }
    keys.sort();
    keys.dedup();
    keys
}

fn enrich_series_from_meta(series: &mut Card, meta: &Value) {
    if let Some(name) = meta["name"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control))
    {
        if series.title.is_empty() || series.title == series.identity.id {
            series.title = name.to_owned();
        }
    }
    if series.poster.is_none() {
        series.poster = meta["poster"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 4096)
            .map(str::to_owned);
    }
    if series.landscape.is_none() {
        series.landscape = meta["background"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 4096)
            .map(str::to_owned);
    }
    if series.logo.is_none() {
        series.logo = meta["logo"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 4096)
            .map(str::to_owned);
    }
    if let Some(imdb) = meta["imdb_id"]
        .as_str()
        .or_else(|| meta["ids"]["imdb"].as_str())
        .filter(|s| {
            s.strip_prefix("tt")
                .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
        })
    {
        let external = ExternalId {
            namespace: "imdb".into(),
            value: imdb.to_owned(),
        };
        if !series.identity.ids.contains(&external) {
            series.identity.ids.push(external);
        }
    }
}

fn video_to_episode(
    series: &Card,
    video: &Value,
    provider_id: &str,
    metadata_origin: Option<&viptv_engine::origin::MetadataOrigin>,
    keys: &[String],
    now: u64,
    window: Option<(NaiveDate, NaiveDate)>,
) -> Option<Episode> {
    let video_id = video["id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control))?;
    let released_val = if !video["released"].is_null() {
        &video["released"]
    } else if !video["date"].is_null() {
        &video["date"]
    } else {
        &video["firstAired"]
    };
    let released_at_millis = clock(released_val)?;
    let released_at_date = super::release_date(released_val);
    if !in_window(released_at_millis, &released_at_date, now, window) {
        return None;
    }
    let episode_num = video["episode"]
        .as_u64()
        .or_else(|| video["number"].as_u64())
        .or_else(|| {
            let parts: Vec<&str> = video_id.split(':').collect();
            if parts.len() == 3 {
                parts[2].parse::<u64>().ok()
            } else {
                None
            }
        })
        .and_then(|n| u32::try_from(n).ok())?;
    let season = if video["season"].is_null() {
        Some(1)
    } else {
        Some(
            video["season"]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())?,
        )
    };
    let title = video["title"]
        .as_str()
        .or_else(|| video["name"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control))
        .unwrap_or(video_id)
        .to_owned();
    let thumbnail = video["thumbnail"]
        .as_str()
        .or_else(|| video["background"].as_str())
        .filter(|s| !s.is_empty() && s.len() <= 4096)
        .map(str::to_owned);
    let episode = Card {
        metadata_origin: metadata_origin.cloned(),
        identity: MediaIdentity {
            id: video_id.to_owned(),
            kind: series.identity.kind.clone(),
            ids: Vec::new(),
            episode: Some(EpisodeCoordinates {
                order: "aired".into(),
                season,
                episode: episode_num,
            }),
            edition: None,
        },
        provider_id: provider_id.to_owned(),
        title,
        subtitle: None,
        description: video["overview"]
            .as_str()
            .or_else(|| video["description"].as_str())
            .filter(|s| !s.is_empty() && s.len() <= 16_384)
            .map(str::to_owned),
        poster: None,
        landscape: thumbnail,
        logo: None,
        progress: None,
        badges: Vec::new(),
        parent_identity: Some(series.identity.clone()),
        added_at_millis: None,
        released_at_millis: Some(released_at_millis),
        released_at_date: released_at_date.clone(),
        category: series
            .category
            .clone()
            .or_else(|| Some(series.identity.kind.clone())),
        metadata: None,
    };
    Some(Episode {
        series: series.clone(),
        episode,
        released_at_millis,
        released_at_date,
        keys: keys.to_vec(),
    })
}

async fn resolve_calendar_catalogs(
    app: &App,
    lease: &ResourceLease,
    profile: i64,
    series: &[Card],
    deadline: tokio::time::Instant,
    now: u64,
    window: Option<(NaiveDate, NaiveDate)>,
) -> (HashSet<usize>, Vec<Episode>) {
    let mut covered = HashSet::new();
    let mut episodes = Vec::new();
    let Ok((discovery, _)) = configuration::apply(
        app.clone(),
        lease,
        profile,
        viptv_engine::capabilities::Capability::Discovery,
    ) else {
        return (covered, episodes);
    };
    let Ok(catalogs) = discovery.addons.calendar_catalogs().await else {
        return (covered, episodes);
    };
    if catalogs.is_empty() {
        return (covered, episodes);
    }
    let account_id = lease.principal.account_id();
    for catalog in catalogs {
        if tokio::time::Instant::now() >= deadline {
            break;
        }
        let matching: Vec<usize> = series
            .iter()
            .enumerate()
            .filter(|(idx, card)| {
                !covered.contains(idx)
                    && card.identity.kind == catalog.kind
                    && catalog.accepts_id(&card.identity.id)
            })
            .map(|(idx, _)| idx)
            .collect();
        if matching.is_empty() {
            continue;
        }
        let provider_id = format!("addon:{}", catalog.addon_id);
        let origin = account_id.and_then(|account| {
            app.db
                .lock()
                .ok()
                .and_then(|db| origins::for_provider_db(&db, account, &provider_id).ok())
                .flatten()
        });
        for chunk in matching.chunks(catalog.options_limit.max(1)) {
            if tokio::time::Instant::now() >= deadline {
                break;
            }
            let ids: Vec<&str> = chunk
                .iter()
                .map(|&idx| series[idx].identity.id.as_str())
                .collect();
            let Ok(url) = catalog.batch_url(&ids) else {
                continue;
            };
            let fetch_res = tokio::time::timeout_at(
                deadline,
                tokio::time::timeout(LOOKUP_TIMEOUT, discovery.addons.fetch_calendar_catalog(&url)),
            )
            .await;
            let Ok(Ok(Ok(doc))) = fetch_res else {
                continue;
            };
            let Some(items) = doc["metasDetailed"]
                .as_array()
                .or_else(|| doc["metas"].as_array())
            else {
                continue;
            };
            let by_id: HashMap<&str, usize> = chunk
                .iter()
                .map(|&idx| (series[idx].identity.id.as_str(), idx))
                .collect();
            for item in items.iter().take(2000) {
                if !item.is_object() {
                    continue;
                }
                if let Some(videos) = item["videos"].as_array() {
                    let Some(meta_id) = item["id"].as_str() else {
                        continue;
                    };
                    let Some(&idx) = by_id.get(meta_id) else {
                        continue;
                    };
                    covered.insert(idx);
                    let mut parent = series[idx].clone();
                    enrich_series_from_meta(&mut parent, item);
                    let keys = identity_keys([&parent]);
                    for video in videos.iter().take(2000) {
                        if let Some(ep) = video_to_episode(
                            &parent,
                            video,
                            &provider_id,
                            origin.as_ref(),
                            &keys,
                            now,
                            window,
                        ) {
                            episodes.push(ep);
                        }
                    }
                } else {
                    let parent_idx = item["series_id"]
                        .as_str()
                        .or_else(|| item["meta_id"].as_str())
                        .and_then(|id| by_id.get(id).copied())
                        .or_else(|| {
                            let video_id = item["id"].as_str()?;
                            by_id.iter().find_map(|(series_id, &idx)| {
                                video_id
                                    .strip_prefix(series_id)
                                    .is_some_and(|rest| rest.starts_with(':'))
                                    .then_some(idx)
                            })
                        });
                    let Some(idx) = parent_idx else {
                        continue;
                    };
                    let parent = &series[idx];
                    let keys = identity_keys([parent]);
                    if let Some(ep) = video_to_episode(
                        parent,
                        item,
                        &provider_id,
                        origin.as_ref(),
                        &keys,
                        now,
                        window,
                    ) {
                        covered.insert(idx);
                        episodes.push(ep);
                    }
                }
            }
        }
    }
    (covered, episodes)
}

async fn document(
    app: &App,
    lease: &ResourceLease,
    profile: i64,
    simkl: bool,
    series: &Card,
) -> Result<(Card, Vec<EpisodeAvailability>), ApiError> {
    let request = NextEpisodeRequest {
        identity: series.identity.clone(),
        parent_identity: Some(series.identity.clone()),
    };
    super::metadata::series_document(app, lease, profile, &request, simkl, false, LOOKUP_TIMEOUT)
        .await
}

async fn fetch(
    app: &App,
    lease: &ResourceLease,
    profile: i64,
    simkl: bool,
    series: Vec<Card>,
    window: Option<(NaiveDate, NaiveDate)>,
) -> Episodes {
    use futures::StreamExt;
    let deadline = tokio::time::Instant::now() + DEADLINE;
    let now = util::now_millis().max(0) as u64;
    let (covered, mut episodes) =
        resolve_calendar_catalogs(app, lease, profile, &series, deadline, now, window).await;
    let remaining: Vec<Card> = series
        .into_iter()
        .enumerate()
        .filter(|(idx, _)| !covered.contains(idx))
        .map(|(_, card)| card)
        .collect();
    if remaining.is_empty() {
        return Episodes {
            episodes,
            pending: false,
            failed: false,
        };
    }
    let total = remaining.len();
    let mut lookups = futures::stream::iter(remaining)
        .map(|series| async move {
            let found = document(app, lease, profile, simkl, &series).await;
            (series, found)
        })
        .buffer_unordered(CONCURRENCY);
    let (mut answered, mut failed) = (0, false);
    while let Ok(Some((mut series, found))) = tokio::time::timeout_at(deadline, lookups.next()).await
    {
        answered += 1;
        let (parent, entries) = match found {
            Ok((parent, entries)) if parent.identity.id == series.identity.id => (parent, entries),
            _ => {
                failed = true;
                continue;
            }
        };
        if series.title.is_empty() || series.title == series.identity.id {
            series.title = parent.title.clone();
        }
        series.poster = series.poster.or(parent.poster.clone());
        series.landscape = series.landscape.or(parent.landscape.clone());
        series.logo = series.logo.or(parent.logo.clone());
        let keys = identity_keys([&series, &parent]);
        for entry in entries {
            let Some(at) = entry.released_at_millis else {
                continue;
            };
            if !in_window(at, &entry.released_at_date, now, window)
                || entry.card.identity.episode.is_none()
            {
                continue;
            }
            let mut episode = entry.card;
            episode
                .parent_identity
                .get_or_insert_with(|| series.identity.clone());
            episodes.push(Episode {
                series: series.clone(),
                episode,
                released_at_millis: at,
                released_at_date: entry.released_at_date.clone(),
                keys: keys.clone(),
            });
        }
    }
    Episodes {
        episodes,
        pending: answered < total,
        failed,
    }
}
