use super::*;
use crate::engine_v3::live::categories;
use crate::engine_v3::live::matcher::{self, MatcherIndex, Sensitivity, StreamCandidate};
use serde::{Deserialize, Serialize};

const HEAL_WINDOW_SECONDS: i64 = 24 * 60 * 60;

pub(crate) fn init(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS live_epg_pins(
            account_id INTEGER NOT NULL,
            channel_id TEXT NOT NULL,
            epg_id TEXT NOT NULL,
            PRIMARY KEY(account_id, channel_id)
        );",
    )
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EpgPinRequest {
    pub channel_id: String,
    pub epg_id: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EpgHealRequest {
    #[serde(default)]
    pub apply: bool,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct EpgHealSample {
    pub channel_id: String,
    pub channel_name: String,
    pub old_epg_id: Option<String>,
    pub epg_id: String,
    pub new_epg_id: String,
    pub source: String,
    pub method: String,
    pub score: i32,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct EpgHealReport {
    pub scanned: usize,
    pub missing_before: usize,
    pub healed: usize,
    pub remaining_missing: usize,
    pub samples: Vec<EpgHealSample>,
}

pub(crate) fn set_pin(
    db: &Connection,
    account_id: i64,
    channel_id: &str,
    epg_id: Option<&str>,
) -> Result<Value, ApiError> {
    let channel_id = channel_id.trim();
    if channel_id.is_empty()
        || channel_id.len() > 256
        || channel_id.chars().any(char::is_control)
    {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Invalid channel identifier".into(),
        ));
    }
    let cleaned_epg = epg_id
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(epg) = cleaned_epg {
        if epg.len() > 256 || epg.chars().any(char::is_control) {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "Invalid EPG identifier".into(),
            ));
        }
        db.execute(
            "INSERT INTO live_epg_pins(account_id, channel_id, epg_id)
             VALUES(?1, ?2, ?3)
             ON CONFLICT(account_id, channel_id) DO UPDATE SET epg_id=excluded.epg_id",
            params![account_id, channel_id, epg],
        )
        .map_err(db_error)?;
        if let Some(id) = channel_id
            .strip_prefix("lineup:")
            .and_then(|s| s.parse::<i64>().ok())
        {
            db.execute(
                "UPDATE live_lineup_channels SET pinned_epg_id=?3
                 WHERE id=?1 AND account_id=?2",
                params![id, account_id, epg],
            )
            .map_err(db_error)?;
        }
        Ok(json!({
            "channel_id": channel_id,
            "epg_id": epg,
            "pinned": true
        }))
    } else {
        db.execute(
            "DELETE FROM live_epg_pins WHERE account_id=?1 AND channel_id=?2",
            params![account_id, channel_id],
        )
        .map_err(db_error)?;
        if let Some(id) = channel_id
            .strip_prefix("lineup:")
            .and_then(|s| s.parse::<i64>().ok())
        {
            db.execute(
                "UPDATE live_lineup_channels SET pinned_epg_id=NULL
                 WHERE id=?1 AND account_id=?2",
                params![id, account_id],
            )
            .map_err(db_error)?;
        }
        Ok(json!({
            "channel_id": channel_id,
            "epg_id": Value::Null,
            "pinned": false
        }))
    }
}

