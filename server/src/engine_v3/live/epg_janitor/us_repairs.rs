use super::*;

pub(super) const PRESET: &str = "US_Combined";

fn equivalence(name: &str) -> Option<(&'static str, &'static str)> {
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

fn corroborated(
    preset: &str,
    label: &str,
    group: Option<&str>,
    id: Option<&str>,
) -> bool {
    let Some((stream, guide)) = equivalence(preset) else { return false };
    if matcher::detect_stream_country(label) != Some("US")
        || matcher::strip_trailing_country(label).is_some_and(|(_, market)| market != "US")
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

fn exact_backing(
    preset: &str,
    label: &str,
    group: Option<&str>,
    epg: Option<&str>,
) -> bool {
    let Some(station) = matcher::guide_station(label) else { return false };
    let mut market = Market::default();
    market.include(Some("US"));
    market.include_channel(label, group, epg);
    if market.conflicting || group.is_some_and(gaps::conflicting_group) {
        return false;
    }
    if matcher::guide_station(preset).as_deref() != Some(&station)
        && !matches!((preset,station.as_str()),
            ("beIN SPORTS en Español","bein sports en espanol") |
            ("Paramount+ with SHOWTIME","paramount+ with showtime east"))
    {
        return false;
    }
    let Some(id) = epg.filter(|id| !id.is_empty()) else { return true };
    if id.bytes().all(|b| b.is_ascii_digit()) {
        return preset == "NBC Sports Now";
    }
    let stem: String = station.chars().filter(char::is_ascii_alphanumeric).collect();
    id.eq_ignore_ascii_case(&format!("{stem}.us"))
        || corroborated(preset, label, group, Some(id))
}

pub(super) fn current(
    db: &Connection,
    channel: &str,
    backing: &[GuideBacking],
) -> Result<bool, ApiError> {
    let Some(id) = channel.strip_prefix("lineup:") else { return Ok(true) };
    let mut stmt = db.prepare_cached(
        "SELECT ch.channel_name,m.feed,m.guide_id,c.names FROM live_lineup_channels ch
         JOIN public_guide_match_v2 m ON m.live_id=?1 AND m.source='epg_janitor'
         JOIN public_guide_channel_v1 c ON c.feed=m.feed AND c.guide_id=m.guide_id
         WHERE ch.id=?2 AND ch.lineup_id=?3",
    ).map_err(db_error)?;
    let listing = stmt.query_row(params![channel,id,PRESET], |r| {
        Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?))
    }).optional().map_err(db_error)?;
    let Some((name, feed, guide, names)) = listing else { return Ok(true) };
    let Some((station, region)) = public_station(&feed, &guide, &names) else { return Ok(false) };
    if region.conflicting || region.country.is_some_and(|country| !country.eq_ignore_ascii_case("US")) {
        return Ok(false);
    }
    let exact = matcher::guide_station(&name).as_deref() == Some(&station);
    Ok(backing.iter().any(|s| {
        if exact {
            exact_backing(&name, &s.name, s.group.as_deref(), s.epg.as_deref())
        } else {
            s.source.starts_with("provider:") && equivalence(&name).is_some_and(|(_, title)| title == station)
                && corroborated(&name, &s.name, s.group.as_deref(), s.epg.as_deref())
        }
    }))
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
        market.include_channel(&name, None, None);
        if market.conflicting || !compatible_editions(&name, &stream) {
            targets.remove(&id);
            rejected.insert(id);
            continue;
        }
        let mut existing = None;
        let station = if let Some((_, listing)) = equivalence(&name)
            .filter(|_| corroborated(&name, &stream, group.as_deref(), epg.as_deref()))
        {
            existing = current.filter(|id| {
                !id.is_empty() && !epg.as_ref().is_some_and(|raw| {
                    raw.eq_ignore_ascii_case(id) || (name == "STARZ Kids & Family" &&
                        id.eq_ignore_ascii_case(&format!("{}.us", name.replace(' ', ""))))
                })
            });
            listing.to_owned()
        } else if exact_backing(&name, &stream, group.as_deref(), epg.as_deref()) {
            let Some(station) = matcher::guide_station(&name) else { continue };
            station
        } else {
            targets.remove(&id);
            rejected.insert(id);
            continue;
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
        let region = matcher::detect_region(stem);
        if !market.strip_prefix("us").is_some_and(|tail| tail.bytes().all(|b| b.is_ascii_digit()))
            || matcher::detect_timeshift(stem).is_some() || region.east || stem.ends_with("east")
        {
            continue;
        }
        let Some((station, market)) = public_station(&feed, &id, &row.get::<_, String>(2)?) else { continue };
        let west = region.west || region.pacific || stem.ends_with("west") || stem.ends_with("pacific");
        if west && !station.ends_with(" west") {
            continue;
        }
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
