use super::*;
use crate::engine_v3::live::{
    categories::{self, CategoryRule, LiveViewSettings},
    epg_janitor,
    health::{self, StreamHealthRecord},
    lineup_presets::{self, LoadedPreset, PresetSummary},
    matcher::{self, MatcherIndex, QualityRank, Sensitivity, StreamCandidate},
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub(crate) fn init(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS live_custom_categories(
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            account_id INTEGER NOT NULL,
            name TEXT NOT NULL,
            sort_order INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE IF NOT EXISTS live_lineup_channels(
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            account_id INTEGER NOT NULL,
            lineup_id TEXT NOT NULL,
            category_name TEXT NOT NULL,
            channel_name TEXT NOT NULL,
            channel_number INTEGER NOT NULL,
            logo_url TEXT,
            epg_id TEXT,
            pinned_epg_id TEXT,
            sort_order INTEGER NOT NULL DEFAULT 0
        );
        CREATE INDEX IF NOT EXISTS live_lineup_channels_account
            ON live_lineup_channels(account_id, lineup_id, sort_order, channel_number);
        CREATE TABLE IF NOT EXISTS live_lineup_channel_streams(
            channel_id INTEGER NOT NULL REFERENCES live_lineup_channels(id) ON DELETE CASCADE,
            source_id TEXT NOT NULL,
            raw_channel_id TEXT NOT NULL,
            stream_name TEXT NOT NULL,
            match_method TEXT NOT NULL,
            match_score INTEGER NOT NULL,
            quality_rank INTEGER NOT NULL,
            priority INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY(channel_id, source_id, raw_channel_id)
        );
        CREATE TRIGGER IF NOT EXISTS invalidate_changed_lineup_guide
        AFTER UPDATE OF account_id,channel_name,epg_id ON live_lineup_channels
        WHEN OLD.account_id<>NEW.account_id OR OLD.channel_name<>NEW.channel_name OR OLD.epg_id IS NOT NEW.epg_id
        BEGIN
            DELETE FROM public_guide_match_v2 WHERE live_id='lineup:'||OLD.id AND source='epg_janitor';
        END;",
    )
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct LiveChannelEnrichment {
    pub source_count: u32,
    pub health: Option<String>,
    pub quality_label: Option<String>,
    pub epg_source: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct LivePageMeta {
    pub mode: String,
    pub lineup_id: Option<String>,
    pub hidden_group_count: u32,
    pub adult_filtered: bool,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct CustomCategorySummary {
    pub id: i64,
    pub name: String,
    pub sort_order: i32,
    pub channel_count: u64,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct LineupsResponse {
    pub presets: Vec<PresetSummary>,
    pub custom_categories: Vec<CustomCategorySummary>,
    pub gap_review: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LineupMatchRequest {
    pub lineup_id: String,
    #[serde(default)]
    pub sensitivity: Option<String>,
    #[serde(default)]
    pub preserve_existing: bool,
    #[serde(default)]
    pub source_ids: Option<Vec<String>>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct LineupCategoryMatchStats {
    pub name: String,
    pub matched: usize,
    pub total: usize,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct LineupSampleStream {
    pub source_id: String,
    pub stream_name: String,
    pub method: String,
    pub score: i32,
    pub quality: String,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct LineupSampleChannel {
    pub channel_number: u32,
    pub channel_name: String,
    pub category_name: String,
    pub streams: Vec<LineupSampleStream>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct LineupMatchResponse {
    pub lineup_id: String,
    pub matched_channels: usize,
    pub total_lineup_channels: usize,
    pub matched_streams: usize,
    pub categories: Vec<LineupCategoryMatchStats>,
    pub samples: Vec<LineupSampleChannel>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateCustomCategoryRequest {
    pub name: String,
    #[serde(default)]
    pub sort_order: i32,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PatchCustomCategoryRequest {
    pub name: Option<String>,
    pub sort_order: Option<i32>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CustomCategoryChannelInput {
    pub source_id: String,
    pub raw_channel_id: String,
    #[serde(default)]
    pub channel_name: Option<String>,
    #[serde(default)]
    pub channel_number: Option<u32>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SetCustomCategoryChannelsRequest {
    pub channels: Vec<CustomCategoryChannelInput>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BackingStream {
    pub source_id: String,
    pub raw_channel_id: String,
    pub stream_name: String,
    pub match_method: String,
    pub match_score: i32,
    pub quality_rank: i32,
    pub priority: i32,
}

pub(crate) fn rank_backing_streams(
    streams: &mut [BackingStream],
    health_map: &HashMap<(String, String), StreamHealthRecord>,
) {
    streams.sort_by(|a, b| {
        let ha = health_map.get(&(a.source_id.clone(), a.raw_channel_id.clone()));
        let hb = health_map.get(&(b.source_id.clone(), b.raw_channel_id.clone()));
        let health_a = health::health_sort_rank(ha.map(|r| r.status.as_str()));
        let health_b = health::health_sort_rank(hb.map(|r| r.status.as_str()));
        let qual_a = health::effective_quality_rank(a.quality_rank, ha);
        let qual_b = health::effective_quality_rank(b.quality_rank, hb);
        health_b
            .cmp(&health_a)
            .then_with(|| qual_b.cmp(&qual_a))
            .then_with(|| b.priority.cmp(&a.priority))
            .then_with(|| b.match_score.cmp(&a.match_score))
            .then_with(|| a.source_id.cmp(&b.source_id))
            .then_with(|| a.raw_channel_id.cmp(&b.raw_channel_id))
    });
}

pub(crate) fn channel_enrichment(
    streams: &[BackingStream],
    health_map: &HashMap<(String, String), StreamHealthRecord>,
    epg_source: Option<&str>,
) -> LiveChannelEnrichment {
    let mut ranked = streams.to_vec();
    rank_backing_streams(&mut ranked, health_map);
    let best = ranked.first();
    let best_health = best.and_then(|s| health_map.get(&(s.source_id.clone(), s.raw_channel_id.clone())));
    let quality_label = best.and_then(|s| {
        let q = health::effective_quality_rank(s.quality_rank, best_health);
        QualityRank::from_i32(q).label_opt().map(str::to_owned)
    });
    let health = if ranked.is_empty() {
        None
    } else if ranked.iter().any(|s| {
        health_map
            .get(&(s.source_id.clone(), s.raw_channel_id.clone()))
            .is_some_and(|h| h.status == "alive")
    }) {
        Some("alive".into())
    } else if ranked.iter().all(|s| {
        health_map
            .get(&(s.source_id.clone(), s.raw_channel_id.clone()))
            .is_some_and(|h| h.status == "dead")
    }) {
        Some("dead".into())
    } else if ranked.iter().any(|s| {
        health_map
            .get(&(s.source_id.clone(), s.raw_channel_id.clone()))
            .is_some_and(|h| h.status == "skipped")
    }) {
        Some("skipped".into())
    } else {
        None
    };
    LiveChannelEnrichment {
        source_count: streams.len() as u32,
        health,
        quality_label,
        epg_source: epg_source.map(str::to_owned),
    }
}

pub(crate) fn page_meta(
    settings: &LiveViewSettings,
    hidden_group_count: u32,
    adult_filtered: bool,
) -> LivePageMeta {
    LivePageMeta {
        mode: settings.mode.clone(),
        lineup_id: settings.active_lineup_id.clone(),
        hidden_group_count,
        adult_filtered,
    }
}

pub(crate) fn attach_page_enrichment(
    page: ApiResult,
    enrichment: &HashMap<String, LiveChannelEnrichment>,
    meta: LivePageMeta,
) -> ApiResult {
    let Ok(axum::Json(mut value)) = page else {
        return page;
    };
    if let Some(rows) = value.get_mut("channels").and_then(Value::as_array_mut) {
        for row in rows {
            let Some(id) = row.get("id").and_then(Value::as_str) else {
                continue;
            };
            let Some(entry) = enrichment.get(id) else {
                continue;
            };
            row["source_count"] = json!(entry.source_count);
            if let Some(value) = entry.health.as_deref() {
                row["health"] = json!(value);
            }
            if let Some(value) = entry.quality_label.as_deref() {
                row["quality_label"] = json!(value);
            }
            if let Some(value) = entry.epg_source.as_deref() {
                row["epg_source"] = json!(value);
            }
        }
    }
    value["mode"] = json!(meta.mode);
    if let Some(lineup_id) = meta.lineup_id.as_deref() {
        value["lineup_id"] = json!(lineup_id);
    }
    value["hidden_group_count"] = json!(meta.hidden_group_count);
    value["adult_filtered"] = json!(meta.adult_filtered);
    Ok(axum::Json(value))
}

pub(crate) fn list_custom_categories(
    db: &Connection,
    account_id: i64,
) -> Result<Vec<CustomCategorySummary>, ApiError> {
    let mut stmt = db
        .prepare(
            "SELECT c.id, c.name, c.sort_order,
                    (SELECT COUNT(*) FROM live_lineup_channels l
                     WHERE l.account_id=c.account_id AND l.lineup_id='custom:'||c.id)
             FROM live_custom_categories c
             WHERE c.account_id=?1
             ORDER BY c.sort_order, c.id",
        )
        .map_err(db_error)?;
    let rows = stmt
        .query_map([account_id], |r| {
            Ok(CustomCategorySummary {
                id: r.get(0)?,
                name: r.get(1)?,
                sort_order: r.get(2)?,
                channel_count: r.get(3)?,
            })
        })
        .map_err(db_error)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(db_error)?;
    Ok(rows)
}

pub(crate) fn list_lineups(
    db: &Connection,
    account_id: i64,
    gap_review: bool,
) -> Result<LineupsResponse, ApiError> {
    let presets = lineup_presets::all_presets()
        .iter()
        .map(LoadedPreset::summary)
        .collect();
    let custom_categories = list_custom_categories(db, account_id)?;
    Ok(LineupsResponse {
        presets,
        custom_categories,
        gap_review,
    })
}

fn validate_category_name(name: &str) -> Result<String, ApiError> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.len() > 120 || trimmed.chars().any(char::is_control) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Custom category name must be 1 to 120 characters".into(),
        ));
    }
    Ok(trimmed.to_owned())
}

pub(crate) fn create_custom_category(
    db: &Connection,
    account_id: i64,
    req: CreateCustomCategoryRequest,
) -> Result<CustomCategorySummary, ApiError> {
    let name = validate_category_name(&req.name)?;
    db.execute(
        "INSERT INTO live_custom_categories(account_id, name, sort_order) VALUES(?1, ?2, ?3)",
        params![account_id, name, req.sort_order],
    )
    .map_err(db_error)?;
    let id = db.last_insert_rowid();
    Ok(CustomCategorySummary {
        id,
        name,
        sort_order: req.sort_order,
        channel_count: 0,
    })
}

pub(crate) fn update_custom_category(
    db: &mut Connection,
    account_id: i64,
    id: i64,
    req: PatchCustomCategoryRequest,
) -> Result<CustomCategorySummary, ApiError> {
    if req.name.is_none() && req.sort_order.is_none() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Provide name or sort_order to update".into(),
        ));
    }
    let validated_name = req.name.as_deref().map(validate_category_name).transpose()?;
    let tx = db.transaction().map_err(db_error)?;
    let existing: Option<(String, i32)> = tx
        .query_row(
            "SELECT name, sort_order FROM live_custom_categories WHERE id=?1 AND account_id=?2",
            params![id, account_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(db_error)?;
    let Some((old_name, old_sort)) = existing else {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            "Custom category not found".into(),
        ));
    };
    let next_name = validated_name.unwrap_or(old_name);
    let next_sort = req.sort_order.unwrap_or(old_sort);
    tx.execute(
        "UPDATE live_custom_categories SET name=?3, sort_order=?4 WHERE id=?1 AND account_id=?2",
        params![id, account_id, next_name, next_sort],
    )
    .map_err(db_error)?;
    tx.execute(
        "UPDATE live_lineup_channels SET category_name=?3 WHERE account_id=?1 AND lineup_id=?2",
        params![account_id, format!("custom:{id}"), next_name],
    )
    .map_err(db_error)?;
    let channel_count: u64 = tx
        .query_row(
            "SELECT COUNT(*) FROM live_lineup_channels WHERE account_id=?1 AND lineup_id=?2",
            params![account_id, format!("custom:{id}")],
            |r| r.get(0),
        )
        .map_err(db_error)?;
    tx.commit().map_err(db_error)?;
    Ok(CustomCategorySummary {
        id,
        name: next_name,
        sort_order: next_sort,
        channel_count,
    })
}

pub(crate) fn delete_custom_category(
    db: &mut Connection,
    account_id: i64,
    id: i64,
) -> Result<(), ApiError> {
    let tx = db.transaction().map_err(db_error)?;
    let changed = tx
        .execute(
            "DELETE FROM live_custom_categories WHERE id=?1 AND account_id=?2",
            params![id, account_id],
        )
        .map_err(db_error)?;
    if changed == 0 {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            "Custom category not found".into(),
        ));
    }
    tx.execute(
        "DELETE FROM live_lineup_channels WHERE account_id=?1 AND lineup_id=?2",
        params![account_id, format!("custom:{id}")],
    )
    .map_err(db_error)?;
    tx.commit().map_err(db_error)?;
    Ok(())
}

pub(crate) fn set_custom_category_channels(
    db: &mut Connection,
    live_cache: &HashMap<String, Cache>,
    account_id: i64,
    id: i64,
    req: SetCustomCategoryChannelsRequest,
) -> Result<Value, ApiError> {
    if req.channels.len() > 2000 {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Too many channels in custom category".into(),
        ));
    }
    let tx = db.transaction().map_err(db_error)?;
    let existing: Option<(String, i32)> = tx
        .query_row(
            "SELECT name, sort_order FROM live_custom_categories WHERE id=?1 AND account_id=?2",
            params![id, account_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(db_error)?;
    let Some((cat_name, sort_order)) = existing else {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            "Custom category not found".into(),
        ));
    };

    let lineup_id = format!("custom:{id}");
    tx.execute(
        "DELETE FROM live_lineup_channels WHERE account_id=?1 AND lineup_id=?2",
        params![account_id, lineup_id],
    )
    .map_err(db_error)?;

    let mut saved = Vec::new();
    for (idx, item) in req.channels.into_iter().enumerate() {
        let resolved = lookup_raw_channel(&tx, live_cache, account_id, &item.source_id, &item.raw_channel_id)?;
        let Some((stream_name, logo_url, epg_id)) = resolved else {
            return Err(ApiError(
                StatusCode::NOT_FOUND,
                "Live channel unavailable in this account".into(),
            ));
        };
        let channel_name = item
            .channel_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control))
            .unwrap_or(&stream_name)
            .to_owned();
        let channel_number = item.channel_number.unwrap_or((idx as u32) + 1);
        let quality_rank = matcher::extract_quality(&stream_name).as_i32();

        tx.execute(
            "INSERT INTO live_lineup_channels(
                account_id, lineup_id, category_name, channel_name, channel_number,
                logo_url, epg_id, pinned_epg_id, sort_order
             ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, ?8)",
            params![
                account_id,
                lineup_id,
                cat_name,
                channel_name,
                channel_number,
                logo_url,
                epg_id,
                idx as i32,
            ],
        )
        .map_err(db_error)?;
        let row_id = tx.last_insert_rowid();
        tx.execute(
            "INSERT OR REPLACE INTO live_lineup_channel_streams(
                channel_id, source_id, raw_channel_id, stream_name,
                match_method, match_score, quality_rank, priority
             ) VALUES(?1, ?2, ?3, ?4, 'manual', 100, ?5, 10)",
            params![
                row_id,
                item.source_id,
                item.raw_channel_id,
                stream_name,
                quality_rank,
            ],
        )
        .map_err(db_error)?;
        saved.push(json!({
            "id": format!("lineup:{row_id}"),
            "channel_name": channel_name,
            "channel_number": channel_number,
            "source_id": item.source_id,
            "raw_channel_id": item.raw_channel_id,
        }));
    }
    tx.commit().map_err(db_error)?;

    Ok(json!({
        "id": id,
        "name": cat_name,
        "sort_order": sort_order,
        "channel_count": saved.len(),
        "channels": saved,
    }))
}