pub(crate) fn pinned_epg_id(
    db: &Connection,
    account_id: i64,
    channel_id: &str,
) -> Result<Option<String>, ApiError> {
    let pin: Option<String> = db
        .query_row(
            "SELECT epg_id FROM live_epg_pins WHERE account_id=?1 AND channel_id=?2",
            params![account_id, channel_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(db_error)?;
    if pin.as_deref().is_some_and(|s| !s.trim().is_empty()) {
        return Ok(pin);
    }
    if let Some(id) = channel_id
        .strip_prefix("lineup:")
        .and_then(|s| s.parse::<i64>().ok())
    {
        let inline: Option<String> = db
            .query_row(
                "SELECT pinned_epg_id FROM live_lineup_channels WHERE id=?1 AND account_id=?2",
                params![id, account_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(db_error)?
            .flatten();
        if inline.as_deref().is_some_and(|s| !s.trim().is_empty()) {
            return Ok(inline);
        }
    }
    Ok(None)
}

fn value_to_program(value: &Value) -> Option<LiveProgram> {
    Some(LiveProgram {
        id: value["id"].as_str()?.into(),
        title: value["title"].as_str()?.into(),
        description: value["description"].as_str().map(str::to_owned),
        start_millis: u64::try_from(value["start"].as_i64()?).ok()?.checked_mul(1000)?,
        end_millis: u64::try_from(value["end"].as_i64()?).ok()?.checked_mul(1000)?,
        new: value["new"].as_bool().unwrap_or(false),
    })
}

fn pin_programmes(
    db: &Connection,
    connections: &[IntegrationConnection],
    preferred_source: &str,
    epg_id: &str,
    from: i64,
    to: i64,
) -> Result<Option<Vec<LiveProgram>>, ApiError> {
    let mut sources: Vec<_> = connections.iter()
        .map(|connection| connection.id.replacen("iptv:", "provider:", 1))
        .collect();
    sources.sort_by_key(|id| id != preferred_source);
    for source in sources {
        if let Some(rows) = crate::provider::stored_schedule(db, &source, epg_id, from, to)? {
            let programs: Vec<_> = rows.iter().filter_map(value_to_program).collect();
            if !programs.is_empty() {
                return Ok(Some(programs));
            }
        }
    }
    let mut stmt = db.prepare_cached(
        "SELECT feed,guide_id FROM public_guide_programme_v1
         WHERE lower(guide_id)=lower(?1) AND stop>?2 AND start<?3
         GROUP BY feed,guide_id LIMIT 2",
    ).map_err(db_error)?;
    let guides = stmt.query_map(params![epg_id, from, to], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    }).map_err(db_error)?.collect::<rusqlite::Result<Vec<_>>>().map_err(db_error)?;
    let [(feed, id)] = guides.as_slice() else { return Ok(None) };
    let rows = crate::provider::public_guide::programmes(db, epg_id, feed, id, 0, from, to)?;
    let programs: Vec<_> = rows.iter().filter_map(value_to_program).collect();
    Ok((!programs.is_empty()).then_some(programs))
}

fn compatible_editions(channel: &str, stream: &str) -> bool {
    let target = matcher::detect_region(channel);
    let raw = matcher::detect_region(stream);
    !(target.east && (raw.west || raw.pacific) || (target.west || target.pacific) && raw.east)
}

fn same_station(channel: &str, candidate: &str) -> bool {
    let target = matcher::detect_region(channel);
    let raw = matcher::detect_region(candidate);
    let name = matcher::normalize_name(channel);
    !name.is_empty()
        && name == matcher::normalize_name(candidate)
        && (target.west || target.pacific) == (raw.west || raw.pacific)
        && matcher::detect_timeshift(channel) == matcher::detect_timeshift(candidate)
}

pub(super) struct GuideBacking {
    pub source: String,
    pub live_id: String,
    epg: Option<String>,
}

pub(super) fn guide_backings(
    db: &Connection,
    account_id: i64,
    channel_name: &str,
    streams: &[lineup::BackingStream],
) -> Result<Vec<GuideBacking>, ApiError> {
    let mut backing = Vec::new();
    for stream in streams {
        let live_id = stream.raw_channel_id.as_str();
        let (source, row) = if let Some(provider) = stream.source_id.strip_prefix("iptv:") {
            let row = db.prepare_cached(
                "SELECT l.name,l.epg_channel_id FROM provider_live l
                 JOIN providers p ON p.id=l.provider_id
                 JOIN provider_ownership o ON o.provider_id=p.id
                 WHERE l.id=?1 AND p.id=?2 AND o.account_id=?3 AND p.enabled=1 AND p.enable_live=1",
            ).map_err(db_error)?
                .query_row(params![live_id, provider, account_id], |r| Ok((r.get::<_, String>(0)?, r.get(1)?)))
                .optional().map_err(db_error)?;
            (format!("provider:{provider}"), row)
        } else {
            let row = db.prepare_cached(
                "SELECT name,epg_id FROM live_source_channel_v1 WHERE source=?1 AND channel_id=?2",
            ).map_err(db_error)?
                .query_row(params![stream.source_id, live_id], |r| Ok((r.get::<_, String>(0)?, r.get(1)?)))
                .optional().map_err(db_error)?;
            (stream.source_id.clone(), row)
        };
        let Some((name, epg)) = row else { continue };
        if !compatible_editions(channel_name, &name) {
            continue;
        }
        backing.push(GuideBacking { source, live_id: live_id.to_owned(), epg });
    }
    Ok(backing)
}

pub(crate) fn resolve_pinned_guide(
    db: &Connection,
    account_id: i64,
    channel_id: &str,
    connections: &[IntegrationConnection],
    preferred_source: &str,
    from: i64,
    to: i64,
) -> Result<Option<(LiveGuide, &'static str)>, ApiError> {
    let Some(epg_id) = pinned_epg_id(db, account_id, channel_id)? else {
        return Ok(None);
    };
    if let Some(programs) = pin_programmes(db, connections, preferred_source, &epg_id, from, to)? {
        return Ok(Some((
            LiveGuide {
                channel_id: channel_id.into(),
                programs,
                availability: Availability::Available,
                reason: None,
            },
            "pinned",
        )));
    }
    Ok(None)
}

pub(super) fn resolve_borrowed_guide(
    db: &Connection,
    account_id: i64,
    channel_id: &str,
    channel_name: &str,
    connections: &[IntegrationConnection],
    primary_epg: Option<&str>,
    backing: &[GuideBacking],
    from: i64,
    to: i64,
) -> Result<Option<(LiveGuide, &'static str)>, ApiError> {
    if backing.is_empty() {
        return Ok(None);
    }
    if let Some(pinned) = resolve_pinned_guide(db, account_id, channel_id, connections, &backing[0].source, from, to)? {
        return Ok(Some(pinned));
    }
    let available = |values: &[Value]| {
        let programs: Vec<_> = values.iter().filter_map(value_to_program).collect();
        (!programs.is_empty()).then(|| LiveGuide {
            channel_id: channel_id.into(),
            programs,
            availability: Availability::Available,
            reason: None,
        })
    };
    for stream in backing {
        if let Some((rows, source)) = crate::provider::public_guide::stream_guide(
            db, &stream.source, &stream.live_id, stream.epg.as_deref(), from, to,
        )? {
            if let Some(guide) = available(&rows) {
                return Ok(Some((guide, source)));
            }
        }
    }
    if let Some(rows) = crate::provider::public_guide::stored(
        db, "epg_janitor", channel_id, None, from, to,
    )? {
        if let Some(guide) = available(&rows) {
            return Ok(Some((guide, "public_guide")));
        }
    }

    if let Some(epg) = primary_epg.filter(|id| !id.trim().is_empty()) {
        for stream in backing {
            if stream.epg.as_ref().is_some_and(|id| id.eq_ignore_ascii_case(epg)) {
                continue;
            }
            if let Some(rows) = crate::provider::stored_schedule(db, &stream.source, epg, from, to)? {
                if let Some(guide) = available(&rows) {
                    return Ok(Some((guide, "borrowed_provider_guide")));
                }
            }
        }
    }

    // Event-slot guide fallback
    let now = util::now();
    if let Some(event_val) = crate::provider::event_guide(channel_id, channel_name, now) {
        let mut programs: Vec<LiveProgram> = event_val["programs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(value_to_program)
            .collect();
        let from_ms = u64::try_from(from.max(0)).unwrap_or(0).saturating_mul(1000);
        let to_ms = if to == i64::MAX {
            u64::MAX
        } else {
            u64::try_from(to.max(0)).unwrap_or(0).saturating_mul(1000)
        };
        programs.retain(|p| p.start_millis < to_ms && p.end_millis > from_ms);
        let empty = programs.is_empty();
        let reason = if event_val["nothing_scheduled"] == true {
            "Nothing scheduled"
        } else {
            "No programme guide for this channel"
        };
        return Ok(Some((
            LiveGuide {
                channel_id: channel_id.into(),
                programs,
                availability: if empty {
                    Availability::Unsupported
                } else {
                    Availability::Available
                },
                reason: empty.then(|| reason.into()),
            },
            "event_name",
        )));
    }

    Ok(None)
}

#[derive(Clone, Debug)]
enum TargetKind {
    Lineup(i64),
    RawProvider(String),
}

struct ScanChannel {
    kind: TargetKind,
    channel_id: String,
    name: String,
    current_epg_id: Option<String>,
    country: Option<String>,
    pinned: bool,
    backing: Vec<GuideBacking>,
}

struct WorkingEpgEntry {
    epg_id: String,
    source: String,
    public_feed: Option<String>,
    match_name: String,
}

fn load_working_epg_pool(
    db: &Connection,
    account_id: i64,
    now: i64,
    until: i64,
) -> Result<Vec<WorkingEpgEntry>, ApiError> {
    let mut entries = Vec::new();
    let mut seen = HashSet::new();

    // 1. Working provider_schedule_v1 entries across all enabled providers
    let mut live_names: HashMap<(i64, String), String> = HashMap::new();
    let mut ln_stmt = db
        .prepare(
            "SELECT l.provider_id, l.epg_channel_id, l.name
             FROM provider_live l
             JOIN providers p ON p.id=l.provider_id
             JOIN provider_ownership o ON o.provider_id=p.id
             WHERE o.account_id=?1 AND p.enabled=1 AND p.enable_live=1
               AND l.epg_channel_id IS NOT NULL AND trim(l.epg_channel_id) != ''",
        )
        .map_err(db_error)?;
    for row in ln_stmt
        .query_map([account_id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .map_err(db_error)?
    {
        let (pid, epg_id, name) = row.map_err(db_error)?;
        live_names
            .entry((pid, epg_id.to_ascii_lowercase()))
            .or_insert(name);
    }

    let mut p_stmt = db
        .prepare(
            "SELECT DISTINCT s.provider_id, s.epg_id
             FROM provider_schedule_v1 s
             JOIN providers p ON p.id=s.provider_id
             JOIN provider_ownership o ON o.provider_id=p.id
             WHERE o.account_id=?1 AND p.enabled=1 AND p.enable_live=1
               AND s.stop>?2 AND s.start<?3
             ORDER BY s.provider_id, s.epg_id",
        )
        .map_err(db_error)?;
    for row in p_stmt
        .query_map(params![account_id, now, until], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })
        .map_err(db_error)?
    {
        let (provider_id, epg_id) = row.map_err(db_error)?;
        let lower_epg = epg_id.to_ascii_lowercase();
        let name = live_names
            .get(&(provider_id, lower_epg.clone()))
            .cloned()
            .unwrap_or_else(|| epg_id.clone());
        let key = (format!("provider:{provider_id}"), lower_epg, name.to_ascii_lowercase());
        if seen.insert(key) {
            entries.push(WorkingEpgEntry {
                epg_id,
                source: format!("provider:{provider_id}"),
                public_feed: None,
                match_name: name,
            });
        }
    }

    // 2. Working live_source_schedule_v1 entries owned by account
    let mut s_stmt = db
        .prepare(
            "SELECT DISTINCT s.source, s.epg_id, COALESCE(c.name, s.epg_id)
             FROM live_source_schedule_v1 s
             LEFT JOIN live_source_channel_v1 c ON c.source=s.source AND lower(c.epg_id)=lower(s.epg_id)
             WHERE s.stop>?1 AND s.start<?2
               AND (
                   (s.source LIKE 'm3u:%' AND CAST(substr(s.source,5) AS INTEGER) IN
                       (SELECT id FROM engine_m3u_connections WHERE account_id=?3 AND enabled=1))
                   OR (s.source LIKE 'xtream:%' AND CAST(substr(s.source,8) AS INTEGER) IN
                       (SELECT id FROM engine_xtream_connections WHERE account_id=?3 AND enabled=1))
               )",
        )
        .map_err(db_error)?;
    for row in s_stmt
        .query_map(params![now, until, account_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .map_err(db_error)?
    {
        let (source, epg_id, name) = row.map_err(db_error)?;
        let key = (source.clone(), epg_id.to_ascii_lowercase(), name.to_ascii_lowercase());
        if seen.insert(key) {
            entries.push(WorkingEpgEntry {
                epg_id,
                source,
                public_feed: None,
                match_name: name,
            });
        }
    }

    // 3. Working public_guide entries with real programmes in the next 24h
    let mut pub_stmt = db
        .prepare(
            "SELECT c.feed, c.guide_id, c.names
             FROM public_guide_channel_v1 c
             WHERE EXISTS(
                 SELECT 1 FROM public_guide_programme_v1 p
                 WHERE p.feed=c.feed AND p.guide_id=c.guide_id AND p.stop>?1 AND p.start<?2
             )",
        )
        .map_err(db_error)?;
    for row in pub_stmt
        .query_map(params![now, until], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .map_err(db_error)?
    {
        let (feed, guide_id, names_json) = row.map_err(db_error)?;
        let names: Vec<String> = serde_json::from_str(&names_json).unwrap_or_default();
        let display_names: Vec<String> = if names.is_empty() {
            vec![guide_id.clone()]
        } else {
            names
        };
        for name in display_names {
            let key = (format!("public:{feed}"), guide_id.to_ascii_lowercase(), name.to_ascii_lowercase());
            if seen.insert(key) {
                entries.push(WorkingEpgEntry {
                    epg_id: guide_id.clone(),
                    source: format!("public:{feed}"),
                    public_feed: Some(feed.clone()),
                    match_name: name,
                });
            }
        }
    }

    Ok(entries)
}


pub(crate) fn scan_and_heal(
    db: &mut Connection,
    account_id: i64,
    connections: &[IntegrationConnection],
    apply: bool,
) -> Result<EpgHealReport, ApiError> {
    let now = util::now();
    let until = now + HEAL_WINDOW_SECONDS;
    let settings = categories::get_settings(db, account_id)?;
    let allowed: HashSet<_> = connections.iter().map(|c| c.id.replacen("iptv:", "provider:", 1)).collect();

    let mut targets: Vec<ScanChannel> = Vec::new();
    if settings.mode == "lineup" {
        if let Some(ref lineup_id) = settings.active_lineup_id {
            let preset_country = crate::engine_v3::live::lineup_presets::find_preset(lineup_id)
                .map(|p| p.country.clone());
            let mut stmt = db.prepare(
                "SELECT ch.id, ch.channel_name, ch.epg_id, ch.pinned_epg_id, b.source_id, b.raw_channel_id,
                        COALESCE(l.name,c.name), COALESCE(l.epg_channel_id,c.epg_id)
                 FROM live_lineup_channels ch
                 JOIN live_lineup_channel_streams b ON b.channel_id=ch.id
                 LEFT JOIN provider_live l ON l.id=b.raw_channel_id AND 'iptv:'||l.provider_id=b.source_id
                 LEFT JOIN live_source_channel_v1 c ON c.source=b.source_id AND c.channel_id=b.raw_channel_id
                 WHERE ch.account_id=?1 AND (ch.lineup_id=?2 OR ch.lineup_id LIKE 'custom:%')
                   AND (l.id IS NOT NULL OR c.channel_id IS NOT NULL)
                 ORDER BY ch.sort_order, ch.channel_number, ch.id",
            ).map_err(db_error)?;
            for row in stmt.query_map(params![account_id, lineup_id], |r| Ok((
                r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?, r.get::<_, String>(4)?, r.get::<_, String>(5)?,
                r.get::<_, String>(6)?, r.get::<_, Option<String>>(7)?,
            ))).map_err(db_error)? {
                let (id, name, epg_id, pin, source, live_id, raw_name, epg) = row.map_err(db_error)?;
                let source = source.replacen("iptv:", "provider:", 1);
                if !allowed.contains(&source) || !compatible_editions(&name, &raw_name) {
                    continue;
                }
                let channel_id = format!("lineup:{id}");
                if targets.last().is_none_or(|ch| ch.channel_id != channel_id) {
                    targets.push(ScanChannel {
                        kind: TargetKind::Lineup(id),
                        channel_id,
                        name,
                        current_epg_id: epg_id,
                        country: preset_country.clone(),
                        pinned: pin.is_some(),
                        backing: Vec::new(),
                    });
                }
                if let Some(ch) = targets.last_mut() {
                    ch.backing.push(GuideBacking { source, live_id, epg });
                }
            }
        }
    }

    if settings.mode != "lineup" {
        let mut stmt = db
            .prepare(
                "SELECT l.id, l.name, l.epg_channel_id, l.category, 'provider:'||l.provider_id
                 FROM provider_live l
                 JOIN providers p ON p.id=l.provider_id
                 JOIN provider_ownership o ON o.provider_id=p.id
                 WHERE o.account_id=?1 AND p.enabled=1 AND p.enable_live=1
                 ORDER BY l.provider_id, l.ordinal, l.id",
            )
            .map_err(db_error)?;
        for row in stmt
            .query_map([account_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })
            .map_err(db_error)?
        {
            let (id, name, epg_id, cat, source) = row.map_err(db_error)?;
            if !allowed.contains(&source) {
                continue;
            }
            let country = matcher::detect_stream_country(&name)
                .or_else(|| cat.as_deref().and_then(matcher::detect_category_country))
                .map(str::to_owned);
            targets.push(ScanChannel {
                kind: TargetKind::RawProvider(id.clone()),
                pinned: false,
                backing: vec![GuideBacking { source, live_id: id.clone(), epg: epg_id.clone() }],
                channel_id: id,
                name,
                current_epg_id: epg_id,
                country,
            });
        }
    }

    let mut pool = load_working_epg_pool(db, account_id, now, until)?;
    pool.retain(|e| e.public_feed.is_some() || allowed.contains(&e.source));
    let working_epg_ids: HashSet<_> = pool
        .iter()
        .map(|e| (e.source.as_str(), e.epg_id.to_ascii_lowercase()))
        .collect();
    let pinned_channels: HashSet<String> = db
        .prepare("SELECT channel_id FROM live_epg_pins WHERE account_id=?1")
        .map_err(db_error)?
        .query_map([account_id], |r| r.get::<_, String>(0))
        .map_err(db_error)?
        .collect::<rusqlite::Result<HashSet<_>>>()
        .map_err(db_error)?;
    let working_public: HashMap<String, String> = db
        .prepare(
            "SELECT m.live_id,m.source FROM public_guide_match_v2 m
             WHERE EXISTS(SELECT 1 FROM public_guide_programme_v1 p
                WHERE p.feed=m.feed AND p.guide_id=m.guide_id
                  AND p.stop>(?1-m.shift_seconds) AND p.start<(?2-m.shift_seconds))",
        )
        .map_err(db_error)?
        .query_map(params![now, until], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(db_error)?
        .collect::<rusqlite::Result<_>>()
        .map_err(db_error)?;
    let candidates: Vec<StreamCandidate> = pool
        .iter()
        .enumerate()
        .map(|(i, e)| StreamCandidate {
            source_id: e.source.clone(),
            raw_channel_id: i.to_string(),
            name: e.match_name.clone(),
            category_name: None,
            logo_url: None,
            epg_id: Some(e.epg_id.clone()),
        })
        .collect();
    let index = if candidates.is_empty() {
        None
    } else {
        Some(MatcherIndex::build(&candidates))
    };

    let scanned = targets.len();
    let mut missing_before = 0usize;
    let mut healed = 0usize;
    let mut samples: Vec<EpgHealSample> = Vec::new();
    let mut updates: Vec<(TargetKind, String, String, Option<String>)> = Vec::new();

    for ch in &targets {
        if ch.pinned || pinned_channels.contains(&ch.channel_id) {
            continue;
        }
        let available = ch.backing.iter().any(|stream| {
            working_public.get(&stream.live_id).is_some_and(|s| s == &stream.source || s == "epg_janitor")
                || stream.epg.iter().chain(&ch.current_epg_id).any(|epg| {
                    working_epg_ids.contains(&(stream.source.as_str(), epg.trim().to_ascii_lowercase()))
                })
        });
        if available || working_public.get(&ch.channel_id).is_some_and(|s| s == "epg_janitor") {
            continue;
        }
        missing_before += 1;

        let Some(ref idx) = index else {
            continue;
        };
        let matches = idx.match_channel(
            &ch.name,
            None,
            &[],
            ch.country.as_deref(),
            Sensitivity::Balanced,
        );
        let mut safe = matches.iter().filter(|candidate| {
            let entry = &pool[candidate.candidate_index];
            (entry.public_feed.is_some() || ch.backing.iter().any(|s| s.source == entry.source))
                && same_station(&ch.name, &entry.match_name)
        });
        let Some(best) = safe.next() else { continue };
        let entry = &pool[best.candidate_index];
        if safe.any(|other| !pool[other.candidate_index].epg_id.eq_ignore_ascii_case(&entry.epg_id)) {
            continue;
        }
        healed += 1;
        if samples.len() < 100 {
            samples.push(EpgHealSample {
                channel_id: ch.channel_id.clone(),
                channel_name: ch.name.clone(),
                old_epg_id: ch.current_epg_id.clone(),
                epg_id: entry.epg_id.clone(),
                new_epg_id: entry.epg_id.clone(),
                source: entry.source.clone(),
                method: best.method.into(),
                score: best.score,
            });
        }
        if apply {
            updates.push((
                ch.kind.clone(),
                ch.channel_id.clone(),
                entry.epg_id.clone(),
                entry.public_feed.clone(),
            ));
        }
    }

    if apply && !updates.is_empty() {
        let tx = db.transaction().map_err(db_error)?;
        for (kind, channel_id, new_epg_id, public_feed) in updates {
            match kind {
                TargetKind::Lineup(row_id) => {
                    tx.execute(
                        "UPDATE live_lineup_channels SET epg_id=?3
                         WHERE id=?1 AND account_id=?2 AND pinned_epg_id IS NULL",
                        params![row_id, account_id, new_epg_id],
                    )
                    .map_err(db_error)?;
                    if let Some(feed) = public_feed {
                        tx.execute(
                            "INSERT OR REPLACE INTO public_guide_match_v2(live_id, source, feed, guide_id, shift_seconds)
                             VALUES(?1, 'epg_janitor', ?2, ?3, 0)",
                            params![channel_id, feed, new_epg_id],
                        )
                        .map_err(db_error)?;
                    }
                }
                TargetKind::RawProvider(raw_id) => {
                    if let Some(feed) = public_feed {
                        tx.execute(
                            "INSERT OR REPLACE INTO public_guide_match_v2(live_id, source, feed, guide_id, shift_seconds)
                             VALUES(?1, 'epg_janitor', ?2, ?3, 0)",
                            params![raw_id, feed, new_epg_id],
                        )
                        .map_err(db_error)?;
                    } else {
                        tx.execute(
                            "UPDATE provider_live SET epg_channel_id=?2 WHERE id=?1",
                            params![raw_id, new_epg_id],
                        )
                        .map_err(db_error)?;
                    }
                }
            }
        }
        tx.commit().map_err(db_error)?;
    }

    Ok(EpgHealReport {
        scanned,
        missing_before,
        healed,
        remaining_missing: missing_before.saturating_sub(healed),
        samples,
    })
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
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS auth_accounts(id INTEGER PRIMARY KEY);
             CREATE TABLE IF NOT EXISTS provider_ownership(
                 provider_id INTEGER PRIMARY KEY,
                 account_id INTEGER NOT NULL
             );
             INSERT INTO auth_accounts(id) VALUES(1);
             INSERT INTO providers(id,name,url,username,password,enabled,enable_live,enable_movies,enable_series)
               VALUES(10,'Provider A','https://a.example','u','p',1,1,0,0);
             INSERT INTO provider_ownership(provider_id,account_id) VALUES(10,1);",
        )
        .unwrap();
        db
    }

    fn insert_channel(db: &Connection, id: &str, name: &str, epg: Option<&str>) {
        db.execute(
            "INSERT INTO provider_live(id,provider_id,stream_id,name,epg_channel_id)
             VALUES(?1,10,?2,?3,?4)",
            params![id, id, name, epg],
        )
        .unwrap();
    }

    fn schedule(db: &Connection, epg: &str, title: &str, start: i64, stop: i64) {
        db.execute(
            "INSERT INTO provider_schedule_v1(provider_id,epg_id,start,stop,title,description)
             VALUES(10,?1,?2,?3,?4,NULL)",
            params![epg, start, stop, title],
        )
        .unwrap();
    }

    #[test]
    fn pin_overrides_channel_epg_and_can_be_cleared() {
        let db = test_db();
        insert_channel(&db, "iptv:10:1", "CNN", None);
        let now = util::now();
        schedule(&db, "pin.epg", "Pinned Show", now - 100, now + 3600);

        let response = set_pin(&db, 1, "iptv:10:1", Some("pin.epg")).unwrap();
        assert_eq!(response["pinned"], true);
        assert_eq!(pinned_epg_id(&db, 1, "iptv:10:1").unwrap().as_deref(), Some("pin.epg"));
        let connections = super::super::configuration::connections(&db, 1, 1).unwrap();
        let (guide, source) = resolve_pinned_guide(&db, 1, "iptv:10:1", &connections, "provider:10", now - 3600, now + 7200)
            .unwrap()
            .expect("pinned guide");
        assert_eq!(source, "pinned");
        assert_eq!(guide.programs.len(), 1);
        assert_eq!(guide.programs[0].title, "Pinned Show");

        set_pin(&db, 1, "iptv:10:1", None).unwrap();
        assert_eq!(pinned_epg_id(&db, 1, "iptv:10:1").unwrap(), None);
        assert!(resolve_pinned_guide(&db, 1, "iptv:10:1", &connections, "provider:10", now - 3600, now + 7200)
            .unwrap()
            .is_none());
    }

    #[test]
    fn heal_fills_missing_epg_and_never_overwrites_pins() {
        let mut db = test_db();
        insert_channel(&db, "iptv:10:1", "CNN", None);
        insert_channel(&db, "iptv:10:2", "CNN HD", Some("cnn.us"));
        insert_channel(&db, "iptv:10:3", "Pinned", None);
        let now = util::now();
        schedule(&db, "cnn.us", "News Hour", now - 100, now + 3600);
        schedule(&db, "pin.epg", "Pinned Show", now - 100, now + 3600);
        set_pin(&db, 1, "iptv:10:3", Some("pin.epg")).unwrap();

        let connections = super::super::configuration::connections(&db, 1, 1).unwrap();
        let preview = scan_and_heal(&mut db, 1, &connections, false).unwrap();
        assert_eq!(preview.scanned, 3);
        assert_eq!(preview.missing_before, 1);
        assert_eq!(preview.healed, 1);
        assert_eq!(preview.remaining_missing, 0);
        let sample = preview.samples.first().expect("heal sample");
        assert_eq!(sample.channel_id, "iptv:10:1");
        assert_eq!(sample.new_epg_id, "cnn.us");

        let applied = scan_and_heal(&mut db, 1, &connections, true).unwrap();
        assert_eq!(applied.healed, 1);
        let healed: Option<String> = db
            .query_row("SELECT epg_channel_id FROM provider_live WHERE id='iptv:10:1'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(healed.as_deref(), Some("cnn.us"));
        let pinned_raw: Option<String> = db
            .query_row("SELECT epg_channel_id FROM provider_live WHERE id='iptv:10:3'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(pinned_raw, None);
        assert_eq!(pinned_epg_id(&db, 1, "iptv:10:3").unwrap().as_deref(), Some("pin.epg"));
    }
}
