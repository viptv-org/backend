use super::*;
use viptv_engine::{
    capabilities::{Availability, Capability},
    live::*,
    profile::IntegrationConnection,
};
pub(crate) mod categories;
mod configuration;
pub(crate) mod epg_janitor;
pub(crate) mod favorites;
mod fetch_gates;
pub(crate) mod gaps;
mod guide_fetches;
#[cfg(test)]
#[path = "live/guide_fetches_tests.rs"]
mod guide_fetches_tests;
pub(crate) mod health;
pub(crate) mod lineup;
pub(crate) mod lineup_presets;
pub(crate) mod matcher;
pub(crate) mod organize_http;
mod snapshot;
#[cfg(feature = "live-runtime")]
mod xtream;
#[cfg(feature = "live-runtime")]
mod xtream_configuration;
pub(crate) use configuration::{available_m3u, configure, connections, remove};
pub(crate) use fetch_gates::FetchGates;
pub(crate) use guide_fetches::GuideFetches;
use guide_fetches::{GuideKey, GuideSource, GUIDE_BUDGET};
pub(crate) use lineup::LiveChannelEnrichment;
pub(crate) fn init(db: &Connection) -> rusqlite::Result<()> {
    configuration::init(db)?;
    favorites::init(db)?;
    categories::init(db)?;
    lineup::init(db)?;
    gaps::init(db)?;
    health::init(db)?;
    epg_janitor::init(db)
}
#[cfg(test)]
#[path = "live/missing_channel_tests.rs"]
mod missing_channel_tests;
#[cfg(feature = "live-runtime")]
mod native;
#[cfg(feature = "live-runtime")]
mod guide_store;
#[cfg(all(test, feature = "live-runtime"))]
#[path = "live/guide_store_tests.rs"]
mod guide_store_tests;
#[derive(Clone)]
pub(crate) struct Cache {
    pub revision: i64,
    pub expires: Instant,
    pub channels: Vec<PrivateChannel>,
    pub groups: Vec<LiveGroup>,
    pub guides: HashMap<String, (Instant, LiveGuide)>,
    pub xmltv: Option<(Instant, Arc<str>)>,
}
fn scope(
    app: &App,
    lease: &ResourceLease,
    profile: i64,
) -> Result<
    (
        viptv_engine::profile::ProfileConfiguration,
        Vec<IntegrationConnection>,
    ),
    ApiError,