fn lookup_raw_channel(
    db: &Connection,
    live_cache: &HashMap<String, Cache>,
    account_id: i64,
    source_id: &str,
    raw_channel_id: &str,
) -> Result<Option<(String, Option<String>, Option<String>)>, ApiError> {
    if let Some(pid_str) = source_id.strip_prefix("iptv:") {
        let Ok(pid) = pid_str.parse::<i64>() else {
            return Ok(None);
        };
        let row = db
            .query_row(
                "SELECT l.name, l.logo, l.epg_channel_id
                 FROM provider_live l
                 JOIN providers p ON p.id=l.provider_id
                 JOIN provider_ownership o ON o.provider_id=p.id
                 WHERE l.provider_id=?1 AND l.id=?2 AND o.account_id=?3 AND p.enabled=1 AND p.enable_live=1 AND (p.filter_adult=0 OR l.is_adult=0)",
                params![pid, raw_channel_id, account_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(db_error)?;
        return Ok(row);
    }

    let owned = if let Some(mid) = source_id
        .strip_prefix("m3u:")
        .and_then(|s| s.parse::<i64>().ok())
    {
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM engine_m3u_connections WHERE id=?1 AND account_id=?2 AND enabled=1)",
            params![mid, account_id],
            |r| r.get::<_, bool>(0),
        )
        .map_err(db_error)?
    } else if let Some(xid) = source_id
        .strip_prefix("xtream:")
        .and_then(|s| s.parse::<i64>().ok())
    {
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM engine_xtream_connections WHERE id=?1 AND account_id=?2 AND enabled=1)",
            params![xid, account_id],
            |r| r.get::<_, bool>(0),
        )
        .map_err(db_error)?
    } else {
        false
    };
    if !owned {
        return Ok(None);
    }
    if let Some(cache) = live_cache.get(source_id) {
        if let Some(found) = cache
            .channels
            .iter()
            .find(|c| c.channel.id == raw_channel_id)
        {
            return Ok(Some((
                found.channel.card.title.clone(),
                found.channel.card.poster.clone(),
                found.epg_id.clone(),
            )));
        }
    }
    let row = db
        .query_row(
            "SELECT name, NULL, epg_id FROM live_source_channel_v1 WHERE source=?1 AND channel_id=?2",
            params![source_id, raw_channel_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(db_error)?;
    Ok(row)
}

fn collect_stream_candidates(
    db: &Connection,
    live_cache: &HashMap<String, Cache>,
    account_id: i64,
    source_filter: Option<&[String]>,
    rules: &HashMap<(String, String), CategoryRule>,
) -> Result<Vec<StreamCandidate>, ApiError> {
    let allowed: Option<HashSet<&str>> = source_filter
        .filter(|v| !v.is_empty())
        .map(|v| v.iter().map(String::as_str).collect());

    let mut out = Vec::new();
    let mut stmt = db
        .prepare(
            "SELECT l.provider_id, l.id, l.name, l.category_id, l.category, l.logo, l.epg_channel_id
             FROM provider_live l
             JOIN providers p ON p.id=l.provider_id
             JOIN provider_ownership o ON o.provider_id=p.id
             WHERE o.account_id=?1 AND p.enabled=1 AND p.enable_live=1 AND (p.filter_adult=0 OR l.is_adult=0)
             ORDER BY l.provider_id, l.ordinal, l.id",
        )
        .map_err(db_error)?;
    let rows = stmt
        .query_map([account_id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, Option<String>>(6)?,
            ))
        })
        .map_err(db_error)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(db_error)?;

    for (provider_id, raw_id, name, cat_id, cat_name, logo, epg) in rows {
        let source_id = format!("iptv:{provider_id}");
        if let Some(ref set) = allowed {
            if !set.contains(source_id.as_str()) {
                continue;
            }
        }
        if let Some(ref cid) = cat_id {
            if rules
                .get(&(source_id.clone(), cid.clone()))
                .is_some_and(|r| r.hidden)
            {
                continue;
            }
        }
        out.push(StreamCandidate {
            source_id,
            raw_channel_id: raw_id,
            name,
            category_name: cat_name,
            logo_url: logo,
            epg_id: epg.filter(|e| !e.trim().is_empty()),
        });
    }

    for (table, prefix) in [
        ("engine_m3u_connections", "m3u"),
        ("engine_xtream_connections", "xtream"),
    ] {
        let mut p_stmt = db
            .prepare(&format!(
                "SELECT id FROM {table} WHERE account_id=?1 AND enabled=1 ORDER BY id"
            ))
            .map_err(db_error)?;
        let ids = p_stmt
            .query_map([account_id], |r| r.get::<_, i64>(0))
            .map_err(db_error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db_error)?;
        for id in ids {
            let source_id = format!("{prefix}:{id}");
            if let Some(ref set) = allowed {
                if !set.contains(source_id.as_str()) {
                    continue;
                }
            }
            if let Some(cache) = live_cache.get(&source_id) {
                for ch in &cache.channels {
                    if let Some(ref gid) = ch.channel.group_id {
                        if rules
                            .get(&(source_id.clone(), gid.clone()))
                            .is_some_and(|r| r.hidden)
                        {
                            continue;
                        }
                    }
                    out.push(StreamCandidate {
                        source_id: source_id.clone(),
                        raw_channel_id: ch.channel.id.clone(),
                        name: ch.channel.card.title.clone(),
                        category_name: ch.channel.group_name.clone(),
                        logo_url: ch.channel.card.poster.clone(),
                        epg_id: ch.epg_id.clone().filter(|e| !e.trim().is_empty()),
                    });
                }
            } else {
                let mut c_stmt = db
                    .prepare(
                        "SELECT channel_id, name, epg_id, group_name
                         FROM live_source_channel_v1 WHERE source=?1",
                    )
                    .map_err(db_error)?;
                let indexed = c_stmt
                    .query_map([&source_id], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, Option<String>>(2)?,
                            r.get::<_, Option<String>>(3)?,
                        ))
                    })
                    .map_err(db_error)?
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(db_error)?;
                for (cid, name, epg, group_name) in indexed {
                    if let Some(ref g) = group_name {
                        if rules
                            .get(&(source_id.clone(), g.clone()))
                            .is_some_and(|r| r.hidden)
                        {
                            continue;
                        }
                    }
                    out.push(StreamCandidate {
                        source_id: source_id.clone(),
                        raw_channel_id: cid,
                        name,
                        category_name: group_name,
                        logo_url: None,
                        epg_id: epg.filter(|e| !e.trim().is_empty()),
                    });
                }
            }
        }
    }

    Ok(out)
}

