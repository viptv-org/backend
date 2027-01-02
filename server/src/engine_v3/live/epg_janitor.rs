use super::*;
use crate::engine_v3::live::categories;
use crate::engine_v3::live::matcher;
use serde::{Deserialize, Serialize};

const HEAL_WINDOW_SECONDS: i64 = 24 * 60 * 60;
mod us_repairs;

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

pub(super) struct GuideBacking {
    pub source: String,
    pub live_id: String,
    epg: Option<String>,
    pub compatible: bool,
    name: String,
    group: Option<String>,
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
                "SELECT l.name,l.epg_channel_id,l.category FROM provider_live l
                 JOIN providers p ON p.id=l.provider_id
                 JOIN provider_ownership o ON o.provider_id=p.id
                 WHERE l.id=?1 AND p.id=?2 AND o.account_id=?3 AND p.enabled=1 AND p.enable_live=1",
            ).map_err(db_error)?
                .query_row(params![live_id, provider, account_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?)))
                .optional().map_err(db_error)?;
            (format!("provider:{provider}"), row)
        } else {
            let row = db.prepare_cached(
                "SELECT name,epg_id,group_name FROM live_source_channel_v1 WHERE source=?1 AND channel_id=?2",
            ).map_err(db_error)?
                .query_row(params![stream.source_id, live_id], |r| Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?)))
                .optional().map_err(db_error)?;
            (stream.source_id.clone(), row)
        };
        let Some((name, epg, group)) = row else { continue };
        backing.push(GuideBacking {
            source,
            live_id: live_id.to_owned(),
            epg,
            compatible: compatible_editions(channel_name, &name),
            name,
            group,
        });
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