> {
    let db = app
        .db
        .lock()
        .map_err(|_| ApiError::from("Database unavailable"))?;
    app.require_profile(&db, profile)?;
    kids::require_parent(&db, &lease.principal)?;
    drop(db);
    let (config, connections) = super::configuration::read(app, lease, profile)?;
    let mut config = config;
    config
        .assignments
        .retain(|assignment| connections.iter().any(|c| c.id == assignment.connection_id));
    let allowed = viptv_engine::registry::Registry::builtin()
        .connections_for(&config, &connections, Capability::LiveTv)
        .map_err(|_| ApiError::from("Live connections unavailable"))?
        .into_iter()
        .cloned()
        .collect();
    Ok((config, allowed))
}
#[derive(serde::Deserialize)]
pub(crate) struct LiveChannelsQuery {
    connection_id: Option<String>,
    group_id: Option<String>,
    search: Option<String>,
    #[serde(default)]
    offset: u32,
    limit: Option<u32>,
    page_size: Option<u32>,
    #[serde(default)]
    favorites: bool,
}
impl LiveChannelsQuery {
    fn into_parts(self) -> (LiveQuery, bool) {
        (
            LiveQuery {
                connection_id: self.connection_id,
                group_id: self.group_id,
                search: self.search,
                offset: self.offset,
                limit: self.limit,
                page_size: self.page_size,
            },
            self.favorites,
        )
    }
}
pub(crate) async fn channels(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(profile): Path<i64>,
    Query(request): Query<LiveChannelsQuery>,
) -> ApiResult {
    let (query, favorites_only) = request.into_parts();
    query
        .validate()
        .map_err(|_| ApiError::from("Invalid live query"))?;
    let app = app.with_lease(lease.clone());
    let (config, connections) = scope(&app, &lease, profile)?;
    let favorite_ids = favorites::ids_for_profile(&app, profile)?;
    let favorite_suffix = favorites::catalog_token(favorites_only, &favorite_ids);
    if connections.is_empty() {
        return snapshot::project(
            &app,
            profile,
            config.scope.revision,
            &query,
            "empty",
            0,
            LivePage {
                channels: vec![],
                groups: vec![],
                connections,
                next_cursor: None,
                complete: true,
                availability: Availability::NeedsConfiguration,
                reason: Some("Assign a live TV connection".into()),
                mode: None,
                lineup_id: None,
                hidden_group_count: None,
                adult_filtered: None,
            },
        );
    }
    let account_id = lease.principal.account_id().ok_or_else(auth::forbidden)?;
    let settings = {
        let db = app
            .db
            .lock()
            .map_err(|_| ApiError::from("Database unavailable"))?;
        categories::get_settings(&db, account_id)?
    };
    if query.connection_id.is_none() {
        #[cfg(feature = "live-runtime")]
        if settings.mode == "combined"
            || (settings.mode != "lineup" && settings.combine_sources && connections.len() > 1)
        {
            native::warm_cold(&app, &lease, profile, config.scope.revision, &connections).await;
        }
        if settings.mode == "lineup" {
            if let Some(result) = lineup::serve_lineup_page(
                &app,
                profile,
                account_id,
                config.scope.revision,
                connections.clone(),
                &query,
                &settings,
                favorites_only,
                &favorite_ids,
                &favorite_suffix,
            )
            .await?
            {
                return result;
            }
        } else if settings.mode == "combined" {
            return lineup::serve_combined_page(
                &app,
                profile,
                account_id,
                config.scope.revision,
                connections,
                &query,
                &settings,
                favorites_only,
                &favorite_ids,
                &favorite_suffix,
            )
            .await;
        } else if settings.combine_sources && connections.len() > 1 {
            return lineup::serve_raw_multi_source_page(
                &app,
                profile,
                account_id,
                config.scope.revision,
                connections,
                &query,
                &settings,
                favorites_only,
                &favorite_ids,
                &favorite_suffix,
            )
            .await;
        }
    }
    let selected = if let Some(id) = query.connection_id.as_deref() {
        connections.iter().find(|c| c.id == id).cloned()
    } else {
        let default = {
            let db = app
                .db
                .lock()
                .map_err(|_| ApiError::from("Database unavailable"))?;
            crate::provider::v2::live_catalog(&db, account_id, None)
                .ok()
                .flatten()
        };
        default
            .and_then(|id| {
                connections
                    .iter()
                    .find(|c| c.id == format!("iptv:{id}"))
                    .cloned()
            })
            .or_else(|| connections.first().cloned())
    };
    let Some(connection) = selected else {
        return snapshot::project(&app, profile, config.scope.revision, &query, "empty", 0, LivePage {
            channels: vec![],
            groups: vec![],
            connections,
            next_cursor: None,
            complete: true,
            availability: Availability::NeedsConfiguration,
            reason: Some("Assign a live TV connection".into()),
            mode: None,
            lineup_id: None,
            hidden_group_count: None,
            adult_filtered: None,
        });
    };
    if connection.plugin_id == "m3u" || connection.id.starts_with("xtream:") {
        #[cfg(feature = "live-runtime")]
        return bounded(native::page(
            app,
            lease,
            profile,
            config.scope.revision,
            connection.clone(),
            connections,
            query,
            favorites_only,
            &favorite_ids,
            &favorite_suffix,
        ))
        .await;
        #[cfg(not(feature = "live-runtime"))]
        return Err("Live runtime unavailable".into());
    }
    let id = connection
        .id
        .strip_prefix("iptv:")
        .and_then(|id| id.parse::<i64>().ok())
        .ok_or("Invalid live connection")?;
    let db = app
        .db
        .lock()
        .map_err(|_| ApiError::from("Database unavailable"))?;
    let filter_adult: bool = db
        .query_row(
            "SELECT filter_adult FROM providers WHERE id=?1",
            [id],
            |r| r.get(0),
        )
        .unwrap_or(true);
    let rules = categories::load_rules(&db, account_id)?;
    let hidden_ids = lineup::hidden_category_ids_for_source(&connection.id, &rules);
    let mut group_query = db.prepare("SELECT id,name FROM provider_live_categories_v2 WHERE provider_id=?1 AND (?2=0 OR is_adult=0) ORDER BY ordinal LIMIT 1000").map_err(db_error)?;
    let raw_groups = group_query
        .query_map(params![id, filter_adult], |r| {
            Ok(LiveGroup {
                id: r.get(0)?,
                label: r.get(1)?,
                hidden: None,
                is_adult: None,
                connection_id: None,
                channel_count: None,
            })
        })
        .map_err(db_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(db_error)?;
    let groups = lineup::apply_single_source_group_rules(&connection.id, raw_groups, &rules);
    let limit = query.limit.unwrap_or(100);
    let (total, mut channels) = if query
        .group_id
        .as_deref()
        .is_some_and(|g| hidden_ids.contains(g))
    {
        (0u64, Vec::new())
    } else if hidden_ids.is_empty() {
        let favorite_where = if favorites_only {
            " AND id IN (SELECT channel_id FROM engine_live_favorites WHERE profile_id=?5)"
        } else {
            ""
        };
        let count_sql = format!("SELECT count(*) FROM provider_live WHERE provider_id=?1 AND (?2 IS NULL OR category_id=?2) AND (?3 IS NULL OR instr(lower(name),lower(?3))>0) AND (?4=0 OR is_adult=0){favorite_where}");
        let list_sql = format!("SELECT id,name,logo,category_id,category,COALESCE(number,ordinal+1) FROM provider_live WHERE provider_id=?1 AND (?2 IS NULL OR category_id=?2) AND (?3 IS NULL OR instr(lower(name),lower(?3))>0) AND (?4=0 OR is_adult=0){favorite_where} ORDER BY ordinal,id LIMIT {} OFFSET {}", if favorites_only { "?6" } else { "?5" }, if favorites_only { "?7" } else { "?6" });
        let mut count_params: Vec<rusqlite::types::Value> = vec![
            id.into(),
            query.group_id.clone().into(),
            query.search.clone().into(),
            (if filter_adult { 1i64 } else { 0i64 }).into(),
        ];
        let mut list_params: Vec<rusqlite::types::Value> = vec![
            id.into(),
            query.group_id.clone().into(),
            query.search.clone().into(),
            (if filter_adult { 1i64 } else { 0i64 }).into(),
        ];
        if favorites_only {
            count_params.push(profile.into());
            list_params.push(profile.into());
        }
        list_params.push((limit as i64).into());
        list_params.push((query.offset as i64).into());
        let total: u64 = db
            .query_row(
                &count_sql,
                rusqlite::params_from_iter(count_params.iter()),
                |r| r.get(0),
            )
            .map_err(db_error)?;
        let mut channel_query = db.prepare(&list_sql).map_err(db_error)?;
        let channels = channel_query
            .query_map(rusqlite::params_from_iter(list_params.iter()), |r| {
                let channel_id: String = r.get(0)?;
                let name: String = r.get(1)?;
                Ok(lineup::channel_entry(
                    channel_id,
                    connection.id.clone(),
                    name,
                    r.get::<_, Option<String>>(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get::<_, Option<String>>(3)?.into_iter().collect(),
                    r.get(5)?,
                ))
            })
            .map_err(db_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(db_error)?;
        (total, channels)
    } else {
        let mut hidden_vec: Vec<String> = hidden_ids.into_iter().collect();
        hidden_vec.sort();
        let count_placeholders = (0..hidden_vec.len())
            .map(|i| format!("?{}", i + 5))
            .collect::<Vec<_>>()
            .join(",");
        let list_placeholders = (0..hidden_vec.len())
            .map(|i| format!("?{}", i + 7))
            .collect::<Vec<_>>()
            .join(",");
        let favorite_count = if favorites_only {
            format!(" AND id IN (SELECT channel_id FROM engine_live_favorites WHERE profile_id=?{})", hidden_vec.len() + 5)
        } else {
            String::new()
        };
        let favorite_list = if favorites_only {
            format!(" AND id IN (SELECT channel_id FROM engine_live_favorites WHERE profile_id=?{})", hidden_vec.len() + 7)
        } else {
            String::new()
        };
        let count_sql = format!(
            "SELECT count(*) FROM provider_live WHERE provider_id=?1 AND (?2 IS NULL OR category_id=?2) AND (?3 IS NULL OR instr(lower(name),lower(?3))>0) AND (?4=0 OR is_adult=0) AND (category_id IS NULL OR category_id NOT IN ({count_placeholders})){favorite_count}"
        );
        let list_sql = format!(
            "SELECT id,name,logo,category_id,category,COALESCE(number,ordinal+1) FROM provider_live WHERE provider_id=?1 AND (?2 IS NULL OR category_id=?2) AND (?3 IS NULL OR instr(lower(name),lower(?3))>0) AND (?4=0 OR is_adult=0) AND (category_id IS NULL OR category_id NOT IN ({list_placeholders})){favorite_list} ORDER BY ordinal,id LIMIT ?5 OFFSET ?6"
        );
        let mut count_params: Vec<rusqlite::types::Value> = vec![
            id.into(),
            query.group_id.clone().into(),
            query.search.clone().into(),
            (if filter_adult { 1i64 } else { 0i64 }).into(),
        ];
        let mut list_params: Vec<rusqlite::types::Value> = vec![
            id.into(),
            query.group_id.clone().into(),
            query.search.clone().into(),
            (if filter_adult { 1i64 } else { 0i64 }).into(),
            (limit as i64).into(),
            (query.offset as i64).into(),
        ];
        for h in &hidden_vec {
            count_params.push(h.clone().into());
            list_params.push(h.clone().into());
        }
        if favorites_only {
            count_params.push(profile.into());
            list_params.push(profile.into());
        }
        let total: u64 = db
            .query_row(
                &count_sql,
                rusqlite::params_from_iter(count_params.iter()),
                |r| r.get(0),
            )
            .map_err(db_error)?;
        let mut channel_query = db.prepare(&list_sql).map_err(db_error)?;
        let channels = channel_query
            .query_map(rusqlite::params_from_iter(list_params.iter()), |r| {
                let channel_id: String = r.get(0)?;
                let name: String = r.get(1)?;
                Ok(lineup::channel_entry(
                    channel_id,
                    connection.id.clone(),
                    name,
                    r.get::<_, Option<String>>(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get::<_, Option<String>>(3)?.into_iter().collect(),
                    r.get(5)?,
                ))
            })
            .map_err(db_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(db_error)?;
        (total, channels)
    };
    for ch in &mut channels {
        if let Some(gid) = ch.group_id.as_ref() {
            if let Some(custom) = rules
                .get(&(connection.id.clone(), gid.clone()))
                .and_then(|r| r.custom_name.clone())
            {
                ch.group_name = Some(custom);
            }
        }
    }
    let next = u64::from(query.offset) + u64::from(limit);
    let base_revision = snapshot::catalog_revision(&db, id)?;
    let catalog_revision = if rules.is_empty() {
        format!("{base_revision}{favorite_suffix}")
    } else {
        let rules_rev = categories::rules_revision_token(&db, account_id)?;
        format!("{base_revision}:rules:{rules_rev}{favorite_suffix}")
    };
    let health_keys: Vec<(String, String)> = channels
        .iter()
        .map(|ch| (ch.connection_id.clone(), ch.id.clone()))
        .collect();
    let health_map = health::load_health_map(&db, &health_keys)?;
    let mut enrichment: HashMap<String, LiveChannelEnrichment> = HashMap::new();
    for ch in &channels {
        let stream = lineup::BackingStream {
            source_id: ch.connection_id.clone(),
            raw_channel_id: ch.id.clone(),
            stream_name: ch.card.title.clone(),
            match_method: "raw".into(),
            match_score: 100,
            quality_rank: matcher::extract_quality(&ch.card.title).as_i32(),
            priority: 0,
        };
        enrichment.insert(
            ch.id.clone(),
            lineup::channel_enrichment(&[stream], &health_map, None),
        );
    }
    let hidden_group_count = rules
        .iter()
        .filter(|((source, _), rule)| rule.hidden && source == &connection.id)
        .count() as u32;
    let result = snapshot::project(&app, profile, config.scope.revision, &query, &catalog_revision, total, LivePage {
        channels,
        groups,
        connections,
        next_cursor: (next < total).then(|| next.to_string()),
        complete: next >= total,
        availability: Availability::Available,
        reason: None,
        mode: None,
        lineup_id: None,
        hidden_group_count: None,
        adult_filtered: None,
    });
    favorites::mark_page(
        lineup::attach_page_enrichment(
            result,
            &enrichment,
            lineup::page_meta(&settings, hidden_group_count, filter_adult),
        ),
        &favorite_ids,
    )
}
#[cfg_attr(not(feature = "live-runtime"), allow(unused_variables))]
async fn connection_for(
    app: &App,
    lease: &ResourceLease,
    profile: i64,
    revision: u64,
    connections: &[IntegrationConnection],
    channel: &str,
) -> Result<IntegrationConnection, ApiError> {
    {
        let db = app.db.lock().unwrap();
        let provider: Option<i64> = db
            .query_row(
                "SELECT provider_id FROM provider_live WHERE id=?1",
                [channel],
                |r| r.get(0),
            )
            .optional()
            .map_err(db_error)?;
        if let Some(provider) = provider {
            if let Some(connection) = connections
                .iter()
                .find(|c| c.id == format!("iptv:{provider}"))
            {
                return Ok(connection.clone());
            }
        }
    }
    let cached = |caches: &HashMap<String, Cache>| {
        connections
            .iter()
            .find(|c| {
                caches
                    .get(&c.id)
                    .is_some_and(|cache| cache.channels.iter().any(|c| c.channel.id == channel))
            })
            .cloned()
    };
    if let Some(connection) = cached(&*app.live_cache.lock().await) {
        return Ok(connection);
    }
    #[cfg(feature = "live-runtime")]
    {
        native::warm_cold(app, lease, profile, revision, connections).await;
        let caches = app.live_cache.lock().await;
        if let Some(connection) = cached(&caches) {
            return Ok(connection);
        }
        if connections
            .iter()
            .any(|c| native::is_native(c) && !caches.contains_key(&c.id))
        {
            return Err(channels_warming());
        }
    }
    Err(channel_not_found())
}
pub(crate) fn channel_not_found() -> ApiError {
    ApiError(StatusCode::NOT_FOUND, MSG_LIVE_CHANNEL_NOT_FOUND.into())
}
pub(crate) fn channels_warming() -> ApiError {
    ApiError(StatusCode::SERVICE_UNAVAILABLE, MSG_LIVE_CHANNELS_WARMING.into())
}
pub(crate) async fn guide(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path((profile, channel)): Path<(i64, String)>,
) -> ApiResult {
    let response=guide_inner(State(app),Extension(lease),Path((profile,channel))).await?;
    let now=util::now_millis().max(0) as u64;
    Ok(axum::Json(attach_guide_view(response.0, now)))
}
fn attach_guide_view(mut value: Value, now: u64) -> Value {
    let current = value["programs"]
        .as_array()
        .and_then(|programs| {
            programs.iter().find(|program| {
                program["start_millis"]
                    .as_u64()
                    .is_some_and(|start| start <= now)
                    && program["end_millis"]
                        .as_u64()
                        .is_some_and(|end| end > now)
            })
        })
        .map(|program| program["id"].clone());
    let start = now / 1_800_000 * 1_800_000;
    value["view"] = json!({
        "current_program_id": current,
        "now_millis": now,
        "window_start_millis": start,
        "window_end_millis": start + 7_200_000
    });
    value
}
async fn guide_inner(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path((profile, channel)): Path<(i64, String)>,
) -> ApiResult {
    live_guide(app.with_lease(lease.clone()), lease, profile, channel, None).await
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GuidesRequest {
    channel_ids: Vec<String>,
    from: i64,
    to: i64,
}
const MAX_GUIDE_CHANNELS: usize = 60;
const MAX_GUIDE_WINDOW_SECONDS: i64 = 48 * 60 * 60;
pub(crate) async fn guides(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(profile): Path<i64>,
    request: Result<axum::Json<GuidesRequest>, axum::extract::rejection::JsonRejection>,
) -> ApiResult {
    let invalid = || {
        ApiError(
            StatusCode::BAD_REQUEST,
            "Choose 1 to 60 live channels and a guide window of at most 48 hours.".into(),
        )
    };
    let axum::Json(request) = request.map_err(|_| invalid())?;
    let (from, to) = (request.from, request.to);
    let mut seen = std::collections::HashSet::new();
    let ids: Vec<String> = request
        .channel_ids
        .into_iter()
        .filter(|id| !id.is_empty() && id.len() <= 256 && !id.chars().any(char::is_control))
        .filter(|id| seen.insert(id.clone()))
        .collect();
    if ids.is_empty()
        || ids.len() > MAX_GUIDE_CHANNELS
        || to <= from
        || to - from > MAX_GUIDE_WINDOW_SECONDS
    {
        return Err(invalid());
    }
    let app = app.with_lease(lease.clone());
    let (config, connections) = scope(&app, &lease, profile)?;
    let active: Arc<[(String, u64)]> = connections.iter()
        .map(|connection| (connection.id.clone(), connection.revision))
        .collect();
    let merged_ids: Vec<String> = ids
        .iter()
        .filter(|id| id.starts_with("lineup:") || id.starts_with("combined:"))
        .cloned()
        .collect();
    let merged_map = if !merged_ids.is_empty() {
        lineup::resolve_merged_guides_batch(
            app.clone(),
            lease.clone(),
            profile,
            config.scope.revision,
            connections,
            merged_ids,
            from,
            to,
        )
        .await?
    } else {
        std::collections::HashMap::new()
    };
    let raw_ids: Vec<String> = ids
        .iter()
        .filter(|id| !id.starts_with("lineup:") && !id.starts_with("combined:"))
        .cloned()
        .collect();
    let sources = guide_sources(&app, &raw_ids, &active)?;
    let deadline = tokio::time::Instant::now() + GUIDE_BUDGET;
    let account = lease.principal.account_id().unwrap_or(-1);
    let raw_guides: Vec<(String, Option<LiveGuide>)> =
        futures::future::join_all(raw_ids.iter().cloned().map(|channel| {
            let key = GuideKey {
                account,
                profile,
                revision: config.scope.revision,
                connections: active.clone(),
                source: sources.get(&channel).cloned().unwrap_or_default(),
                channel: channel.clone(),
                from,
                to,
            };
            let (app, lease) = (app.clone(), lease.clone());
            let fetch = app.live_guide_fetches.clone().start(key, {
                let channel = channel.clone();
                async move {
                    match live_guide(app, lease, profile, channel.clone(), Some((from, to))).await {
                        Ok(axum::Json(value)) => serde_json::from_value(value)
                            .ok()
                            .map(|guide| windowed(guide, from, to)),
                        Err(error)
                            if matches!(error.0, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND) =>
                        {
                            None
                        }
                        Err(_) => Some(unavailable_guide(&channel)),
                    }
                }
            });
            async move {
                let guide = tokio::time::timeout_at(deadline, fetch)
                    .await
                    .unwrap_or_else(|_| Some(unavailable_guide(&channel)));
                (channel, guide)
            }
        }))
        .await;
    let current = guide_sources(&app, &raw_ids, &active)?;
    let mut raw_map: std::collections::HashMap<String, LiveGuide> = raw_guides
        .into_iter()
        .filter(|(id, _)| sources.get(id) == current.get(id))
        .filter_map(|(id, g)| g.map(|guide| (id, guide)))
        .collect();
    let mut merged_map = merged_map;
    let now = util::now_millis().max(0) as u64;
    let ordered: Vec<Value> = ids
        .into_iter()
        .filter_map(|id| {
            if let Some(guide) = merged_map.remove(&id) {
                Some(windowed(guide, from, to))
            } else {
                raw_map.remove(&id)
            }
        })
        .map(|guide| attach_guide_view(serde_json::to_value(guide).unwrap_or(Value::Null), now))
        .collect();
    Ok(axum::Json(json!({"guides": ordered})))
}
fn unavailable_guide(channel: &str) -> LiveGuide {
    LiveGuide {
        channel_id: channel.to_owned(),
        programs: vec![],
        availability: Availability::TemporarilyUnavailable,
        reason: Some("Guide temporarily unavailable".into()),
    }
}
fn guide_sources(
    app: &App,
    channels: &[String],
    active: &[(String, u64)],
) -> Result<HashMap<String, GuideSource>, ApiError> {
    if channels.is_empty() {
        return Ok(HashMap::new());
    }
    let db = app.db.lock().map_err(|_| ApiError::from("Database unavailable"))?;
    let mut query = db.prepare_cached(
        "WITH requested(id) AS (SELECT value FROM json_each(?1)),
              allowed(source) AS (SELECT json_extract(value,'$[0]') FROM json_each(?2))
         SELECT l.id,'iptv:'||l.provider_id,
                json_array(COALESCE(g.generation,0),l.epg_channel_id,m.feed,m.guide_id,m.shift_seconds,m.shared_epg_id,
                    EXISTS(SELECT 1 FROM public_guide_programme_v1 p WHERE p.feed=m.feed AND p.guide_id=m.guide_id))
         FROM requested r CROSS JOIN provider_live l
         JOIN providers p ON p.id=l.provider_id AND p.enabled=1 AND p.enable_live=1
         LEFT JOIN provider_live_generations g ON g.provider_id=l.provider_id
         LEFT JOIN public_guide_match_v2 m ON m.live_id=l.id
         WHERE l.id=r.id AND 'iptv:'||l.provider_id IN (SELECT source FROM allowed)
         UNION ALL
         SELECT c.channel_id,c.source,
                json_array(i.digest,c.epg_id,m.feed,m.guide_id,m.shift_seconds,m.shared_epg_id,
                    EXISTS(SELECT 1 FROM public_guide_programme_v1 p WHERE p.feed=m.feed AND p.guide_id=m.guide_id))
         FROM allowed a CROSS JOIN requested r CROSS JOIN live_source_channel_v1 c
         LEFT JOIN live_source_index_v1 i ON i.source=c.source
         LEFT JOIN public_guide_match_v2 m ON m.live_id=c.channel_id AND m.source=c.source
         WHERE (a.source LIKE 'm3u:%' OR a.source LIKE 'xtream:%')
           AND c.source=a.source AND c.channel_id=r.id",
    ).map_err(db_error)?;
    let rows = query.query_map(params![json!(channels).to_string(), json!(active).to_string()], |r| {
        Ok((r.get(0)?, GuideSource { id: r.get(1)?, revision: r.get(2)? }))
    }).map_err(db_error)?;
    rows.collect::<rusqlite::Result<_>>().map_err(db_error)
}
fn windowed(mut guide: LiveGuide, from: i64, to: i64) -> LiveGuide {
    let (from, to) = (from.max(0) as u64 * 1000, to.max(0) as u64 * 1000);
    let had = !guide.programs.is_empty();
    guide
        .programs
        .retain(|p| p.start_millis < to && p.end_millis > from);
    if had && guide.programs.is_empty() {
        guide.availability = Availability::Unsupported;
        guide.reason = Some("No programme guide for this channel".into());
    }
    guide
}
async fn live_guide(
    app: App,
    lease: ResourceLease,
    profile: i64,
    channel: String,
    window: Option<(i64, i64)>,
) -> ApiResult {
    let (config, connections) = scope(&app, &lease, profile)?;
    if channel.starts_with("lineup:") || channel.starts_with("combined:") {
        return lineup::resolve_merged_guide(
            app,
            lease,
            profile,
            config.scope.revision,
            connections,
            channel,
            window,
        )
        .await;
    }
    let revision = config.scope.revision;
    let connection = connection_for(&app, &lease, profile, revision, &connections, &channel).await?;
    if let Some(account_id) = lease.principal.account_id() {
        let now = util::now();
        let (from, to) = window.unwrap_or((now - 2 * 60 * 60, i64::MAX));
        let pinned = {
            let db = app
                .db
                .lock()
                .map_err(|_| ApiError::from("Database unavailable"))?;
            epg_janitor::resolve_pinned_guide(
                &db, account_id, &channel, &connections, &connection.id.replacen("iptv:", "provider:", 1), from, to,
            )?
        };
        if let Some((guide, _)) = pinned {
            super::configuration::validate_revision(&app, profile, revision)?;
            return Ok(axum::Json(json!(guide)));
        }
    }
    if connection.plugin_id == "m3u" || connection.id.starts_with("xtream:") {
        #[cfg(feature = "live-runtime")]
        return bounded(native::guide(
            app, lease, profile, revision, connection, channel,
        ))
        .await;
        #[cfg(not(feature = "live-runtime"))]
        return Err("Live runtime unavailable".into());
    }
    let result = tokio::time::timeout(
        Duration::from_secs(10),
        async {
            match window {
                Some((from, to)) => app.providers.guide_window(channel.clone(), from, to).await,
                None => app.providers.guide(channel.clone()).await,
            }
        },
    )
    .await;
    super::configuration::validate_revision(&app, profile, revision)?;
    let guide = match result {
        Ok(Ok(value)) => {
            let programs: Vec<LiveProgram> = value["programs"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|p| {
                    Some(LiveProgram {
                        id: p["id"].as_str()?.into(),
                        title: p["title"].as_str()?.into(),
                        description: p["description"].as_str().map(str::to_owned),
                        start_millis: p["start"].as_u64()?.checked_mul(1000)?,
                        end_millis: p["end"].as_u64()?.checked_mul(1000)?,
                        new: p["new"].as_bool().unwrap_or(false),
                    })
                })
                .collect();
            let empty = programs.is_empty();
            let reason = if value["nothing_scheduled"] == true {
                "Nothing scheduled"
            } else {
                "No programme guide for this channel"
            };
            LiveGuide {
                channel_id: channel.clone(),
                programs,
                availability: if empty {
                    Availability::Unsupported
                } else {
                    Availability::Available
                },
                reason: empty.then(|| reason.into()),
            }
        }
        _ => LiveGuide {
            channel_id: channel.clone(),
            programs: vec![],
            availability: Availability::TemporarilyUnavailable,
            reason: Some("Guide temporarily unavailable".into()),
        },
    };
    Ok(axum::Json(json!(guide)))
}
#[cfg(feature = "live-runtime")]
pub(super) fn honest_guide(guide: &mut LiveGuide) {
    if guide.availability == Availability::Available && guide.programs.is_empty() {
        guide.availability = Availability::Unsupported;
        guide.reason = Some("No programme guide for this channel".into());
    }
}
pub(crate) async fn sources(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path((profile, channel)): Path<(i64, String)>,
) -> ApiResult {
    let app = app.with_lease(lease.clone());
    let (config, connections) = scope(&app, &lease, profile)?;
    if channel.starts_with("lineup:") || channel.starts_with("combined:") {
        return lineup::resolve_merged_sources(
            app,
            lease,
            profile,
            config.scope.revision,
            connections,
            channel,
        )
        .await;
    }
    let revision = config.scope.revision;
    let connection = connection_for(&app, &lease, profile, revision, &connections, &channel).await?;
    if connection.plugin_id == "m3u" || connection.id.starts_with("xtream:") {
        #[cfg(feature = "live-runtime")]
        return bounded(native::sources(
            app, lease, profile, revision, connection, channel,
        ))
        .await;
        #[cfg(not(feature = "live-runtime"))]
        return Err("Live runtime unavailable".into());
    }
    let axum::Json(value) = crate::provider::discovery_v2::live_source(
        State(app.clone()),
        Extension(lease.clone()),
        Path(channel.clone()),
    )
    .await
    .map_err(|_| ApiError::from("Live source unavailable"))?;
    super::configuration::validate_revision(&app, profile, revision)?;
    let mut source_card = value["source"].clone();
    if let Some(id) = source_card["id"].as_str() {
        if let Some(entry) = app.streams.lock().unwrap().get_mut(id) {
            entry.profile_revision = Some((profile, revision));
        }
    }
    if let Some(obj) = source_card.as_object_mut() {
        let provider_name = obj
            .get("source_name")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| connection.name.clone());
        obj.insert("provider_id".into(), json!(connection.id));
        obj.insert("source_id".into(), json!(connection.id));
        obj.insert("source_name".into(), json!(provider_name));
        let presentation = obj.entry("presentation").or_insert_with(|| json!({}));
        if let Some(pres) = presentation.as_object_mut() {
            if pres
                .get("provider_name")
                .and_then(Value::as_str)
                .is_none_or(|s| s.trim().is_empty())
            {
                pres.insert("provider_name".into(), json!(provider_name));
            }
            pres.insert("source_id".into(), json!(connection.id));
        }
    }
    remember_sources(
        &app,
        profile,
        revision,
        &channel,
        &connection.id,
        &[source_card.clone()],
    );
    let card = {
        let db = app.db.lock().map_err(|_| ApiError::from("Database unavailable"))?;
        db.query_row("SELECT name FROM provider_live WHERE id=?1", [&channel], |row| {
            Ok(viptv_engine::live::live_card(channel.clone(), row.get(0)?, None, connection.id.clone()))
        }).map_err(db_error)?
    };
    let action = viewing_action(&app, &lease, profile, &card)?;
    Ok(axum::Json(
        json!({"streams":[source_card],"live":true,"action":action}),
    ))
}

pub(super) fn viewing_action(
    app: &App, lease: &ResourceLease, profile: i64, card: &viptv_engine::presentation::Card,
) -> Result<Value, ApiError> {
    let db = app.db.lock().map_err(|_| ApiError::from("Database unavailable"))?;
    app.require_profile(&db, profile)?;
    lease.validate(&db)?;
    kids::require_parent(&db, &lease.principal)?;
    let preferences = super::preferences::read(&db, lease.principal.account_id().ok_or_else(auth::forbidden)?, profile)?;
    let target = viptv_engine::live::live_card(card.identity.id.clone(), card.title.clone(), None, card.provider_id.clone());
    Ok(json!({"card":target,"label":"Watch live","resume":false,"source_selection":preferences.preferences.source_selection}))
}

pub(super) fn remember_sources(
    app: &App,
    profile: i64,
    revision: u64,
    channel: &str,
    connection: &str,
    cards: &[Value],
) {
    let job = Arc::new(Job {metadata_proof:None,
        source_slots: std::sync::atomic::AtomicUsize::new(cards.len()),
        cancelled: std::sync::atomic::AtomicBool::new(false),
        configuration_revision: Some((profile, revision)),
        media_id: Some(channel.into()),
        exact_vod: None,
        kind: "live".into(),
        created: Instant::now(),
        state: Mutex::new(JobState {
            events: vec![json!({"seq":1,"source":connection,"streams":cards})],
            pending: 0,
        }),
        notify: Notify::new(),
    });
    app.prune();
    let mut jobs = app.jobs.lock().unwrap();
    if jobs.len() >= 256 {
        if let Some(oldest) = jobs
            .iter()
            .filter(|(_, job)| job.state.lock().unwrap().pending == 0)
            .min_by_key(|(_, job)| job.created)
            .map(|(id, _)| id.clone())
        {
            jobs.remove(&oldest);
        } else {
            return;
        }
    }
    jobs.insert(Uuid::new_v4().to_string(), job);
}

#[cfg(feature = "live-runtime")]
async fn bounded(future: impl std::future::Future<Output = ApiResult>) -> ApiResult {
    tokio::time::timeout(Duration::from_secs(10), future)
        .await
        .map_err(|_| {
            ApiError(
                StatusCode::GATEWAY_TIMEOUT,
                "Live data temporarily unavailable".into(),
            )
        })?
}

#[cfg(test)]
#[path = "live/organize_tests.rs"]
mod organize_tests;

#[cfg(all(test, feature = "live-runtime"))]
#[path = "live/xtream_profile_tests.rs"]
mod xtream_profile_tests;

pub(crate) fn available_xtream(db: &Connection, lease: &ResourceLease, id: i64) -> bool {
    #[cfg(feature = "live-runtime")]
    return xtream_configuration::available(db, lease, id);
    #[cfg(not(feature = "live-runtime"))]
    {
        let _ = (db, lease, id);
        false
    }
}

#[cfg(all(test, feature = "live-runtime"))]
#[path = "live/xtream_projection_tests.rs"]
mod xtream_projection_tests;

#[cfg(all(test, feature = "live-runtime"))]
#[path = "live/xtream_authority_tests.rs"]
mod xtream_authority_tests;