struct PlannedChannel {
    category_name: String,
    channel_name: String,
    channel_number: u32,
    logo_url: Option<String>,
    epg_id: Option<String>,
    streams: Vec<BackingStream>,
}

struct LineupPlan {
    preset: &'static LoadedPreset,
    response: LineupMatchResponse,
    channels: Vec<PlannedChannel>,
}

fn build_lineup_plan(
    db: &Connection,
    live_cache: &HashMap<String, Cache>,
    account_id: i64,
    req: &LineupMatchRequest,
) -> Result<LineupPlan, ApiError> {
    let preset = lineup_presets::find_preset(&req.lineup_id).ok_or_else(|| {
        ApiError(StatusCode::NOT_FOUND, "Lineup preset not found".into())
    })?;
    let sensitivity = Sensitivity::parse(req.sensitivity.as_deref()).map_err(|_| {
        ApiError(
            StatusCode::BAD_REQUEST,
            "Sensitivity must be exact, strict, balanced, or relaxed".into(),
        )
    })?;
    let rules = categories::load_rules(db, account_id)?;
    let candidates = collect_stream_candidates(
        db,
        live_cache,
        account_id,
        req.source_ids.as_deref(),
        &rules,
    )?;
    let health_keys: Vec<(String, String)> = candidates
        .iter()
        .map(|c| (c.source_id.clone(), c.raw_channel_id.clone()))
        .collect();
    let health_map = health::load_health_map(db, &health_keys)?;
    let index = MatcherIndex::build(&candidates);

    let mut matched_channels = 0usize;
    let mut matched_streams = 0usize;
    let mut cat_stats = Vec::with_capacity(preset.categories.len());
    let mut samples = Vec::new();
    let mut planned = Vec::new();

    for category in &preset.categories {
        let mut cat_matched = 0usize;
        for ch in &category.channels {
            let matches = index.match_channel(
                &ch.name,
                Some(ch.number),
                &ch.aliases,
                Some(&preset.country),
                sensitivity,
            );
            if matches.is_empty() {
                continue;
            }
            let mut seen_streams = HashSet::new();
            let mut backing: Vec<BackingStream> = Vec::new();
            for m in matches {
                let cand = &candidates[m.candidate_index];
                if !seen_streams.insert((cand.source_id.clone(), cand.raw_channel_id.clone())) {
                    continue;
                }
                backing.push(BackingStream {
                    source_id: cand.source_id.clone(),
                    raw_channel_id: cand.raw_channel_id.clone(),
                    stream_name: cand.name.clone(),
                    match_method: m.method.into(),
                    match_score: m.score,
                    quality_rank: m.quality_rank.as_i32(),
                    priority: 0,
                });
            }
            if backing.is_empty() {
                continue;
            }
            rank_backing_streams(&mut backing, &health_map);
            let total_s = backing.len() as i32;
            for (idx, stream) in backing.iter_mut().enumerate() {
                stream.priority = (total_s - idx as i32).max(0);
            }

            let mut logo_url = None;
            let mut epg_id = None;
            for s in &backing {
                if let Some(cand) = candidates
                    .iter()
                    .find(|c| c.source_id == s.source_id && c.raw_channel_id == s.raw_channel_id)
                {
                    if logo_url.is_none() {
                        logo_url = cand.logo_url.clone();
                    }
                    if epg_id.is_none() {
                        epg_id = cand.epg_id.clone();
                    }
                    if logo_url.is_some() && epg_id.is_some() {
                        break;
                    }
                }
            }

            matched_channels += 1;
            cat_matched += 1;
            matched_streams += backing.len();

            if samples.len() < 100 {
                let sample_streams = backing
                    .iter()
                    .take(8)
                    .map(|s| {
                        let rec = health_map.get(&(s.source_id.clone(), s.raw_channel_id.clone()));
                        let eff_q = health::effective_quality_rank(s.quality_rank, rec);
                        LineupSampleStream {
                            source_id: s.source_id.clone(),
                            stream_name: s.stream_name.clone(),
                            method: s.match_method.clone(),
                            score: s.match_score,
                            quality: QualityRank::from_i32(eff_q).label().into(),
                        }
                    })
                    .collect();
                samples.push(LineupSampleChannel {
                    channel_number: ch.number,
                    channel_name: ch.name.clone(),
                    category_name: category.name.clone(),
                    streams: sample_streams,
                });
            }

            planned.push(PlannedChannel {
                category_name: category.name.clone(),
                channel_name: ch.name.clone(),
                channel_number: ch.number,
                logo_url,
                epg_id,
                streams: backing,
            });
        }
        cat_stats.push(LineupCategoryMatchStats {
            name: category.name.clone(),
            matched: cat_matched,
            total: category.channels.len(),
        });
    }

    Ok(LineupPlan {
        preset,
        response: LineupMatchResponse {
            lineup_id: preset.id.into(),
            matched_channels,
            total_lineup_channels: preset.channel_count,
            matched_streams,
            categories: cat_stats,
            samples,
        },
        channels: planned,
    })
}

pub(crate) fn preview_lineup(
    db: &Connection,
    live_cache: &HashMap<String, Cache>,
    account_id: i64,
    req: &LineupMatchRequest,
) -> Result<LineupMatchResponse, ApiError> {
    let plan = build_lineup_plan(db, live_cache, account_id, req)?;
    Ok(plan.response)
}

pub(crate) fn apply_lineup(
    db: &mut Connection,
    live_cache: &HashMap<String, Cache>,
    account_id: i64,
    req: &LineupMatchRequest,
) -> Result<LineupMatchResponse, ApiError> {
    let plan = build_lineup_plan(db, live_cache, account_id, req)?;
    let lineup_id = plan.preset.id;

    let tx = db.transaction().map_err(db_error)?;
    let mut existing_by_key: HashMap<(String, String), i64> = HashMap::new();
    if req.preserve_existing {
        let mut stmt = tx
            .prepare(
                "SELECT id, category_name, channel_name
                 FROM live_lineup_channels
                 WHERE account_id=?1 AND lineup_id=?2",
            )
            .map_err(db_error)?;
        for row in stmt
            .query_map(params![account_id, lineup_id], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .map_err(db_error)?
        {
            let (id, cat, name) = row.map_err(db_error)?;
            existing_by_key.insert((cat, name), id);
        }
    } else {
        tx.execute(
            "DELETE FROM live_lineup_channels WHERE account_id=?1 AND lineup_id=?2",
            params![account_id, lineup_id],
        )
        .map_err(db_error)?;
    }

    for (sort_order, ch) in plan.channels.iter().enumerate() {
        let channel_id = if let Some(&existing_id) =
            existing_by_key.get(&(ch.category_name.clone(), ch.channel_name.clone()))
        {
            tx.execute(
                "UPDATE live_lineup_channels
                 SET channel_number=?2,
                     logo_url=COALESCE(?3, logo_url),
                     epg_id=COALESCE(?4, epg_id),
                     sort_order=?5
                 WHERE id=?1",
                params![
                    existing_id,
                    ch.channel_number,
                    ch.logo_url,
                    ch.epg_id,
                    sort_order as i32,
                ],
            )
            .map_err(db_error)?;
            existing_id
        } else {
            tx.execute(
                "INSERT INTO live_lineup_channels(
                    account_id, lineup_id, category_name, channel_name, channel_number,
                    logo_url, epg_id, pinned_epg_id, sort_order
                 ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, ?8)",
                params![
                    account_id,
                    lineup_id,
                    ch.category_name,
                    ch.channel_name,
                    ch.channel_number,
                    ch.logo_url,
                    ch.epg_id,
                    sort_order as i32,
                ],
            )
            .map_err(db_error)?;
            tx.last_insert_rowid()
        };

        let mut stream_stmt = tx
            .prepare(
                "INSERT OR REPLACE INTO live_lineup_channel_streams(
                    channel_id, source_id, raw_channel_id, stream_name,
                    match_method, match_score, quality_rank, priority
                 ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )
            .map_err(db_error)?;
        tx.execute(
            "DELETE FROM live_lineup_channel_streams WHERE channel_id=?1",
            params![channel_id],
        )
        .map_err(db_error)?;
        for s in &ch.streams {
            stream_stmt
                .execute(params![
                    channel_id,
                    s.source_id,
                    s.raw_channel_id,
                    s.stream_name,
                    s.match_method,
                    s.match_score,
                    s.quality_rank,
                    s.priority,
                ])
                .map_err(db_error)?;
        }
    }

    categories::update_settings(
        &tx,
        account_id,
        categories::UpdateSettings {
            mode: Some("lineup".into()),
            active_lineup_id: Some(Some(lineup_id.into())),
            combine_sources: None,
            auto_epg_heal: None,
        },
    )?;

    tx.commit().map_err(db_error)?;
    Ok(plan.response)
}

