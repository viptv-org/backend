use super::*;

pub(super) const PRESET: &str = "US_Combined";

pub(super) fn equivalence(name: &str) -> Option<(&'static str, &'static str)> {
    Some(match name {
        "ESPN8: The Ocho" => ("espn8 the ocho", "espn8 the ocho"),
        "STARZ Kids & Family" => ("starz kids & family", "starz kids"),
        "TCM" => ("tcm", "turner classic movies"),
        "LooLooKids" => ("looloo kids", "looloo kids tv"),
        "Pureflix TV" => ("pure flix tv", "pure flix tv"),
        "The Word" => ("the word network", "the word network"),
        _ => return None,
    })
}

pub(super) fn corroborated(
    preset: &str,
    label: &str,
    group: Option<&str>,
    id: Option<&str>,
) -> bool {
    let Some((stream, guide)) = equivalence(preset) else { return false };
    if matcher::detect_stream_country(label) != Some("US")
        || matcher::guide_station(label).as_deref() != Some(stream)
        || group.is_some_and(gaps::conflicting_group)
    {
        return false;
    }
    let id = id.filter(|id| !id.trim().is_empty());
    let witness = match preset {
        "STARZ Kids & Family" => stream,
        "TCM" => guide,
        _ => return id.is_none(),
    };
    let stem: String = witness.chars().filter(char::is_ascii_alphanumeric).collect();
    id.is_some_and(|id| id.eq_ignore_ascii_case(&format!("{stem}.us")))
}

pub(super) struct Choice {
    pub feed: String,
    pub guide: String,
    pub station: String,
    pub sources: HashSet<String>,
}

struct Target {
    station: String,
    sources: HashSet<String>,
    existing: Option<String>,
}

fn targets(db: &Connection) -> rusqlite::Result<HashMap<String, Target>> {
    let mut targets = HashMap::new();
    if !db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='live_lineup_channels')",
        [], |r| r.get::<_, bool>(0))? {
        return Ok(targets);
    }
    let Some(preset) = lineup_presets::find_preset(PRESET) else { return Ok(targets) };
    let labels: HashSet<_> = preset.categories.iter().flat_map(|c| c.channels.iter().map(|s| s.name.as_str())).collect();
    let mut rows = db.prepare(
        "SELECT 'lineup:'||ch.id,ch.channel_name,ch.epg_id,l.name,l.category,l.epg_channel_id,'provider:'||l.provider_id
         FROM live_lineup_channels ch
         JOIN live_lineup_channel_streams b ON b.channel_id=ch.id
         JOIN provider_live l ON l.id=b.raw_channel_id AND b.source_id='iptv:'||l.provider_id
         JOIN providers p ON p.id=l.provider_id AND p.enabled=1 AND p.enable_live=1
         JOIN provider_ownership o ON o.provider_id=p.id AND o.account_id=ch.account_id
         WHERE ch.lineup_id=?1 AND ch.pinned_epg_id IS NULL
           AND NOT EXISTS(SELECT 1 FROM live_epg_pins pin
                          WHERE pin.account_id=ch.account_id AND pin.channel_id='lineup:'||ch.id)",
    )?;
    let mut rows = rows.query([PRESET])?;
    let mut rejected = HashSet::new();
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let name: String = row.get(1)?;
        if !labels.contains(name.as_str()) || rejected.contains(&id) {
            continue;
        }
        let current: Option<String> = row.get(2)?;
        let stream: String = row.get(3)?;
        let group: Option<String> = row.get(4)?;
        let epg: Option<String> = row.get(5)?;
        let source: String = row.get(6)?;
        let mut market = Market::default();
        market.include(Some("US"));
        market.include_channel(&stream, group.as_deref(), epg.as_deref());
        market.include_channel(&name, None, current.as_deref());
        if market.conflicting || !compatible_editions(&name, &stream) {
            targets.remove(&id);
            rejected.insert(id);
            continue;
        }
        let mut existing = None;
        let station = if let Some((_, listing)) = equivalence(&name) {
            if !corroborated(&name, &stream, group.as_deref(), epg.as_deref()) {
                targets.remove(&id);
                rejected.insert(id);
                continue;
            }
            existing = current.filter(|id| {
                !id.is_empty() && !epg.as_ref().is_some_and(|raw| {
                    raw.eq_ignore_ascii_case(id) || (name == "STARZ Kids & Family" &&
                        id.eq_ignore_ascii_case(&format!("{}.us", name.replace(' ', ""))))
                })
            });
            listing.to_owned()
        } else {
            let Some(station) = matcher::guide_station(&name) else { continue };
            station
        };
        targets.entry(id).or_insert_with(|| Target {
            station, existing, sources: HashSet::new(),
        }).sources.insert(source);
    }
    Ok(targets)
}

pub(super) fn candidates(db: &Connection) -> rusqlite::Result<HashMap<String, Choice>> {
    let targets = targets(db)?;
    if targets.is_empty() {
        return Ok(HashMap::new());
    }
    let wanted: HashSet<_> = targets.values().map(|t| t.station.as_str()).collect();
    let mut unique = HashMap::new();
    let mut query = db.prepare(
        "SELECT feed,guide_id,names FROM public_guide_channel_v1
         WHERE scheduled=1 AND lower(guide_id) GLOB '*.us*' AND feed NOT LIKE 'imjh/%'",
    )?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        let feed: String = row.get(0)?;
        let id: String = row.get(1)?;
        let lower = id.to_ascii_lowercase();
        let Some((stem, market)) = lower.rsplit_once('.') else { continue };
        if !market.strip_prefix("us").is_some_and(|tail| tail.bytes().all(|b| b.is_ascii_digit()))
            || matcher::detect_region(stem).any() || matcher::detect_timeshift(stem).is_some()
            || stem.ends_with("west") || stem.ends_with("pacific")
        {
            continue;
        }
        let Some((station, market)) = public_station(&feed, &id, &row.get::<_, String>(2)?) else { continue };
        if !wanted.contains(station.as_str()) || market.conflicting || live_match::guide_country(&id).as_deref() != Some("us") {
            continue;
        }
        unique.entry(station).and_modify(|v| *v = None).or_insert(Some((feed, id)));
    }
    let mut choices = HashMap::new();
    for (channel, target) in targets {
        let Some(Some((feed, id))) = unique.get(&target.station) else { continue };
        if target.existing.as_ref().is_some_and(|current| current != id) {
            continue;
        }
        choices.insert(channel, Choice {
            feed: feed.clone(), guide: id.clone(), station: target.station, sources: target.sources,
        });
    }
    Ok(choices)
}