fn verified_lineup_schedule(
    db: &Connection,
    source: &str,
    epg: &str,
    channel_name: &str,
) -> Result<bool, ApiError> {
    const MAX_NAMES: i64 = 16;
    let Some(station) = matcher::guide_station(channel_name) else { return Ok(false) };
    let (sql, key) = match source.strip_prefix("provider:") {
        Some(id) => (
            "SELECT DISTINCT name,category FROM provider_live
             WHERE provider_id=?1 AND lower(epg_channel_id)=lower(?2) LIMIT ?3",
            id,
        ),
        None => (
            "SELECT DISTINCT name,group_name FROM live_source_channel_v1
             WHERE source=?1 AND lower(epg_id)=lower(?2) LIMIT ?3",
            source,
        ),
    };
    let mut stmt = db.prepare_cached(sql).map_err(db_error)?;
    let mut rows = stmt.query(params![key, epg, MAX_NAMES + 1]).map_err(db_error)?;
    let mut market = Market::default();
    market.include_channel(channel_name, None, Some(epg));
    let mut count = 0;
    while let Some(row) = rows.next().map_err(db_error)? {
        let name: String = row.get(0).map_err(db_error)?;
        let group: Option<String> = row.get(1).map_err(db_error)?;
        count += 1;
        if count > MAX_NAMES || matcher::guide_station(&name).as_deref() != Some(station.as_str()) {
            return Ok(false);
        }
        market.include_channel(&name, group.as_deref(), Some(epg));
    }
    Ok(!market.conflicting && (count > 0 || matcher::guide_station(&epg.replace('.', " ")).as_deref() == Some(station.as_str())))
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
    let compatible = backing.iter().filter(|stream| stream.compatible);
    if compatible.clone().next().is_none() {
        return Ok(None);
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
    for stream in compatible.clone() {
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
        if us_repairs::current(db, channel_id, backing)? {
            if let Some(guide) = available(&rows) {
                return Ok(Some((guide, "public_guide")));
            }
        }
    }

    if let Some(epg) = primary_epg.filter(|id| channel_id.starts_with("lineup:") && !id.trim().is_empty()) {
        for stream in compatible {
            if stream.epg.as_ref().is_some_and(|id| id.eq_ignore_ascii_case(epg)) {
                continue;
            }
            if let Some(rows) = crate::provider::stored_schedule(db, &stream.source, epg, from, to)? {
                if verified_lineup_schedule(db, &stream.source, epg, channel_name)? {
                    let Some(guide) = available(&rows) else { continue };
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

#[derive(Default)]
struct Market {
    country: Option<String>,
    conflicting: bool,
}

impl Market {
    fn include(&mut self, hint: Option<&str>) {
        if let Some(country) = hint {
            let current = self.country.get_or_insert_with(|| country.to_owned());
            self.conflicting |= !current.eq_ignore_ascii_case(country);
        }
    }

    fn include_channel(&mut self, name: &str, group: Option<&str>, epg: Option<&str>) {
        self.include(matcher::detect_stream_country(name));
        self.include(matcher::strip_trailing_country(name).map(|(_, country)| country));
        self.include(group.and_then(matcher::detect_category_country));
        self.include(epg.and_then(live_match::guide_country).as_deref());
    }

    fn compatible(&self, other: &Self) -> bool {
        !self.conflicting && !other.conflicting && self.country.as_ref().zip(other.country.as_ref())
            .is_none_or(|(left, right)| left.eq_ignore_ascii_case(right))
    }
}

struct ScanChannel {
    kind: TargetKind,
    channel_id: String,
    name: String,
    current_epg_id: Option<String>,
    market: Market,
    pinned: bool,
    us_preset: bool,
    backing: Vec<GuideBacking>,
}

struct WorkingEpgEntry {
    epg_id: String,
    source: String,
    public_feed: Option<String>,
    market: Market,
    station: Option<String>,
}

fn public_station(feed: &str, epg_id: &str, names_json: &str) -> Option<(String, Market)> {
    let names: Vec<String> = serde_json::from_str(names_json).ok()?;
    let station = matcher::guide_station(names.first()?)?;
    let mut market = Market::default();
    if let Some((_, region)) = feed.rsplit_once('/') {
        market.include(live_match::guide_country(&format!("feed.{region}")).as_deref());
    }
    for name in &names {
        if matcher::guide_station(name)? != station {
            return None;
        }
        market.include_channel(name, None, Some(epg_id));
    }
    Some((station, market))
}

pub(crate) fn restore_public_repairs(db: &Connection) -> rusqlite::Result<()> {
    let tx = db.unchecked_transaction()?;
    revalidate_public_repairs(&tx)?;
    tx.commit()
}

pub(crate) fn wanted_repair_guides(db: &Connection) -> rusqlite::Result<HashSet<(String, String)>> {
    Ok(us_repairs::candidates(db)?.into_values().map(|c| (c.feed, c.guide)).collect())
}

pub(crate) fn revalidate_public_repairs(db: &Connection) -> rusqlite::Result<HashSet<(String, String)>> {
    let candidates = us_repairs::candidates(db)?;
    let wanted = candidates.values().map(|choice| (choice.feed.clone(), choice.guide.clone())).collect();
    if !db.query_row("SELECT EXISTS(SELECT 1 FROM public_guide_match_v2 WHERE source='epg_janitor')",
        [], |r| r.get::<_, bool>(0))? {
        return Ok(wanted);
    }
    let mut stmt = db.prepare(
        "SELECT m.live_id,m.feed,m.guide_id,c.names,COALESCE(l.name,ch.channel_name),l.category,
                COALESCE(l.epg_channel_id,ch.epg_id),ch.lineup_id,
                CASE WHEN l.id IS NOT NULL THEN 'provider:'||l.provider_id ELSE 'epg_janitor' END AS origin,
                COALESCE(o.account_id,ch.account_id) AS owner,
                r.live_id IS NULL OR (r.account_id=COALESCE(o.account_id,ch.account_id) AND
                    r.source=CASE WHEN l.id IS NOT NULL THEN 'provider:'||l.provider_id ELSE 'epg_janitor' END AND
                    r.epg_id IS COALESCE(l.epg_channel_id,ch.epg_id))
         FROM public_guide_match_v2 m
         LEFT JOIN public_guide_channel_v1 c ON c.feed=m.feed AND c.guide_id=m.guide_id AND c.scheduled=1 AND m.shift_seconds=0
         LEFT JOIN provider_live l ON l.id=m.live_id
         LEFT JOIN providers p ON p.id=l.provider_id AND p.enabled=1 AND p.enable_live=1
         LEFT JOIN provider_ownership o ON o.provider_id=p.id
         LEFT JOIN live_lineup_channels ch ON l.id IS NULL AND m.live_id LIKE 'lineup:%'
            AND ch.id=CAST(substr(m.live_id,8) AS INTEGER) AND m.live_id='lineup:'||ch.id
         LEFT JOIN public_guide_repair_v1 r ON r.live_id=m.live_id
         WHERE m.source='epg_janitor'",
    )?;
    let mut rows = stmt.query([])?;
    let mut stale = Vec::new();
    let mut retained = Vec::new();
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let names: Option<String> = row.get(3)?;
        let name: Option<String> = row.get(4)?;
        let group: Option<String> = row.get(5)?;
        let epg: Option<String> = row.get(6)?;
        let lineup: Option<String> = row.get(7)?;
        let source: String = row.get(8)?;
        let owner: Option<i64> = row.get(9)?;
        let unchanged: Option<bool> = row.get(10)?;
        let (Some(names), Some(name), Some(account), Some(true)) = (names, name, owner, unchanged) else {
            stale.push(id);
            continue;
        };
        let mut market = Market::default();
        if let Some(preset) = lineup.as_deref().and_then(lineup_presets::find_preset) {
            market.include(Some(&preset.country));
        }
        market.include_channel(&name, group.as_deref(), epg.as_deref());
        let feed: String = row.get(1)?;
        let guide_id: String = row.get(2)?;
        let keep = if let Some((station, region)) = public_station(&feed, &guide_id, &names) {
            let exact = matcher::guide_station(&name).as_deref() == Some(station.as_str());
            let reviewed = candidates.get(&id).is_some_and(|c| {
                c.feed == feed && c.guide == guide_id && c.station == station
            });
            let saved_us = lineup.as_deref() == Some(us_repairs::PRESET)
                && lineup_presets::find_preset(us_repairs::PRESET).is_some_and(|p| {
                    p.categories.iter().any(|c| c.channels.iter().any(|s| s.name == name))
                });
            market.compatible(&region) && (reviewed || (exact && (!saved_us
                || us_repairs::existing_private_backing(db, account, &id, &name)?)))
        } else {
            false
        };
        if keep {
            retained.push((id, source, account, epg, name, group));
        } else {
            stale.push(id);
        }
    }
    let mut remove = db.prepare("DELETE FROM public_guide_match_v2 WHERE live_id=?1 AND source='epg_janitor'")?;
    for id in stale {
        remove.execute([id])?;
    }
    let mut remember = db.prepare(
        "INSERT OR IGNORE INTO public_guide_repair_v1(live_id,source,account_id,epg_id) VALUES(?1,?2,?3,?4)",
    )?;
    let mut bind = db.prepare(
        "INSERT OR IGNORE INTO public_guide_station_v1(live_id,source,name,epg_id,group_name)
         VALUES(?1,?2,?3,?4,?5)",
    )?;
    for (id, source, account, epg, name, group) in retained {
        remember.execute(params![id, source, account, epg])?;
        if source.starts_with("provider:") {
            bind.execute(params![id, source, name, epg, group])?;
        }
    }
    Ok(wanted)
}

fn load_working_epg_pool(
    db: &Connection,
    account_id: i64,
    now: i64,
    until: i64,
) -> Result<Vec<WorkingEpgEntry>, ApiError> {
    let mut entries: HashMap<(String, String), WorkingEpgEntry> = HashMap::new();
    let mut schedules = db.prepare(
        "SELECT 'provider:'||s.provider_id,s.epg_id,l.name,l.category
         FROM (SELECT DISTINCT s.provider_id,s.epg_id FROM provider_schedule_v1 s
               JOIN providers p ON p.id=s.provider_id
               JOIN provider_ownership o ON o.provider_id=p.id
               WHERE o.account_id=?1 AND p.enabled=1 AND p.enable_live=1
                 AND s.stop>?2 AND s.start<?3) s
         LEFT JOIN provider_live l ON l.provider_id=s.provider_id AND lower(l.epg_channel_id)=lower(s.epg_id)
         UNION ALL
         SELECT s.source,s.epg_id,c.name,c.group_name
         FROM (SELECT DISTINCT source,epg_id FROM live_source_schedule_v1
               WHERE stop>?2 AND start<?3 AND source IN (
                 SELECT 'xtream:'||id FROM engine_xtream_connections WHERE account_id=?1 AND enabled=1
                 UNION ALL SELECT 'm3u:'||id FROM engine_m3u_connections WHERE account_id=?1 AND enabled=1
               )) s
         LEFT JOIN live_source_channel_v1 c ON c.source=s.source AND lower(c.epg_id)=lower(s.epg_id)",
    ).map_err(db_error)?;
    for row in schedules.query_map(params![account_id, now, until], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?, r.get::<_, Option<String>>(3)?))
    }).map_err(db_error)? {
        let (source, epg_id, name, group) = row.map_err(db_error)?;
        let match_name = name.unwrap_or_else(|| epg_id.replace('.', " "));
        let station = matcher::guide_station(&match_name);
        let entry = entries.entry((source.clone(), epg_id.to_ascii_lowercase())).or_insert_with(|| WorkingEpgEntry {
            source, epg_id: epg_id.clone(), market: Market::default(), station: station.clone(), public_feed: None,
        });
        entry.market.include_channel(&match_name, group.as_deref(), Some(&epg_id));
        if entry.station != station {
            entry.station = None;
        }
    }
    let mut public = db.prepare(
        "SELECT c.feed,c.guide_id,c.names FROM public_guide_channel_v1 c
         WHERE c.scheduled=1 AND EXISTS(SELECT 1 FROM public_guide_programme_v1 p
            WHERE p.feed=c.feed AND p.guide_id=c.guide_id AND p.stop>?1 AND p.start<?2)",
    ).map_err(db_error)?;
    for row in public.query_map(params![now, until], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
    }).map_err(db_error)? {
        let (feed, epg_id, names_json) = row.map_err(db_error)?;
        let Some((station, market)) = public_station(&feed, &epg_id, &names_json) else { continue };
        let source = format!("public:{feed}");
        entries.insert((source.clone(), epg_id.clone()), WorkingEpgEntry {
            source, epg_id, market, station: Some(station), public_feed: Some(feed),
        });
    }
    Ok(entries.into_values().collect())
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
                        COALESCE(l.name,c.name), COALESCE(l.epg_channel_id,c.epg_id), COALESCE(l.category,c.group_name),
                        ch.lineup_id LIKE 'custom:%'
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
                r.get::<_, String>(6)?, r.get::<_, Option<String>>(7)?, r.get::<_, Option<String>>(8)?,
                r.get::<_, bool>(9)?,
            ))).map_err(db_error)? {
                let (id, name, epg_id, pin, source, live_id, raw_name, epg, group, custom) = row.map_err(db_error)?;
                let source = source.replacen("iptv:", "provider:", 1);
                if !allowed.contains(&source) || !compatible_editions(&name, &raw_name) {
                    continue;
                }
                let channel_id = format!("lineup:{id}");
                if targets.last().is_none_or(|ch| ch.channel_id != channel_id) {
                    let mut market = Market::default();
                    if !custom {
                        market.include(preset_country.as_deref());
                    }
                    market.include_channel(&name, None, epg_id.as_deref());
                    targets.push(ScanChannel {
                        kind: TargetKind::Lineup(id),
                        channel_id,
                        name,
                        current_epg_id: epg_id,
                        market,
                        pinned: pin.is_some(),
                        us_preset: !custom && lineup_id == us_repairs::PRESET,
                        backing: Vec::new(),
                    });
                }
                if let Some(ch) = targets.last_mut() {
                    ch.market.include_channel(&raw_name, group.as_deref(), epg.as_deref());
                    ch.backing.push(GuideBacking { source, live_id, epg, compatible: true, name: raw_name, group });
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
            let mut market = Market::default();
            market.include_channel(&name, cat.as_deref(), epg_id.as_deref());
            targets.push(ScanChannel {
                kind: TargetKind::RawProvider(id.clone()),
                pinned: false,
                us_preset: false,
                backing: vec![GuideBacking { source, live_id: id.clone(), epg: epg_id.clone(), compatible: true, name: name.clone(), group: cat }],
                channel_id: id,
                name,
                current_epg_id: epg_id,
                market,
            });
        }
    }

    let reviewed = us_repairs::candidates(db).map_err(db_error)?;
    let mut pool = load_working_epg_pool(db, account_id, now, until)?;
    pool.retain(|e| e.public_feed.is_some() || allowed.contains(&e.source));
    let working_epgs: HashMap<_, _> = pool
        .iter()
        .map(|e| ((e.source.as_str(), e.epg_id.to_ascii_lowercase()), e))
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
    let mut index: HashMap<&str, Vec<&WorkingEpgEntry>> = HashMap::new();
    for entry in &pool {
        if let Some(station) = &entry.station {
            index.entry(station).or_default().push(entry);
        }
    }

    let scanned = targets.len();
    let mut missing_before = 0usize;
    let mut healed = 0usize;
    let mut samples: Vec<EpgHealSample> = Vec::new();
    let mut updates: Vec<(TargetKind, String, String, Option<String>)> = Vec::new();

    for ch in &targets {
        if ch.pinned || pinned_channels.contains(&ch.channel_id) {
            continue;
        }
        let station = matcher::guide_station(&ch.name);
        let available = ch.backing.iter().any(|stream| {
            let working = |id: &String| working_epgs.get(&(stream.source.as_str(), id.trim().to_ascii_lowercase()));
            working_public.get(&stream.live_id).is_some_and(|s| s == &stream.source || s == "epg_janitor")
                || stream.epg.as_ref().and_then(working).is_some()
                || ch.current_epg_id.as_ref().and_then(working).is_some_and(|entry| {
                    station.is_some() && station == entry.station && ch.market.compatible(&entry.market)
                })
        });
        if available || (working_public.get(&ch.channel_id).is_some_and(|s| s == "epg_janitor")
            && us_repairs::current(db, &ch.channel_id, &ch.backing)?) {
            continue;
        }
        missing_before += 1;

        let Some(station) = station else { continue };
        let exact = index.get(station.as_str()).into_iter().flatten().copied();
        let matched = reviewed.get(&ch.channel_id).filter(|c| {
            ch.backing.iter().any(|s| c.sources.contains(&s.source))
        });
        let alternative = matched.filter(|c| c.station != station).into_iter().flat_map(|c| {
            index.get(c.station.as_str()).into_iter().flatten().copied().filter(move |entry| {
                entry.public_feed.as_ref() == Some(&c.feed) && entry.epg_id == c.guide
            })
        });
        let mut safe = exact.chain(alternative).filter(|entry| {
            if ch.us_preset && entry.public_feed.is_some() {
                return matched.is_some_and(|c| entry.public_feed.as_ref() == Some(&c.feed) && entry.epg_id == c.guide);
            }
            ch.market.compatible(&entry.market)
                && (entry.public_feed.is_some() || ch.backing.iter().any(|s| s.source == entry.source))
        });
        let Some(entry) = safe.next() else { continue };
        if safe.next().is_some() {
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
                method: if entry.station.as_ref() == Some(&station) { "exact" } else { "alias" }.into(),
                score: 100,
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
        let mut changed_providers = HashSet::new();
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
                        let provider = tx.query_row(
                            "UPDATE provider_live SET epg_channel_id=?2
                             WHERE id=?1 AND epg_channel_id IS NOT ?2 RETURNING provider_id",
                            params![raw_id, new_epg_id], |row| row.get::<_, i64>(0),
                        ).optional().map_err(db_error)?;
                        if let Some(provider) = provider {
                            changed_providers.insert(provider);
                        }
                    }
                }
            }
        }
        for provider in changed_providers {
            tx.execute(
                "INSERT INTO provider_live_generations(provider_id,generation) VALUES(?1,1)
                 ON CONFLICT(provider_id) DO UPDATE SET generation=generation+1",
                [provider],
            ).map_err(db_error)?;
        }
        revalidate_public_repairs(&tx).map_err(db_error)?;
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
        crate::engine_v3::configuration::init(&db).unwrap();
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

    #[tokio::test]
    async fn upgrade_validates_repairs_before_the_first_identical_catalog_replacement() {
        let db = Connection::open_in_memory().unwrap();
        let now = util::now();
        db.execute_batch(
            "CREATE TABLE providers(id INTEGER PRIMARY KEY,name TEXT,url TEXT,username TEXT,password TEXT,
                enabled INTEGER,enable_live INTEGER,enable_movies INTEGER,enable_series INTEGER);
             CREATE TABLE provider_live(id TEXT PRIMARY KEY,provider_id INTEGER,stream_id TEXT,name TEXT,
                logo TEXT,category TEXT,category_id TEXT,epg_channel_id TEXT);
             CREATE TABLE provider_ownership(provider_id INTEGER PRIMARY KEY,account_id INTEGER);
             CREATE TABLE live_epg_pins(account_id INTEGER,channel_id TEXT,epg_id TEXT,PRIMARY KEY(account_id,channel_id));
             CREATE TABLE public_guide_channel_v1(feed TEXT,guide_id TEXT,names TEXT,scheduled INTEGER,PRIMARY KEY(feed,guide_id));
             CREATE TABLE public_guide_programme_v1(feed TEXT,guide_id TEXT,start INTEGER,stop INTEGER,title TEXT,
                description TEXT,PRIMARY KEY(feed,guide_id,start));
             CREATE TABLE public_guide_match_v2(live_id TEXT PRIMARY KEY,source TEXT,feed TEXT,guide_id TEXT,shift_seconds INTEGER);
             INSERT INTO providers VALUES(10,'Enabled','https://fixture.invalid','u','p',1,1,0,0),
                                         (20,'Disabled','https://fixture.invalid','u','p',0,1,0,0);
             INSERT INTO provider_ownership VALUES(10,1),(20,1);
             INSERT INTO live_epg_pins VALUES(1,'reused','manual.us');
             INSERT INTO public_guide_channel_v1 VALUES('test/us','cedar.us','[\"Cedar Movies\"]',1);
             INSERT INTO public_guide_match_v2 VALUES('valid','epg_janitor','test/us','cedar.us',0),
                 ('reused','epg_janitor','test/us','cedar.us',0),('deleted','epg_janitor','test/us','cedar.us',0),
                 ('inactive','epg_janitor','test/us','cedar.us',0),('foreign','epg_janitor','test/us','cedar.us',0);",
        ).unwrap();
        let catalog = "INSERT INTO provider_live(id,provider_id,stream_id,name,category) VALUES
                ('valid',10,'1','Cedar Movies HD','US | Family'),
                ('reused',10,'2','Different Station','US | Family'),
                ('inactive',20,'3','Cedar Movies','US | Family'),
                ('foreign',10,'4','Cedar Movies','CA | Family');";
        db.execute_batch(catalog).unwrap();
        db.execute("INSERT INTO public_guide_programme_v1 VALUES('test/us','cedar.us',?1,?2,'Cedar Show',NULL)",
            [now - 60,now + 3600]).unwrap();
        let app = crate::App::with_vault(db, reqwest::Client::new(), None).unwrap();
        let db = app.db.lock().unwrap();
        let guide = |id, source| crate::provider::public_guide::stored(&db, source, id, None, now, now+3600).unwrap();
        assert_eq!(guide("valid", "provider:10").expect("valid repair on upgrade")[0]["title"], "Cedar Show");
        assert!(guide("inactive", "provider:20").is_none());
        assert!(guide("reused", "provider:10").is_none());
        db.execute("DELETE FROM provider_live", []).unwrap();
        db.execute_batch(catalog).unwrap();
        assert_eq!(guide("valid", "provider:10").expect("valid repair after refresh")[0]["title"], "Cedar Show");
        assert_eq!(pinned_epg_id(&db, 1, "reused").unwrap().as_deref(), Some("manual.us"));
        assert!(guide("inactive", "provider:20").is_none());
        for id in ["reused", "deleted", "foreign"] {
            assert!(guide(id, "provider:10").is_none(), "{id}");
        }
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

    const REVIEWED: [(&str, &str, Option<&str>, &str); 6] = [
        ("ESPN8: The Ocho", "ESPN8 The Ocho", None, "ESPN8 The Ocho"),
        ("STARZ Kids & Family", "Starz Kids & Family", Some("StarzKidsFamily.us"), "Starz Kids"),
        ("TCM", "TCM", Some("TurnerClassicMovies.us"), "Turner Classic Movies"),
        ("LooLooKids", "LooLoo Kids", None, "LooLoo Kids TV"),
        ("Pureflix TV", "Pure Flix TV", None, "Pure Flix TV"),
        ("The Word", "The Word Network", None, "The Word Network"),
    ];

    fn reviewed_lineup() -> Connection {
        let db = test_db();
        super::super::lineup::init(&db).unwrap();
        let now = util::now();
        db.execute("INSERT INTO live_view_settings(account_id,mode,active_lineup_id) VALUES(1,'lineup','US_Combined')", []).unwrap();
        for (index, (channel, stream, epg, guide)) in REVIEWED.iter().enumerate() {
            let id = index as i64 + 1;
            let raw = format!("fixture-{id}");
            let stream = format!("USA {stream} HD");
            let listing = format!("listing-{id}.us2");
            db.execute("INSERT INTO provider_live(id,provider_id,stream_id,name,category,epg_channel_id)
                        VALUES(?1,10,?1,?2,'USA | Entertainment',?3)", params![raw, stream, epg]).unwrap();
            db.execute("INSERT INTO live_lineup_channels(id,account_id,lineup_id,category_name,channel_name,channel_number,epg_id)
                        VALUES(?1,1,'US_Combined','Fixture',?2,?1,?3)", params![id, channel, epg]).unwrap();
            db.execute("INSERT INTO live_lineup_channel_streams(channel_id,source_id,raw_channel_id,stream_name,match_method,match_score,quality_rank)
                        VALUES(?1,'iptv:10',?2,?3,'manual',100,1)", params![id, raw, stream]).unwrap();
            db.execute("INSERT INTO public_guide_channel_v1 VALUES('test/linear',?1,?2,1)",
                params![listing, json!([format!("{guide} HD")]).to_string()]).unwrap();
            db.execute("INSERT INTO public_guide_programme_v1(feed,guide_id,start,stop,title)
                        VALUES('test/linear',?1,?2,?3,?4)", params![listing, now - 60, now + 3600, format!("Show {id}")]).unwrap();
        }
        db
    }

    fn reviewed_scan(db: &mut Connection, apply: bool) -> EpgHealReport {
        let connections = super::super::configuration::connections(db, 1, 1).unwrap();
        scan_and_heal(db, 1, &connections, apply).unwrap()
    }

    fn reviewed_guides(db: &Connection) -> Vec<String> {
        let now = util::now();
        (1..=6).filter_map(|n| {
            let rows = crate::provider::public_guide::stored(
                db, "epg_janitor", &format!("lineup:{n}"), None, now, now+3600,
            ).unwrap()?;
            Some(rows[0]["title"].as_str().unwrap().to_owned())
        }).collect()
    }

    #[test]
    fn reviewed_us_station_repairs_require_the_current_backing_and_unique_public_schedule() {
        let mut db = reviewed_lineup();
        let preview = reviewed_scan(&mut db, false);
        assert_eq!(preview.healed, 6, "{preview:?}");
        assert!(reviewed_guides(&db).is_empty());
        assert_eq!(reviewed_scan(&mut db, true).healed, 6);
        assert_eq!(reviewed_guides(&db), ["Show 1","Show 2","Show 3","Show 4","Show 5","Show 6"]);
        assert_eq!(reviewed_scan(&mut db, true).missing_before, 0);
    }

    #[test]
    fn reviewed_us_repairs_revalidate_legacy_lineup_bindings_after_upgrade() {
        let db = reviewed_lineup();
        db.execute_batch(
            "UPDATE live_lineup_channels SET epg_id='listing-'||id||'.us2';
             INSERT INTO public_guide_match_v2(live_id,source,feed,guide_id,shift_seconds)
             SELECT 'lineup:'||id,'epg_janitor','test/linear',epg_id,0 FROM live_lineup_channels;",
        ).unwrap();
        restore_public_repairs(&db).unwrap();
        assert_eq!(reviewed_guides(&db), ["Show 1","Show 2","Show 3","Show 4","Show 5","Show 6"]);
        db.execute_batch(
            "UPDATE provider_live SET name='USA Different Station' WHERE id='fixture-6';
             UPDATE provider_live SET epg_channel_id='AnotherStation.us' WHERE id='fixture-3';
             UPDATE provider_live SET category='CA | Family' WHERE id='fixture-2';
             UPDATE provider_live SET name='USA Pure Flix TV West' WHERE id='fixture-5';
             DELETE FROM provider_live WHERE id='fixture-4';",
        ).unwrap();
        restore_public_repairs(&db).unwrap();
        assert_eq!(reviewed_guides(&db), ["Show 1"]);
        db.execute("UPDATE providers SET enabled=0", []).unwrap();
        restore_public_repairs(&db).unwrap();
        assert!(reviewed_guides(&db).is_empty());
    }

    #[test]
    fn reviewed_us_names_never_authorize_unrelated_variants_pins_or_ambiguous_guides() {
        let mut db = reviewed_lineup();
        db.execute_batch(
            "UPDATE provider_live SET category='US | Sports | CA' WHERE id='fixture-1';
             UPDATE provider_live SET epg_channel_id='Unrelated.us' WHERE id='fixture-2';
             UPDATE provider_live SET epg_channel_id='TurnerClassicMoviesWest.us' WHERE id='fixture-3';
             UPDATE provider_live SET name='USA LooLoo Kids +1' WHERE id='fixture-4';
             UPDATE provider_live SET name='USA Pure Flix TV (Español)' WHERE id='fixture-5';
             UPDATE provider_live SET name='USA The Word' WHERE id='fixture-6';",
        ).unwrap();
        assert_eq!(reviewed_scan(&mut db, true).healed, 0);

        let mut db = reviewed_lineup();
        db.execute_batch(
            "UPDATE live_lineup_channels SET lineup_id='custom:1' WHERE id=1;
             UPDATE live_lineup_channels SET epg_id='other.us' WHERE id=2;
             UPDATE public_guide_channel_v1 SET names='[\"Turner Classic Movies\",\"Other\"]' WHERE guide_id='listing-3.us2';
             UPDATE public_guide_channel_v1 SET feed='test/ca2' WHERE guide_id='listing-4.us2';
             UPDATE public_guide_programme_v1 SET feed='test/ca2' WHERE guide_id='listing-4.us2';
             INSERT INTO public_guide_channel_v1 VALUES('test/linear','second.us','[\"The Word Network\"]',1);
             INSERT INTO public_guide_programme_v1(feed,guide_id,start,stop,title)
             SELECT feed,'second.us',start,stop,'Different' FROM public_guide_programme_v1 WHERE guide_id='listing-6.us2';",
        ).unwrap();
        set_pin(&db, 1, "lineup:5", Some("manual.us")).unwrap();
        assert_eq!(reviewed_scan(&mut db, true).healed, 0);
        assert_eq!(pinned_epg_id(&db,1,"lineup:5").unwrap().as_deref(), Some("manual.us"));
        assert!(reviewed_guides(&db).is_empty());

        let mut db = reviewed_lineup();
        db.execute_batch(
            "UPDATE provider_live SET name=name||' (CA)' WHERE id='fixture-1';
             UPDATE provider_live SET category='USA | Family West' WHERE id='fixture-2';
             UPDATE provider_live SET name=name||' [CA]' WHERE id='fixture-3';
             UPDATE provider_live SET category='US | Replay' WHERE id='fixture-4';
             UPDATE public_guide_channel_v1 SET names='[\"Pure Flix TV HD (CA)\"]' WHERE guide_id='listing-5.us2';
             UPDATE public_guide_channel_v1 SET guide_id='TheWordNetworkEast.us' WHERE guide_id='listing-6.us2';
             UPDATE public_guide_programme_v1 SET guide_id='TheWordNetworkEast.us' WHERE guide_id='listing-6.us2';",
        ).unwrap();
        assert_eq!(reviewed_scan(&mut db, true).healed, 0);
    }

    #[test]
    fn an_exact_public_name_survives_a_longer_provider_id_without_an_alias_listing() {
        let mut db = reviewed_lineup();
        db.execute_batch(
            "UPDATE public_guide_channel_v1 SET names='[\"TCM\"]' WHERE guide_id='listing-3.us2';
             UPDATE live_lineup_channels SET epg_id='listing-3.us2' WHERE id=3;
             INSERT INTO public_guide_match_v2(live_id,source,feed,guide_id,shift_seconds)
                 VALUES('lineup:3','epg_janitor','test/linear','listing-3.us2',0);",
        ).unwrap();
        restore_public_repairs(&db).unwrap();
        assert_eq!(reviewed_guides(&db), ["Show 3"]);
        db.execute("DELETE FROM public_guide_match_v2", []).unwrap();
        assert_eq!(reviewed_scan(&mut db, false).healed, 6);
    }

    #[test]
    fn a_saved_exact_west_repair_survives_restart_only_with_its_west_backing() {
        let db = reviewed_lineup();
        db.execute_batch(
            "UPDATE live_lineup_channels SET channel_name='Cartoon Network (W)',epg_id='example.pacific.us2' WHERE id=1;
             UPDATE provider_live SET name='USA Cartoon Network West',epg_channel_id='CartoonNetworkWest.us',
                category='USA | Family & Kids' WHERE id='fixture-1';
             UPDATE public_guide_channel_v1 SET names='[\"Cartoon Network (Pacific)\"]',guide_id='example.pacific.us2'
                WHERE guide_id='listing-1.us2';
             UPDATE public_guide_programme_v1 SET guide_id='example.pacific.us2' WHERE guide_id='listing-1.us2';
             INSERT INTO public_guide_match_v2(live_id,source,feed,guide_id,shift_seconds)
                VALUES('lineup:1','epg_janitor','test/linear','example.pacific.us2',0);",
        ).unwrap();
        restore_public_repairs(&db).unwrap();
        assert_eq!(reviewed_guides(&db), ["Show 1"]);
        db.execute("UPDATE provider_live SET name='USA Cartoon Network East',epg_channel_id='CartoonNetworkEast.us'
                    WHERE id='fixture-1'", []).unwrap();
        restore_public_repairs(&db).unwrap();
        assert!(reviewed_guides(&db).is_empty());
    }

    #[test]
    fn a_verified_us_backing_can_repair_an_obsolete_borrowed_guide_id() {
        let mut db = reviewed_lineup();
        db.execute_batch(
            "UPDATE live_lineup_channels SET epg_id='StarzKids&Family.us' WHERE id=2;
             UPDATE live_lineup_channels SET channel_name='Willow Cricket',epg_id='previous.uk' WHERE id=6;
             UPDATE provider_live SET name='Willow Cricket HD',category='LIVE | CRICKET' WHERE id='fixture-6';
             UPDATE public_guide_channel_v1 SET names='[\"Willow Cricket\"]' WHERE guide_id='listing-6.us2';",
        ).unwrap();
        assert_eq!(reviewed_scan(&mut db, true).healed, 6);
        assert_eq!(reviewed_guides(&db).len(), 6);
    }

    #[test]
    fn repair_requires_the_exact_station_market_and_edition() {
        let mut db = test_db();
        super::super::lineup::init(&db).unwrap();
        let now = util::now();
        db.execute("INSERT INTO live_view_settings(account_id,mode,active_lineup_id) VALUES(1,'lineup','US_Combined')", []).unwrap();
        for (id, name) in [
            (1, "Quiz Show Central"),
            (2, "Rolling News (Español)"),
            (3, "Cedar Home"),
            (4, "Bayside Kids"),
            (5, "Daily Weather"),
            (6, "Example Movies West"),
            (7, "Maple Village"),
        ] {
            let raw = format!("iptv:10:{id}");
            insert_channel(&db, &raw, name, None);
            db.execute("INSERT INTO live_lineup_channels(id,account_id,lineup_id,category_name,channel_name,channel_number)
                        VALUES(?1,1,'US_Combined','Fixture',?2,?1)", params![id, name]).unwrap();
            db.execute("INSERT INTO live_lineup_channel_streams(channel_id,source_id,raw_channel_id,stream_name,match_method,match_score,quality_rank)
                        VALUES(?1,'iptv:10',?2,?3,'manual',100,1)", params![id, raw, name]).unwrap();
        }
        insert_channel(&db, "iptv:10:101", "US | Quiz Show Network", Some("quiz.us"));
        db.execute("UPDATE live_lineup_channels SET lineup_id='custom:1' WHERE id=7", []).unwrap();
        db.execute("UPDATE provider_live SET category='CA | Family' WHERE id='iptv:10:7'", []).unwrap();
        insert_channel(&db, "iptv:10:102", "Rolling News", Some("news.us"));
        insert_channel(&db, "iptv:10:103", "US | Daily Weather FHD", Some("weather.us"));
        for id in ["quiz.us", "news.us", "weather.us"] {
            schedule(&db, id, "On air", now - 60, now + 3600);
        }
        for (id, name) in [
            ("cedar.ca2", "Cedar Home"),
            ("maple.ca2", "Maple Village"),
            ("bay1.us", "Bayside Kids"),
            ("bay2.us", "Bayside Kids"),
            ("movies.us", "Example Movies (E)"),
        ] {
            db.execute("INSERT INTO public_guide_channel_v1 VALUES('test/linear',?1,?2,1)",
                params![id, json!([name]).to_string()]).unwrap();
            db.execute("INSERT INTO public_guide_programme_v1(feed,guide_id,start,stop,title)
                        VALUES('test/linear',?1,?2,?3,'On air')", params![id, now - 60, now + 3600]).unwrap();
        }
        let connections = super::super::configuration::connections(&db, 1, 1).unwrap();
        for apply in [false, true] {
            let report = scan_and_heal(&mut db, 1, &connections, apply).unwrap();
            let links: Vec<_> = report.samples.iter().map(|s| (s.channel_name.as_str(), s.epg_id.as_str())).collect();
            assert_eq!(links, [("Daily Weather", "weather.us"), ("Maple Village", "maple.ca2")]);
        }
    }

    #[test]
    fn heal_fills_missing_epg_and_never_overwrites_pins() {
        let mut db = test_db();
        db.execute("INSERT INTO provider_live_generations VALUES(10,5)", []).unwrap();
        let generation = |db: &Connection| db.query_row(
            "SELECT generation FROM provider_live_generations WHERE provider_id=10",
            [], |row| row.get::<_, i64>(0),
        ).unwrap();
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
        assert_eq!(generation(&db), 5);

        let applied = scan_and_heal(&mut db, 1, &connections, true).unwrap();
        assert_eq!(applied.healed, 1);
        assert_eq!(generation(&db), 6);
        assert_eq!(scan_and_heal(&mut db, 1, &connections, true).unwrap().healed, 0);
        assert_eq!(generation(&db), 6);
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