pub(crate) fn live_group(id: impl Into<String>, label: impl Into<String>) -> LiveGroup {
    LiveGroup {
        id: id.into(),
        label: label.into(),
        hidden: None,
        is_adult: None,
        connection_id: None,
        channel_count: None,
    }
}

pub(crate) fn channel_entry(
    id: String,
    connection_id: String,
    title: String,
    logo: Option<String>,
    group_id: Option<String>,
    group_name: Option<String>,
    group_ids: Vec<String>,
    number: u32,
) -> LiveChannel {
    LiveChannel {
        card: live_card(
            id.clone(),
            title,
            artwork(logo.as_deref()),
            connection_id.clone(),
        ),
        id,
        connection_id,
        group_id,
        group_name,
        group_ids,
        number,
        display_name: None,
        source_count: None,
        health: None,
        quality_label: None,
        epg_source: None,
    }
}

#[derive(Clone, Debug)]
pub(crate) struct CombinedChannelEntry {
    pub id: String,
    pub display_title: String,
    pub group_id: Option<String>,
    pub group_name: Option<String>,
    pub logo_url: Option<String>,
    pub epg_id: Option<String>,
    pub primary_source_id: String,
    pub number: u32,
    pub streams: Vec<BackingStream>,
}

fn combined_channel_id(dedup_key: &str, country: Option<&str>) -> String {
    let mut hasher = Sha256::new();
    hasher.update(dedup_key.as_bytes());
    hasher.update([0]);
    if let Some(cc) = country {
        hasher.update(cc.as_bytes());
    }
    let digest = hasher.finalize();
    let hex = format!(
        "{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7]
    );
    format!("combined:{hex}")
}

pub(crate) fn build_combined_directory(
    db: &Connection,
    live_cache: &HashMap<String, Cache>,
    account_id: i64,
    connections: &[IntegrationConnection],
    rules: &HashMap<(String, String), CategoryRule>,
) -> Result<(Vec<LiveGroup>, Vec<CombinedChannelEntry>), ApiError> {
    let mut group_order: Vec<(String, String, i32, usize)> = Vec::new();
    let mut seen_groups: HashSet<String> = HashSet::new();
    let mut merged_index: HashMap<String, usize> = HashMap::new();
    let mut entries: Vec<CombinedChannelEntry> = Vec::new();

    for (conn_idx, conn) in connections.iter().enumerate() {
        let source_id = conn.id.clone();
        let raw_items: Vec<(String, String, Option<String>, Option<String>, Option<String>, Option<String>)> =
            if let Some(pid) = source_id
                .strip_prefix("iptv:")
                .and_then(|s| s.parse::<i64>().ok())
            {
                let mut stmt = db
                    .prepare(
                        "SELECT id, name, logo, category_id, category, epg_channel_id
                         FROM provider_live
                         WHERE provider_id=?1
                         ORDER BY ordinal, id",
                    )
                    .map_err(db_error)?;
                let rows = stmt
                    .query_map([pid], |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                        ))
                    })
                    .map_err(db_error)?
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(db_error)?;
                rows
            } else if let Some(cache) = live_cache.get(&source_id) {
                cache
                    .channels
                    .iter()
                    .map(|c| {
                        (
                            c.channel.id.clone(),
                            c.channel.card.title.clone(),
                            c.channel.card.poster.clone(),
                            c.channel.group_id.clone(),
                            c.channel.group_name.clone(),
                            c.epg_id.clone(),
                        )
                    })
                    .collect()
            } else {
                Vec::new()
            };

        for (raw_id, name, logo, cat_id, cat_name, epg) in raw_items {
            let rule = cat_id
                .as_ref()
                .and_then(|cid| rules.get(&(source_id.clone(), cid.clone())));
            if rule.is_some_and(|r| r.hidden) {
                continue;
            }
            let effective_group_label = rule
                .and_then(|r| r.custom_name.clone())
                .or_else(|| cat_name.clone())
                .or_else(|| cat_id.clone());
            let effective_group_id = effective_group_label
                .as_deref()
                .map(|label| label.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty());

            if let (Some(ref gid), Some(ref label)) = (&effective_group_id, &effective_group_label) {
                if seen_groups.insert(gid.clone()) {
                    let sort = rule.and_then(|r| r.sort_order).unwrap_or(i32::MAX);
                    group_order.push((gid.clone(), label.clone(), sort, conn_idx * 10_000 + group_order.len()));
                }
            }

            let dedup = matcher::normalize_for_dedup(&name);
            let dedup_key = if dedup.is_empty() {
                format!("{source_id}:{raw_id}")
            } else {
                dedup
            };
            let country = matcher::detect_stream_country(&name)
                .or_else(|| cat_name.as_deref().and_then(matcher::detect_category_country));
            let merged_id = combined_channel_id(&dedup_key, country);
            let quality = matcher::extract_quality(&name).as_i32();
            let stream = BackingStream {
                source_id: source_id.clone(),
                raw_channel_id: raw_id,
                stream_name: name.clone(),
                match_method: "combined".into(),
                match_score: 100,
                quality_rank: quality,
                priority: (100 - conn_idx as i32).max(0),
            };

            if let Some(&pos) = merged_index.get(&merged_id) {
                let entry = &mut entries[pos];
                if entry.logo_url.is_none() {
                    entry.logo_url = logo;
                }
                if entry.epg_id.is_none() {
                    entry.epg_id = epg.filter(|e| !e.trim().is_empty());
                }
                if !entry
                    .streams
                    .iter()
                    .any(|s| s.source_id == stream.source_id && s.raw_channel_id == stream.raw_channel_id)
                {
                    entry.streams.push(stream);
                }
            } else {
                let pos = entries.len();
                merged_index.insert(merged_id.clone(), pos);
                entries.push(CombinedChannelEntry {
                    id: merged_id,
                    display_title: name,
                    group_id: effective_group_id,
                    group_name: effective_group_label,
                    logo_url: logo,
                    epg_id: epg.filter(|e| !e.trim().is_empty()),
                    primary_source_id: source_id.clone(),
                    number: (pos as u32) + 1,
                    streams: vec![stream],
                });
            }
        }
    }

    let health_keys: Vec<(String, String)> = entries
        .iter()
        .flat_map(|e| {
            e.streams
                .iter()
                .map(|s| (s.source_id.clone(), s.raw_channel_id.clone()))
        })
        .collect();
    let health_map = health::load_health_map(db, &health_keys)?;
    for entry in &mut entries {
        rank_backing_streams(&mut entry.streams, &health_map);
        if let Some(first) = entry.streams.first() {
            entry.primary_source_id = first.source_id.clone();
        }
    }

    group_order.sort_by(|a, b| a.2.cmp(&b.2).then_with(|| a.3.cmp(&b.3)));
    let groups: Vec<LiveGroup> = group_order
        .into_iter()
        .map(|(id, label, ..)| live_group(id, label))
        .collect();

    let _ = account_id;
    Ok((groups, entries))
}

pub(crate) async fn serve_lineup_page(
    app: &App,
    profile: i64,
    account_id: i64,
    config_revision: u64,
    connections: Vec<IntegrationConnection>,
    query: &LiveQuery,
    settings: &LiveViewSettings,
    favorites_only: bool,
    favorite_ids: &HashSet<String>,
    catalog_suffix: &str,
) -> Result<Option<ApiResult>, ApiError> {
    let allowed_sources: HashSet<&str> = connections.iter().map(|c| c.id.as_str()).collect();
    let db = app
        .db
        .lock()
        .map_err(|_| ApiError::from("Database unavailable"))?;

    let active_lineup = settings.active_lineup_id.as_deref().unwrap_or("");
    let rules = categories::load_rules(&db, account_id)?;
    let custom_orders: HashMap<String, i32> = db
        .prepare("SELECT 'custom:'||id, sort_order FROM live_custom_categories WHERE account_id=?1")
        .map_err(db_error)?
        .query_map([account_id], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(db_error)?
        .collect::<rusqlite::Result<HashMap<_, _>>>()
        .map_err(db_error)?;

    let mut ch_stmt = db
        .prepare(
            "SELECT id, lineup_id, category_name, channel_name, channel_number, logo_url, sort_order, epg_id
             FROM live_lineup_channels
             WHERE account_id=?1 AND (lineup_id=?2 OR lineup_id LIKE 'custom:%')
             ORDER BY sort_order, channel_number, id",
        )
        .map_err(db_error)?;
    let raw_channels = ch_stmt
        .query_map(params![account_id, active_lineup], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, u32>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, i32>(6)?,
                r.get::<_, Option<String>>(7)?,
            ))
        })
        .map_err(db_error)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(db_error)?;

    if raw_channels.is_empty() {
        return Ok(None);
    }

    let mut stream_stmt = db
        .prepare(
            "SELECT source_id, raw_channel_id, stream_name, match_method, match_score, quality_rank, priority
             FROM live_lineup_channel_streams WHERE channel_id=?1",
        )
        .map_err(db_error)?;

    let mut visible: Vec<(
        i64,
        String,
        String,
        String,
        u32,
        Option<String>,
        Option<String>,
        Vec<BackingStream>,
    )> = Vec::new();
    for (row_id, lid, cat_name, ch_name, ch_num, logo, _sort, epg_id) in raw_channels {
        let mut streams: Vec<BackingStream> = stream_stmt
            .query_map([row_id], |r| {
                Ok(BackingStream {
                    source_id: r.get(0)?,
                    raw_channel_id: r.get(1)?,
                    stream_name: r.get(2)?,
                    match_method: r.get(3)?,
                    match_score: r.get(4)?,
                    quality_rank: r.get(5)?,
                    priority: r.get(6)?,
                })
            })
            .map_err(db_error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db_error)?;
        streams.retain(|s| allowed_sources.contains(s.source_id.as_str()));
        if streams.is_empty() {
            continue;
        }
        visible.push((row_id, lid, cat_name, ch_name, ch_num, logo, epg_id, streams));
    }

    if visible.is_empty() {
        return Ok(None);
    }

    let health_keys: Vec<(String, String)> = visible
        .iter()
        .flat_map(|(.., streams)| {
            streams
                .iter()
                .map(|s| (s.source_id.clone(), s.raw_channel_id.clone()))
        })
        .collect();
    let health_map = health::load_health_map(&db, &health_keys)?;

    let hidden_group_count = rules
        .iter()
        .filter(|((source, _), rule)| {
            rule.hidden && (source == &format!("lineup:{active_lineup}") || source == "lineup")
        })
        .count() as u32;
    let adult_filtered = rules.iter().any(|((source, _), rule)| {
        rule.hidden && (source == &format!("lineup:{active_lineup}") || source == "lineup")
    });

    let mut visible_channels = Vec::new();
    let mut group_map: BTreeMap<String, (String, i32, u32)> = BTreeMap::new();
    let mut enrichment: HashMap<String, LiveChannelEnrichment> = HashMap::new();

    for (row_id, lid, cat_name, ch_name, ch_num, logo, epg_id, streams) in visible {
        let rule_source = format!("lineup:{lid}");
        let rule = rules
            .get(&(rule_source, cat_name.clone()))
            .or_else(|| rules.get(&("lineup".into(), cat_name.clone())));
        if rule.is_some_and(|r| r.hidden) {
            continue;
        }
        let label = rule
            .and_then(|r| r.custom_name.clone())
            .unwrap_or_else(|| cat_name.clone());
        let cat_sort = rule
            .and_then(|r| r.sort_order)
            .or_else(|| custom_orders.get(&lid).copied())
            .unwrap_or(i32::MAX);

        group_map
            .entry(cat_name.clone())
            .and_modify(|e| {
                e.1 = e.1.min(cat_sort);
                e.2 = e.2.min(ch_num);
            })
            .or_insert((label.clone(), cat_sort, ch_num));

        let id = format!("lineup:{row_id}");
        let primary_source = streams[0].source_id.clone();
        let epg_source = if epg_janitor::pinned_epg_id(&db, account_id, &id)?.is_some() {
            Some("pinned")
        } else if epg_id.as_deref().is_some_and(|e| !e.trim().is_empty()) {
            Some("channel")
        } else {
            None
        };
        enrichment.insert(
            id.clone(),
            channel_enrichment(&streams, &health_map, epg_source),
        );
        visible_channels.push(channel_entry(
            id,
            primary_source,
            ch_name,
            logo,
            Some(cat_name.clone()),
            Some(label),
            vec![cat_name],
            ch_num,
        ));
    }

    if visible_channels.is_empty() {
        return Ok(None);
    }

    let mut group_vec: Vec<(String, String, i32, u32)> = group_map
        .into_iter()
        .map(|(id, (label, sort, min_num))| (id, label, sort, min_num))
        .collect();
    group_vec.sort_by(|a, b| {
        a.2.cmp(&b.2)
            .then_with(|| a.3.cmp(&b.3))
            .then_with(|| a.1.cmp(&b.1))
    });
    let groups: Vec<LiveGroup> = group_vec
        .into_iter()
        .map(|(id, label, ..)| live_group(id, label))
        .collect();

    let search_lower = query.search.as_deref().map(str::to_lowercase);
    let filtered: Vec<LiveChannel> = visible_channels
        .into_iter()
        .filter(|ch| {
            query
                .group_id
                .as_deref()
                .is_none_or(|g| ch.in_group(g))
                && search_lower
                    .as_deref()
                    .is_none_or(|s| ch.card.title.to_lowercase().contains(s))
                && (!favorites_only || favorite_ids.contains(&ch.id))
        })
        .collect();

    let total = filtered.len() as u64;
    let limit = query.limit.unwrap_or(100) as usize;
    let start = (query.offset as usize).min(filtered.len());
    let end = start.saturating_add(limit).min(filtered.len());
    let page_channels = filtered.into_iter().skip(start).take(limit).collect();

    let rules_rev = categories::rules_revision_token(&db, account_id)?;
    let catalog_rev = format!("lineup:{active_lineup}:{total}:{rules_rev}{catalog_suffix}");

    let result = snapshot::project(
        app,
        profile,
        config_revision,
        query,
        &catalog_rev,
        total,
        LivePage {
            channels: page_channels,
            groups,
            connections,
            next_cursor: (end < total as usize).then(|| end.to_string()),
            complete: end >= total as usize,
            availability: Availability::Available,
            reason: None,
            mode: None,
            lineup_id: None,
            hidden_group_count: None,
            adult_filtered: None,
        },
    );
    Ok(Some(favorites::mark_page(
        attach_page_enrichment(
            result,
            &enrichment,
            page_meta(settings, hidden_group_count, adult_filtered),
        ),
        favorite_ids,
    )))
}

pub(crate) async fn serve_combined_page(
    app: &App,
    profile: i64,
    account_id: i64,
    config_revision: u64,
    connections: Vec<IntegrationConnection>,
    query: &LiveQuery,
    settings: &LiveViewSettings,
    favorites_only: bool,
    favorite_ids: &HashSet<String>,
    catalog_suffix: &str,
) -> ApiResult {
    let live_cache = app.live_cache.lock().await.clone();
    let db = app
        .db
        .lock()
        .map_err(|_| ApiError::from("Database unavailable"))?;
    let rules = categories::load_rules(&db, account_id)?;
    let (groups, entries) =
        build_combined_directory(&db, &live_cache, account_id, &connections, &rules)?;

    let health_keys: Vec<(String, String)> = entries
        .iter()
        .flat_map(|e| {
            e.streams
                .iter()
                .map(|s| (s.source_id.clone(), s.raw_channel_id.clone()))
        })
        .collect();
    let health_map = health::load_health_map(&db, &health_keys)?;
    let mut enrichment: HashMap<String, LiveChannelEnrichment> = HashMap::new();
    for entry in &entries {
        let epg_source = if epg_janitor::pinned_epg_id(&db, account_id, &entry.id)?.is_some() {
            Some("pinned")
        } else if entry.epg_id.as_deref().is_some_and(|e| !e.trim().is_empty()) {
            Some("channel")
        } else {
            None
        };
        enrichment.insert(
            entry.id.clone(),
            channel_enrichment(&entry.streams, &health_map, epg_source),
        );
    }
    let hidden_group_count = rules
        .iter()
        .filter(|((source, _), rule)| {
            rule.hidden && connections.iter().any(|c| &c.id == source)
        })
        .count() as u32;

    let search_lower = query.search.as_deref().map(str::to_lowercase);
    let filtered: Vec<LiveChannel> = entries
        .into_iter()
        .filter(|e| {
            query
                .group_id
                .as_deref()
                .is_none_or(|g| e.group_id.as_deref() == Some(g))
                && search_lower
                    .as_deref()
                    .is_none_or(|s| e.display_title.to_lowercase().contains(s))
                && (!favorites_only || favorite_ids.contains(&e.id))
        })
        .map(|e| {
            let group_id = e.group_id.clone();
            let group_ids = group_id.iter().cloned().collect();
            channel_entry(
                e.id,
                e.primary_source_id,
                e.display_title,
                e.logo_url,
                group_id,
                e.group_name,
                group_ids,
                e.number,
            )
        })
        .collect();

    let total = filtered.len() as u64;
    let limit = query.limit.unwrap_or(100) as usize;
    let start = (query.offset as usize).min(filtered.len());
    let end = start.saturating_add(limit).min(filtered.len());
    let page_channels = filtered.into_iter().skip(start).take(limit).collect();

    let rules_rev = categories::rules_revision_token(&db, account_id)?;
    let catalog_rev = format!("combined:{total}:{rules_rev}{catalog_suffix}");

    let result = snapshot::project(
        app,
        profile,
        config_revision,
        query,
        &catalog_rev,
        total,
        LivePage {
            channels: page_channels,
            groups,
            connections,
            next_cursor: (end < total as usize).then(|| end.to_string()),
            complete: end >= total as usize,
            availability: Availability::Available,
            reason: None,
            mode: None,
            lineup_id: None,
            hidden_group_count: None,
            adult_filtered: None,
        },
    );
    favorites::mark_page(
        attach_page_enrichment(
            result,
            &enrichment,
            page_meta(settings, hidden_group_count, false),
        ),
        favorite_ids,
    )
}

pub(crate) async fn serve_raw_multi_source_page(
    app: &App,
    profile: i64,
    account_id: i64,
    config_revision: u64,
    mut connections: Vec<IntegrationConnection>,
    query: &LiveQuery,
    settings: &LiveViewSettings,
    favorites_only: bool,
    favorite_ids: &HashSet<String>,
    catalog_suffix: &str,
) -> ApiResult {
    let live_cache = app.live_cache.lock().await.clone();
    let db = app
        .db
        .lock()
        .map_err(|_| ApiError::from("Database unavailable"))?;
    if let Ok(Some(default_id)) = crate::provider::v2::live_catalog(&db, account_id, None) {
        let default_conn = format!("iptv:{default_id}");
        if let Some(pos) = connections.iter().position(|c| c.id == default_conn) {
            if pos > 0 {
                let first = connections.remove(pos);
                connections.insert(0, first);
            }
        }
    }
    let rules = categories::load_rules(&db, account_id)?;

    let mut groups_ranked: Vec<(LiveGroup, i32, usize, i64)> = Vec::new();
    let mut channels: Vec<LiveChannel> = Vec::new();
    let mut rev_parts: Vec<String> = Vec::new();

    for (conn_idx, conn) in connections.iter().enumerate() {
        let source_id = conn.id.clone();
        if let Some(pid) = source_id
            .strip_prefix("iptv:")
            .and_then(|s| s.parse::<i64>().ok())
        {
            rev_parts.push(snapshot::catalog_revision(&db, pid)?);
            let filter_adult: bool = db
                .query_row("SELECT filter_adult FROM providers WHERE id=?1", [pid], |r| r.get(0))
                .unwrap_or(true);
            let mut g_stmt = db
                .prepare(
                    "SELECT id, name, ordinal FROM provider_live_categories_v2
                     WHERE provider_id=?1 AND (?2=0 OR is_adult=0) ORDER BY ordinal LIMIT 1000",
                )
                .map_err(db_error)?;
            let raw_groups = g_stmt
                .query_map(params![pid, filter_adult], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                })
                .map_err(db_error)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(db_error)?;

            for (gid, name, ord) in raw_groups {
                let rule = rules.get(&(source_id.clone(), gid.clone()));
                if rule.is_some_and(|r| r.hidden) {
                    continue;
                }
                let label = rule
                    .and_then(|r| r.custom_name.clone())
                    .unwrap_or(name);
                let sort = rule.and_then(|r| r.sort_order).unwrap_or(i32::MAX);
                groups_ranked.push((
                    live_group(format!("{source_id}::{gid}"), label),
                    sort,
                    conn_idx,
                    ord,
                ));
            }

            let mut c_stmt = db
                .prepare(
                    "SELECT id, name, logo, category_id, category, COALESCE(number, ordinal+1)
                     FROM provider_live
                     WHERE provider_id=?1 AND (?2=0 OR is_adult=0)
                     ORDER BY ordinal, id",
                )
                .map_err(db_error)?;
            let raw_channels = c_stmt
                .query_map(params![pid, filter_adult], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, u32>(5)?,
                    ))
                })
                .map_err(db_error)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(db_error)?;

            for (ch_id, name, logo, cat_id, cat_name, number) in raw_channels {
                let rule = cat_id
                    .as_ref()
                    .and_then(|cid| rules.get(&(source_id.clone(), cid.clone())));
                if rule.is_some_and(|r| r.hidden) {
                    continue;
                }
                let scoped_gid = cat_id.as_deref().map(|cid| format!("{source_id}::{cid}"));
                let label = rule.and_then(|r| r.custom_name.clone()).or(cat_name);
                let mut gids = Vec::new();
                if let Some(ref s) = scoped_gid {
                    gids.push(s.clone());
                }
                if let Some(raw_cid) = cat_id {
                    gids.push(raw_cid);
                }
                channels.push(channel_entry(
                    ch_id,
                    source_id.clone(),
                    name,
                    logo,
                    scoped_gid,
                    label,
                    gids,
                    number,
                ));
            }
        } else if let Some(cache) = live_cache.get(&source_id) {
            rev_parts.push(format!("{source_id}:{}", cache.revision));
            for (ord, grp) in cache.groups.iter().enumerate() {
                let rule = rules.get(&(source_id.clone(), grp.id.clone()));
                if rule.is_some_and(|r| r.hidden) {
                    continue;
                }
                let label = rule
                    .and_then(|r| r.custom_name.clone())
                    .unwrap_or_else(|| grp.label.clone());
                let sort = rule.and_then(|r| r.sort_order).unwrap_or(i32::MAX);
                groups_ranked.push((
                    live_group(format!("{source_id}::{}", grp.id), label),
                    sort,
                    conn_idx,
                    ord as i64,
                ));
            }
            for ch in &cache.channels {
                let rule = ch
                    .channel
                    .group_id
                    .as_ref()
                    .and_then(|gid| rules.get(&(source_id.clone(), gid.clone())));
                if rule.is_some_and(|r| r.hidden) {
                    continue;
                }
                let mut cloned = ch.channel.clone();
                let raw_gid = cloned.group_id.clone();
                cloned.group_id = raw_gid.as_deref().map(|g| format!("{source_id}::{g}"));
                if let Some(custom) = rule.and_then(|r| r.custom_name.clone()) {
                    cloned.group_name = Some(custom);
                }
                if let Some(ref sg) = cloned.group_id {
                    if !cloned.group_ids.contains(sg) {
                        cloned.group_ids.push(sg.clone());
                    }
                }
                channels.push(cloned);
            }
        }
    }

    groups_ranked.sort_by(|a, b| {
        a.1.cmp(&b.1)
            .then_with(|| a.2.cmp(&b.2))
            .then_with(|| a.3.cmp(&b.3))
    });
    let groups: Vec<LiveGroup> = groups_ranked.into_iter().map(|(g, ..)| g).collect();

    let search_lower = query.search.as_deref().map(str::to_lowercase);
    let filtered: Vec<LiveChannel> = channels
        .into_iter()
        .filter(|ch| {
            query.group_id.as_deref().is_none_or(|g| ch.in_group(g))
                && search_lower
                    .as_deref()
                    .is_none_or(|s| ch.card.title.to_lowercase().contains(s))
                && (!favorites_only || favorite_ids.contains(&ch.id))
        })
        .collect();

    let total = filtered.len() as u64;
    let limit = query.limit.unwrap_or(100) as usize;
    let start = (query.offset as usize).min(filtered.len());
    let end = start.saturating_add(limit).min(filtered.len());
    let page_channels: Vec<LiveChannel> =
        filtered.into_iter().skip(start).take(limit).collect();

    let health_keys: Vec<(String, String)> = page_channels
        .iter()
        .map(|ch| (ch.connection_id.clone(), ch.id.clone()))
        .collect();
    let health_map = health::load_health_map(&db, &health_keys)?;
    let mut enrichment: HashMap<String, LiveChannelEnrichment> = HashMap::new();
    for ch in &page_channels {
        let stream = BackingStream {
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
            channel_enrichment(&[stream], &health_map, None),
        );
    }
    let hidden_group_count = rules
        .iter()
        .filter(|((source, _), rule)| {
            rule.hidden && connections.iter().any(|c| &c.id == source)
        })
        .count() as u32;

    let rules_rev = categories::rules_revision_token(&db, account_id)?;
    let catalog_rev = format!("raw-multi:{}:{rules_rev}{catalog_suffix}", rev_parts.join(","));

    let result = snapshot::project(
        app,
        profile,
        config_revision,
        query,
        &catalog_rev,
        total,
        LivePage {
            channels: page_channels,
            groups,
            connections,
            next_cursor: (end < total as usize).then(|| end.to_string()),
            complete: end >= total as usize,
            availability: Availability::Available,
            reason: None,
            mode: None,
            lineup_id: None,
            hidden_group_count: None,
            adult_filtered: None,
        },
    );
    favorites::mark_page(
        attach_page_enrichment(
            result,
            &enrichment,
            page_meta(settings, hidden_group_count, false),
        ),
        favorite_ids,
    )
}

pub(crate) fn apply_single_source_group_rules(
    source_id: &str,
    groups: Vec<LiveGroup>,
    rules: &HashMap<(String, String), CategoryRule>,
) -> Vec<LiveGroup> {
    let mut ranked: Vec<(LiveGroup, i32, usize)> = Vec::with_capacity(groups.len());
    for (idx, mut g) in groups.into_iter().enumerate() {
        let rule = rules.get(&(source_id.to_owned(), g.id.clone()));
        if rule.is_some_and(|r| r.hidden) {
            continue;
        }
        if let Some(custom) = rule.and_then(|r| r.custom_name.clone()) {
            g.label = custom;
        }
        let sort = rule.and_then(|r| r.sort_order).unwrap_or(i32::MAX);
        ranked.push((g, sort, idx));
    }
    ranked.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.2.cmp(&b.2)));
    ranked.into_iter().map(|(g, ..)| g).collect()
}

pub(crate) fn hidden_category_ids_for_source(
    source_id: &str,
    rules: &HashMap<(String, String), CategoryRule>,
) -> HashSet<String> {
    rules
        .iter()
        .filter(|((s, _), r)| s == source_id && r.hidden)
        .map(|((_, cat_id), _)| cat_id.clone())
        .collect()
}

pub(crate) fn load_merged_channel_details(
    db: &Connection,
    live_cache: &HashMap<String, Cache>,
    account_id: i64,
    connections: &[IntegrationConnection],
    channel_id: &str,
) -> Result<Option<(String, Option<String>, Vec<BackingStream>)>, ApiError> {
    let allowed: HashSet<&str> = connections.iter().map(|c| c.id.as_str()).collect();

    if let Some(row_id) = channel_id
        .strip_prefix("lineup:")
        .and_then(|s| s.parse::<i64>().ok())
    {
        let meta: Option<(String, Option<String>)> = db
            .query_row(
                "SELECT channel_name, epg_id FROM live_lineup_channels WHERE id=?1 AND account_id=?2",
                params![row_id, account_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(db_error)?;
        let Some((name, epg_id)) = meta else {
            return Ok(None);
        };
        let mut stmt = db
            .prepare(
                "SELECT source_id, raw_channel_id, stream_name, match_method, match_score, quality_rank, priority
                 FROM live_lineup_channel_streams
                 WHERE channel_id=?1",
            )
            .map_err(db_error)?;
        let mut streams: Vec<BackingStream> = stmt
            .query_map([row_id], |r| {
                Ok(BackingStream {
                    source_id: r.get(0)?,
                    raw_channel_id: r.get(1)?,
                    stream_name: r.get(2)?,
                    match_method: r.get(3)?,
                    match_score: r.get(4)?,
                    quality_rank: r.get(5)?,
                    priority: r.get(6)?,
                })
            })
            .map_err(db_error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db_error)?;
        streams.retain(|s| allowed.contains(s.source_id.as_str()));
        if streams.is_empty() {
            return Ok(None);
        }
        let keys: Vec<(String, String)> = streams
            .iter()
            .map(|s| (s.source_id.clone(), s.raw_channel_id.clone()))
            .collect();
        let health_map = health::load_health_map(db, &keys)?;
        rank_backing_streams(&mut streams, &health_map);
        return Ok(Some((name, epg_id, streams)));
    }

    if channel_id.starts_with("combined:") {
        let rules = categories::load_rules(db, account_id)?;
        let (_, entries) =
            build_combined_directory(db, live_cache, account_id, connections, &rules)?;
        if let Some(entry) = entries.into_iter().find(|e| e.id == channel_id) {
            return Ok(Some((entry.display_title, entry.epg_id, entry.streams)));
        }
        return Ok(None);
    }

    Ok(None)
}

type MergedChannel = (String, Option<String>, Vec<BackingStream>);

#[cfg_attr(not(feature = "live-runtime"), allow(unused_variables))]
async fn merged_channel(
    app: &App,
    lease: &ResourceLease,
    profile: i64,
    revision: u64,
    account_id: i64,
    connections: &[IntegrationConnection],
    channel: &str,
) -> Result<(HashMap<String, Cache>, MergedChannel), ApiError> {
    let lookup = |caches: HashMap<String, Cache>| -> Result<_, ApiError> {
        let db = app
            .db
            .lock()
            .map_err(|_| ApiError::from("Database unavailable"))?;
        let found = load_merged_channel_details(&db, &caches, account_id, connections, channel)?;
        Ok(found.map(|found| (caches, found)))
    };
    let snapshot = app.live_cache.lock().await.clone();
    if let Some(found) = lookup(snapshot)? {
        return Ok(found);
    }
    #[cfg(feature = "live-runtime")]
    if channel.starts_with("combined:") {
        super::native::warm_cold(app, lease, profile, revision, connections).await;
        let snapshot = app.live_cache.lock().await.clone();
        let cold = connections
            .iter()
            .any(|c| super::native::is_native(c) && !snapshot.contains_key(&c.id));
        if let Some(found) = lookup(snapshot)? {
            return Ok(found);
        }
        if cold {
            return Err(super::channels_warming());
        }
    }
    Err(super::channel_not_found())
}

pub(crate) async fn resolve_merged_sources(
    app: App,
    lease: ResourceLease,
    profile: i64,
    revision: u64,
    connections: Vec<IntegrationConnection>,
    channel: String,
) -> ApiResult {
    let account_id = lease.principal.account_id().ok_or_else(auth::forbidden)?;
    let (live_cache, (name, _, streams)) =
        merged_channel(&app, &lease, profile, revision, account_id, &connections, &channel)
            .await?;
    let (channel_name, streams, health_map) = {
        let db = app
            .db
            .lock()
            .map_err(|_| ApiError::from("Database unavailable"))?;
        let keys: Vec<(String, String)> = streams
            .iter()
            .map(|s| (s.source_id.clone(), s.raw_channel_id.clone()))
            .collect();
        let health_map = health::load_health_map(&db, &keys)?;
        (name, streams, health_map)
    };

    let connection_names: HashMap<String, String> = connections
        .iter()
        .map(|c| (c.id.clone(), c.name.clone()))
        .collect();
    let mut cards: Vec<Value> = Vec::new();
    for stream in &streams {
        let h_rec = health_map.get(&(stream.source_id.clone(), stream.raw_channel_id.clone()));
        let eff_q = health::effective_quality_rank(stream.quality_rank, h_rec);
        let quality_rank = QualityRank::from_i32(eff_q);
        let quality_label = quality_rank.label();
        let quality_height: Option<i64> = h_rec
            .and_then(|r| r.height)
            .filter(|&h| h > 0)
            .or_else(|| match quality_rank {
                QualityRank::FourK | QualityRank::Uhd => Some(2160),
                QualityRank::Fhd => Some(1080),
                QualityRank::Hd => Some(720),
                QualityRank::Sd => Some(480),
                QualityRank::Unknown => None,
            });
        let health_status = h_rec.map(|r| r.status.as_str());
        let fallback_provider_name = connection_names
            .get(&stream.source_id)
            .cloned()
            .unwrap_or_else(|| stream.source_id.clone());

        if stream.source_id.starts_with("iptv:") {
            let Ok(axum::Json(value)) = crate::provider::discovery_v2::live_source(
                State(app.clone()),
                Extension(lease.clone()),
                Path(stream.raw_channel_id.clone()),
            )
            .await
            else {
                continue;
            };
            let mut card = value["source"].clone();
            if let Some(id) = card["id"].as_str() {
                if let Some(entry) = app.streams.lock().unwrap().get_mut(id) {
                    entry.profile_revision = Some((profile, revision));
                    entry.media_id = Some(channel.clone());
                }
            }
            if let Some(obj) = card.as_object_mut() {
                let provider_name = obj
                    .get("source_name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| fallback_provider_name.clone());
                obj.insert("provider_id".into(), json!(stream.source_id));
                obj.insert("source_id".into(), json!(stream.source_id));
                obj.insert("source_name".into(), json!(provider_name));
                obj.insert("quality".into(), json!(quality_label));
                if let Some(height) = quality_height {
                    obj.insert("quality_height".into(), json!(height));
                }
                if let Some(h) = health_status {
                    obj.insert("health".into(), json!(h));
                }
                let presentation = obj
                    .entry("presentation")
                    .or_insert_with(|| json!({}));
                if let Some(pres) = presentation.as_object_mut() {
                    if pres
                        .get("provider_name")
                        .and_then(Value::as_str)
                        .is_none_or(|s| s.trim().is_empty())
                    {
                        pres.insert("provider_name".into(), json!(provider_name));
                    }
                    pres.insert("source_id".into(), json!(stream.source_id));
                }
            }
            cards.push(card);
        } else if let Some(cache) = live_cache.get(&stream.source_id) {
            let Some(selected) = cache
                .channels
                .iter()
                .find(|c| c.channel.id == stream.raw_channel_id)
            else {
                continue;
            };
            let proof = {
                let db = app
                    .db
                    .lock()
                    .map_err(|_| ApiError::from("Database unavailable"))?;
                crate::sources::source_configuration(&db, &stream.source_id)?
            };
            let Some(proof) = proof else {
                continue;
            };
            let raw: Vec<Value> = selected
                .sources
                .iter()
                .map(|src| {
                    json!({
                        "url": src.url,
                        "name": fallback_provider_name,
                        "title": selected.channel.card.title,
                        "behaviorHints": {"proxyHeaders": {"request": src.headers}}
                    })
                })
                .collect();
            let (registered, err) =
                app.register_with_configuration(&stream.source_id, raw, "live", Some(proof));
            if err.is_some() {
                continue;
            }
            let mut entries = app.streams.lock().unwrap();
            for mut card in registered {
                if let Some(id) = card["id"].as_str() {
                    if let Some(entry) = entries.get_mut(id) {
                        entry.media_id = Some(channel.clone());
                        entry.profile_revision = Some((profile, revision));
                        entry.expire_upstream_after(Duration::from_secs(300));
                    }
                }
                if let Some(obj) = card.as_object_mut() {
                    obj.insert("provider_id".into(), json!(stream.source_id));
                    obj.insert("source_id".into(), json!(stream.source_id));
                    obj.insert("source_name".into(), json!(fallback_provider_name));
                    obj.insert("quality".into(), json!(quality_label));
                    if let Some(height) = quality_height {
                        obj.insert("quality_height".into(), json!(height));
                    }
                    if let Some(h) = health_status {
                        obj.insert("health".into(), json!(h));
                    }
                    let presentation = obj
                        .entry("presentation")
                        .or_insert_with(|| json!({}));
                    if let Some(pres) = presentation.as_object_mut() {
                        pres.insert("provider_name".into(), json!(fallback_provider_name));
                        pres.insert("source_id".into(), json!(stream.source_id));
                    }
                }
                cards.push(card);
            }
        }
    }

    if cards.is_empty() {
        return Err("Live source unavailable".into());
    }

    super::super::configuration::validate_revision(&app, profile, revision)?;
    let primary_conn = streams
        .first()
        .map(|s| s.source_id.clone())
        .unwrap_or_else(|| "lineup".into());
    super::remember_sources(&app, profile, revision, &channel, &primary_conn, &cards);
    let card = viptv_engine::live::live_card(channel, channel_name, None, primary_conn);
    let action = super::viewing_action(&app, &lease, profile, &card)?;
    Ok(axum::Json(
        json!({"streams": cards, "live": true, "action": action}),
    ))
}

pub(crate) async fn resolve_merged_guide(
    app: App,
    lease: ResourceLease,
    profile: i64,
    revision: u64,
    connections: Vec<IntegrationConnection>,
    channel: String,
    window: Option<(i64, i64)>,
) -> ApiResult {
    let account_id = lease.principal.account_id().ok_or_else(auth::forbidden)?;
    let (_, (name, epg_id, streams)) =
        merged_channel(&app, &lease, profile, revision, account_id, &connections, &channel)
            .await?;
    let now = util::now();
    let (from, to) = window.unwrap_or((now - 2 * 60 * 60, i64::MAX));

    let (resolved, primary_iptv_raw) = {
        let db = app
            .db
            .lock()
            .map_err(|_| ApiError::from("Database unavailable"))?;
        let backing = epg_janitor::guide_backings(&db, account_id, &name, &streams)?;
        let resolved = epg_janitor::resolve_borrowed_guide(
            &db,
            account_id,
            &channel,
            &name,
            &connections,
            epg_id.as_deref(),
            &backing,
            from,
            to,
        )?;
        let primary_iptv = backing
            .iter()
            .find(|s| s.compatible && s.source.starts_with("provider:"))
            .map(|s| s.live_id.to_owned());
        (resolved, primary_iptv)
    };

    super::super::configuration::validate_revision(&app, profile, revision)?;

    if let Some((guide, _source)) = resolved {
        return Ok(axum::Json(json!(guide)));
    }

    if let Some(raw_id) = primary_iptv_raw {
        let result = tokio::time::timeout(Duration::from_secs(10), async {
            match window {
                Some((f, t)) => app.providers.guide_window(raw_id, f, t).await,
                None => app.providers.guide(raw_id).await,
            }
        })
        .await;
        super::super::configuration::validate_revision(&app, profile, revision)?;
        if let Ok(Ok(value)) = result {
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
            return Ok(axum::Json(json!(LiveGuide {
                channel_id: channel,
                programs,
                availability: if empty {
                    Availability::Unsupported
                } else {
                    Availability::Available
                },
                reason: empty.then(|| "No programme guide for this channel".into()),
            })));
        }
    }

    Ok(axum::Json(json!(LiveGuide {
        channel_id: channel,
        programs: vec![],
        availability: Availability::Unsupported,
        reason: Some("No programme guide for this channel".into()),
    })))
}

/// Fast single-pass batch guide resolution for merged (`lineup:` / `combined:`) channels.
/// Uses indexed local schedule tables in one DB acquisition and skips slow per-channel
/// upstream HTTP fallbacks so 60-channel guide grids populate in milliseconds.
pub(crate) async fn resolve_merged_guides_batch(
    app: App,
    lease: ResourceLease,
    profile: i64,
    revision: u64,
    connections: Vec<IntegrationConnection>,
    channels: Vec<String>,
    from: i64,
    to: i64,
) -> Result<HashMap<String, LiveGuide>, ApiError> {
    if channels.is_empty() {
        return Ok(HashMap::new());
    }
    let account_id = lease.principal.account_id().ok_or_else(auth::forbidden)?;
    let needs_cache = channels.iter().any(|id| id.starts_with("combined:"));
    let live_cache = if needs_cache {
        app.live_cache.lock().await.clone()
    } else {
        HashMap::new()
    };
    let app_for_db = app.clone();
    let resolved = tokio::task::spawn_blocking(move || {
        let db = app_for_db
            .db
            .lock()
            .map_err(|_| ApiError::from("Database unavailable"))?;
        let mut out = HashMap::with_capacity(channels.len());
        let mut combined = HashMap::new();
        if needs_cache {
            let wanted: HashSet<_> = channels.iter().map(String::as_str).collect();
            let rules = categories::load_rules(&db, account_id)?;
            let (_, entries) = build_combined_directory(&db, &live_cache, account_id, &connections, &rules)?;
            for entry in entries {
                if wanted.contains(entry.id.as_str()) {
                    combined.insert(entry.id, (entry.display_title, entry.epg_id, entry.streams));
                }
            }
        }
        for channel in channels {
            let details = if channel.starts_with("combined:") {
                combined.remove(&channel)
            } else {
                load_merged_channel_details(&db, &live_cache, account_id, &connections, &channel)?
            };
            let Some((name, epg_id, streams)) = details else { continue };
            let backing = epg_janitor::guide_backings(&db, account_id, &name, &streams)?;
            let guide = match epg_janitor::resolve_borrowed_guide(
                &db,
                account_id,
                &channel,
                &name,
                &connections,
                epg_id.as_deref(),
                &backing,
                from,
                to,
            )? {
                Some((guide, _source)) => guide,
                None => LiveGuide {
                    channel_id: channel.clone(),
                    programs: vec![],
                    availability: Availability::Unsupported,
                    reason: Some("No programme guide for this channel".into()),
                },
            };
            out.insert(channel, guide);
        }
        Ok::<_, ApiError>(out)
    })
    .await
    .map_err(|_| ApiError::from("Guide lookup failed"))??;
    super::super::configuration::validate_revision(&app, profile, revision)?;
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_db() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        crate::provider::init(&db).unwrap();
        super::super::configuration::init(&db).unwrap();
        super::init(&db).unwrap();
        categories::init(&db).unwrap();
        health::init(&db).unwrap();
        epg_janitor::init(&db).unwrap();
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS auth_accounts(id INTEGER PRIMARY KEY);
             CREATE TABLE IF NOT EXISTS provider_ownership(
                 provider_id INTEGER PRIMARY KEY,
                 account_id INTEGER NOT NULL
             );
             INSERT INTO auth_accounts(id) VALUES(1);
             INSERT INTO providers(id,name,url,username,password,enabled,enable_live,enable_movies,enable_series)
               VALUES(10,'Provider A','https://a.example','u','p',1,1,0,0),
                     (20,'Provider B','https://b.example','u','p',1,1,0,0);
             INSERT INTO provider_ownership(provider_id,account_id) VALUES(10,1),(20,1);",
        )
        .unwrap();
        db
    }

    fn connection(id: &str) -> IntegrationConnection {
        IntegrationConnection {
            id: id.into(),
            plugin_id: "xtream".into(),
            account_id: "1".into(),
            private_profile_id: None,
            name: id.into(),
            enabled: true,
            revision: 0,
            capabilities: vec![Capability::LiveTv],
        }
    }

    fn insert_live(
        db: &Connection,
        id: &str,
        provider: i64,
        name: &str,
        category_id: &str,
        category: &str,
        ordinal: i64,
        epg: Option<&str>,
    ) {
        db.execute(
            "INSERT INTO provider_live(id,provider_id,stream_id,name,category_id,category,epg_channel_id,ordinal)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
            params![id, provider, id, name, category_id, category, epg, ordinal],
        )
        .unwrap();
    }

    fn record_health(db: &Connection, source: &str, channel: &str, status: &str, height: Option<i64>) {
        db.execute(
            "INSERT INTO live_stream_health(source_id,raw_channel_id,status,height,checked_at,last_alive_at)
             VALUES(?1,?2,?3,?4,100,?5)",
            params![source, channel, status, height, (status == "alive").then_some(100)],
        )
        .unwrap();
    }

    #[test]
    fn ranks_backing_streams_by_health_then_quality_then_priority() {
        let streams = |source: &str, raw: &str, quality: i32, priority: i32| BackingStream {
            source_id: source.into(),
            raw_channel_id: raw.into(),
            stream_name: raw.into(),
            match_method: "exact".into(),
            match_score: 100,
            quality_rank: quality,
            priority,
        };
        let mut list = vec![
            streams("iptv:1", "dead-4k", 5, 100),
            streams("iptv:1", "alive-sd", 1, 0),
            streams("iptv:2", "alive-fhd", 3, 5),
            streams("iptv:2", "skipped-hd", 2, 50),
        ];
        let mut health = HashMap::new();
        let record = |status: &str, height: Option<i64>| StreamHealthRecord {
            status: status.into(),
            width: None,
            height,
            fps: None,
            video_codec: None,
            audio_codec: None,
            bitrate_kbps: None,
            checked_at: 100,
            last_alive_at: None,
            error_code: None,
        };
        health.insert(("iptv:1".into(), "dead-4k".into()), record("dead", Some(2160)));
        health.insert(("iptv:1".into(), "alive-sd".into()), record("alive", Some(480)));
        health.insert(("iptv:2".into(), "alive-fhd".into()), record("alive", Some(1080)));
        health.insert(("iptv:2".into(), "skipped-hd".into()), record("skipped", Some(720)));

        rank_backing_streams(&mut list, &health);
        let order: Vec<&str> = list.iter().map(|s| s.raw_channel_id.as_str()).collect();
        assert_eq!(order, vec!["alive-fhd", "alive-sd", "skipped-hd", "dead-4k"]);
    }

    #[test]
    fn combined_directory_merges_same_channel_across_providers_and_ranks_streams() {
        let db = test_db();
        insert_live(&db, "iptv:10:1", 10, "US| CNN FHD", "news", "News", 1, Some("cnn.us"));
        insert_live(&db, "iptv:20:1", 20, "US| CNN 4K", "news", "News", 1, None);
        insert_live(&db, "iptv:10:2", 10, "US| ESPN HD", "sports", "Sports", 2, None);
        record_health(&db, "iptv:20", "iptv:20:1", "alive", Some(2160));
        record_health(&db, "iptv:10", "iptv:10:1", "dead", Some(1080));

        let connections = vec![connection("iptv:10"), connection("iptv:20")];
        let rules = HashMap::new();
        let (groups, entries) =
            build_combined_directory(&db, &HashMap::new(), 1, &connections, &rules).unwrap();
        assert_eq!(entries.len(), 2, "{entries:?}");
        let cnn = entries
            .iter()
            .find(|entry| entry.display_title.contains("CNN"))
            .unwrap();
        assert_eq!(cnn.streams.len(), 2);
        assert_eq!(cnn.primary_source_id, "iptv:20");
        assert_eq!(cnn.epg_id.as_deref(), Some("cnn.us"));
        assert_eq!(cnn.streams[0].raw_channel_id, "iptv:20:1");
        assert!(groups.iter().any(|group| group.id == "news"));
    }

    #[test]
    fn hidden_category_rules_filter_and_rename_groups() {
        let mut rules = HashMap::new();
        rules.insert(
            ("iptv:10".into(), "news".into()),
            CategoryRule {
                hidden: true,
                custom_name: None,
                sort_order: None,
            },
        );
        rules.insert(
            ("iptv:10".into(), "sports".into()),
            CategoryRule {
                hidden: false,
                custom_name: Some("Live Sports".into()),
                sort_order: Some(0),
            },
        );
        let groups = vec![live_group("news", "News"), live_group("sports", "Sports")];
        let hidden = hidden_category_ids_for_source("iptv:10", &rules);
        assert!(hidden.contains("news"));
        assert!(!hidden.contains("sports"));
        let kept = apply_single_source_group_rules("iptv:10", groups, &rules);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].id, "sports");
        assert_eq!(kept[0].label, "Live Sports");
    }

    #[test]
    fn lineup_preview_and_apply_persist_ranked_multi_source_channels() {
        let mut db = test_db();
        insert_live(&db, "iptv:10:1", 10, "US| ESPN FHD", "sports", "Sports", 1, Some("espn.us"));
        insert_live(&db, "iptv:20:1", 20, "US| ESPN 4K", "sports", "Sports", 1, None);
        record_health(&db, "iptv:10", "iptv:10:1", "alive", Some(1080));
        record_health(&db, "iptv:20", "iptv:20:1", "alive", Some(2160));

        let request = LineupMatchRequest {
            lineup_id: "US_Combined".into(),
            sensitivity: Some("relaxed".into()),
            preserve_existing: false,
            source_ids: None,
        };
        let preview = preview_lineup(&db, &HashMap::new(), 1, &request).unwrap();
        assert!(preview.matched_channels >= 1, "{preview:?}");
        assert!(preview.matched_streams >= 2, "{preview:?}");
        let espn = preview
            .samples
            .iter()
            .find(|sample| sample.channel_name == "ESPN")
            .expect("ESPN sample");
        assert_eq!(espn.streams.len(), 2);
        assert_eq!(espn.streams[0].source_id, "iptv:20");
        assert_eq!(espn.streams[0].quality, "4K");

        let applied = apply_lineup(&mut db, &HashMap::new(), 1, &request).unwrap();
        assert_eq!(applied.matched_channels, preview.matched_channels);
        let settings = categories::get_settings(&db, 1).unwrap();
        assert_eq!(settings.mode, "lineup");
        assert_eq!(settings.active_lineup_id.as_deref(), Some("US_Combined"));

        let (name, epg, streams) =
            load_merged_channel_details(&db, &HashMap::new(), 1, &[connection("iptv:10"), connection("iptv:20")], "lineup:1")
                .unwrap()
                .expect("merged channel");
        assert_eq!(name, "ESPN");
        assert_eq!(epg.as_deref(), Some("espn.us"));
        assert_eq!(streams.len(), 2);
        assert_eq!(streams[0].source_id, "iptv:20");
        assert_eq!(streams[1].source_id, "iptv:10");
    }

    #[test]
    fn custom_category_crud_tracks_manual_channels_and_order() {
        let mut db = test_db();
        insert_live(&db, "iptv:10:1", 10, "US| CNN FHD", "news", "News", 1, None);
        let created = create_custom_category(
            &db,
            1,
            CreateCustomCategoryRequest {
                name: "Favourites".into(),
                sort_order: 2,
            },
        )
        .unwrap();
        assert_eq!(created.name, "Favourites");
        let updated = update_custom_category(
            &mut db,
            1,
            created.id,
            PatchCustomCategoryRequest {
                name: Some("Pinned".into()),
                sort_order: Some(1),
            },
        )
        .unwrap();
        assert_eq!(updated.name, "Pinned");

        let response = set_custom_category_channels(
            &mut db,
            &HashMap::new(),
            1,
            created.id,
            SetCustomCategoryChannelsRequest {
                channels: vec![CustomCategoryChannelInput {
                    source_id: "iptv:10".into(),
                    raw_channel_id: "iptv:10:1".into(),
                    channel_name: Some("CNN".into()),
                    channel_number: Some(9),
                }],
            },
        )
        .unwrap();
        assert_eq!(response["channel_count"], 1);
        let listed = list_custom_categories(&db, 1).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].channel_count, 1);
        assert_eq!(listed[0].name, "Pinned");

        delete_custom_category(&mut db, 1, created.id).unwrap();
        assert!(list_custom_categories(&db, 1).unwrap().is_empty());
    }
}
