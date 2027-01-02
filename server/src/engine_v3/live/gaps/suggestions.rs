use super::*;
use crate::engine_v3::live::matcher::{self, MatcherIndex, StreamCandidate};
use std::collections::BTreeMap;
use unicode_normalization::{char::is_combining_mark, UnicodeNormalization};

pub(super) struct Gap {
    pub number: u32,
    pub name: &'static str,
    pub category: &'static str,
    pub conflict: bool,
    pub choices: Vec<Choice>,
}

pub(super) struct Choice {
    pub index: usize,
    pub id: String,
    pub source: String,
    pub stream: String,
    pub evidence: &'static str,
}

fn alias(name: &str) -> Option<&'static str> {
    Some(match name {
        "ABC Localish" => "Localish",
        "ACC Digital Network" => "ACCDN",
        "MLB Network Strike Zone" => "MLB Strike Zone",
        "SEC Network" => "ESPN SEC Network",
        "TNA" => "TNA Wrestling",
        "Spectrum SportsNet LA" => "Spectrum SportsNet LA Dodgers",
        "Family Feud (Steve Harvey)" => "Family Feud Steve Harvey",
        "RVTV" => "RV TV",
        _ => return None,
    })
}

fn platform<'a>(name: &'a str, group: &str) -> Option<&'a str> {
    if !name.trim_end().ends_with([']', '▪']) {
        return None;
    }
    let suffixes = match station_key(group).as_str() {
        "ussamsungtv+" | "usasamsungtv+" => ["[sᴛᴠ+]", "[stv+]"],
        "usplex" | "usaplex" => ["▪ᴘʟᴇx▪", "▪plex▪"],
        _ => return None,
    };
    let trimmed = name.trim_end();
    let lower = trimmed.to_ascii_lowercase();
    suffixes.iter().find_map(|s| {
        lower
            .strip_suffix(s)
            .map(|prefix| trimmed[..prefix.len()].trim_end())
    })
}

fn quality(word: &str) -> bool {
    matches!(
        word,
        "hd" | "fhd" | "sd" | "uhd" | "4k" | "hevc" | "720p" | "1080p" | "1080i" | "2160p"
    )
}

fn station_key(label: &str) -> String {
    let folded = label
        .nfkd()
        .filter(|c| !is_combining_mark(*c))
        .collect::<String>()
        .to_ascii_lowercase();
    folded
        .split(|c: char| !c.is_alphanumeric() && c != '+')
        .filter(|s| !quality(s))
        .collect()
}

fn title(name: &str) -> &str {
    matcher::detect_leading_country_and_rest(name)
        .map_or(name, |(_, rest)| rest)
        .trim()
}

fn group_markets(group: &str) -> impl Iterator<Item = &'static str> + '_ {
    group.split(['|', '┃', '│', ';']).filter_map(|part| {
        let part = part.trim();
        matcher::detect_category_country(part).or_else(|| {
            let first = part.split_whitespace().next()?;
            matcher::normalize_country_token(first)
        })
    })
}

fn us_market(name: &str, group: &str, epg: Option<&str>) -> bool {
    let stream = matcher::detect_leading_country_and_rest(name)
        .map(|(country, _)| country)
        .or_else(|| matcher::detect_stream_country(name));
    let guide = epg.and_then(live_match::guide_country);
    if name.contains('*') {
        let marker = name
            .trim_start()
            .split_once(':')
            .is_some_and(|(tag, rest)| {
                tag.eq_ignore_ascii_case("US")
                    && rest.trim_start().starts_with('*')
                    && rest.matches('*').count() == 1
            });
        if !marker
            || guide.as_deref() != Some("us")
            || !epg.is_some_and(|id| {
                id.split('.')
                    .next()
                    .is_some_and(|base| base.chars().any(char::is_alphabetic))
            })
        {
            return false;
        }
    }
    stream.is_none_or(|cc| cc == "US")
        && guide.as_deref().is_none_or(|cc| cc == "us")
        && (stream.is_some() || guide.is_some() || group_markets(group).any(|cc| cc == "US"))
}

fn has_feed_offset(group: &str) -> bool {
    group.match_indices(['+', '-', '−']).any(|(at, sign)| {
        let offset = group[at + sign.len()..]
            .trim_start()
            .split(|c: char| !c.is_ascii_alphanumeric())
            .next()
            .unwrap_or_default();
        let unit = offset.trim_start_matches(|c: char| c.is_ascii_digit());
        unit.len() < offset.len()
            && !quality(offset)
            && (sign == "+"
                || matches!(unit, "h" | "hr" | "hrs" | "hour" | "hours")
                || (unit.is_empty()
                    && offset.len() <= 2
                    && group[..at].ends_with(char::is_whitespace)))
    })
}

pub(in crate::engine_v3::live) fn conflicting_group(group: &str) -> bool {
    let lower = group.to_ascii_lowercase();
    let words: Vec<_> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    let regional = lower.split(['|', '┃', '│', ';']).any(|part| {
        let tail = part
            .rsplit(|c: char| !c.is_ascii_alphanumeric())
            .find(|s| !s.is_empty() && !quality(s));
        matches!(
            tail,
            Some(
                "west"
                    | "east"
                    | "eastern"
                    | "western"
                    | "pacific"
                    | "w"
                    | "e"
                    | "pt"
                    | "et"
                    | "pst"
                    | "est"
            )
        )
    });
    regional
        || has_feed_offset(&lower)
        || words.windows(2).any(|pair| match pair {
            ["time", "shift" | "shifts" | "shifted"]
            | ["catch", "up"]
            | ["re", "play" | "plays"] => true,
            ["minus", n] => {
                n.starts_with(|c: char| c.is_ascii_digit())
                    || matcher::number_word_to_digit(n).is_some()
            }
            _ => false,
        })
        || group_markets(group).any(|cc| cc != "US")
        || categories::is_adult_category(group)
        || crate::provider::adult_filter::is_adult_category(group)
        || words.into_iter().any(|word| {
            matches!(
                word,
                "event"
                    | "events"
                    | "loop"
                    | "loops"
                    | "ppv"
                    | "local"
                    | "locals"
                    | "regional"
                    | "regionals"
                    | "regionalized"
                    | "timeshift"
                    | "timeshifts"
                    | "timeshifted"
                    | "delay"
                    | "delays"
                    | "delayed"
                    | "catchup"
                    | "latam"
                    | "intl"
                    | "international"
                    | "canadian"
                    | "europe"
                    | "eu"
                    | "backup"
                    | "backups"
                    | "replay"
                    | "replays"
                    | "tve"
                    | "alternate"
                    | "alternates"
                    | "alternative"
                    | "alternatives"
                    | "alt"
                    | "alts"
            )
        })
        || ["24/7", "24-7", "24x7"]
            .iter()
            .any(|prefix| lower.contains(prefix))
}

fn conflicting_id(id: &str, keys: &HashMap<String, u32>, number: u32) -> bool {
    let lower = id.to_ascii_lowercase();
    let base = match lower.split_once('@') {
        Some((base, tag)) if quality(tag) => base,
        Some(_) => return true,
        None => lower.as_str(),
    };
    let base = match base.rsplit_once('.') {
        Some((station, suffix)) if suffix.starts_with("us") => {
            if !suffix[2..].bytes().all(|b| b.is_ascii_digit()) {
                return true;
            }
            station
        }
        _ => base,
    };
    if !base.is_empty() && base.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    keys.get(&station_key(base)) != Some(&number)
}

fn label(name: &str) -> Option<String> {
    let clean = name.split_whitespace().collect::<Vec<_>>().join(" ");
    let lower = clean.to_ascii_lowercase();
    let compact: String = lower
        .chars()
        .filter(|c| !matches!(c, ' ' | '_' | '-'))
        .collect();
    let unsafe_character = |c: char| {
        !(c.is_ascii_graphic()
            || c.is_alphanumeric()
            || is_combining_mark(c)
            || matches!(c, ' ' | '▪' | '┃' | '│' | '–' | '—' | '·' | '’'))
    };
    if clean.is_empty()
        || clean.chars().any(unsafe_character)
        || clean.contains(['@', '?', '=', '\\', '%'])
        || clean.contains("//")
        || clean.contains("::")
        || lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|word| {
                matches!(
                    word,
                    "password"
                        | "passwd"
                        | "username"
                        | "user"
                        | "pwd"
                        | "auth"
                        | "authorization"
                        | "token"
                        | "bearer"
                        | "secret"
                        | "apikey"
                        | "http"
                        | "https"
                        | "ftp"
                        | "localhost"
                )
            })
        || [
            "apikey", "username", "password", "passwd", "login:", "pass:", "token:", "secret:",
            "xtream:",
        ]
        .iter()
        .any(|marker| compact.contains(marker))
        || lower.match_indices(':').any(|(end, _)| {
            let prefix = lower[..end].trim_end();
            let last = prefix.rsplit(|c: char| !c.is_ascii_alphanumeric()).next();
            matches!(last, Some("u" | "p" | "key"))
        })
        || lower
            .strip_prefix("us:*")
            .unwrap_or(&lower)
            .split_whitespace()
            .any(|s| {
                let word = s.trim_end_matches(['.', ':']);
                word.contains('.') || word.contains(':') || (word.contains('/') && word != "20/20")
            })
    {
        return None;
    }
    Some(clean.chars().take(160).collect())
}

pub(super) fn select(
    context: &Context,
    candidates: &[Candidate],
    signing_key: &hmac::Key,
) -> Result<Vec<Gap>, ApiError> {
    let saved = &context.saved;
    let preset = lineup_presets::find_preset(PRESET).ok_or_else(unavailable)?;
    let mut gaps = BTreeMap::new();
    let mut keys = HashMap::new();
    for category in &preset.categories {
        for channel in &category.channels {
            for name in std::iter::once(channel.name.as_str()).chain(alias(&channel.name)) {
                keys.entry(station_key(name))
                    .and_modify(|other| {
                        if *other != channel.number {
                            *other = 0;
                        }
                    })
                    .or_insert(channel.number);
            }
            if !saved.occupied.contains(&channel.number)
                && !saved.names.contains(&channel.name.to_lowercase())
            {
                gaps.insert(
                    channel.number,
                    Gap {
                        number: channel.number,
                        name: &channel.name,
                        category: &category.name,
                        conflict: false,
                        choices: Vec::new(),
                    },
                );
            }
        }
    }

    let mut shortlist = Vec::new();
    let mut origins = Vec::new();
    let mut epg_names = HashMap::new();
    for (index, candidate) in candidates.iter().enumerate() {
        let s = &candidate.stream;
        let group = s.category_name.as_deref().unwrap_or_default();
        let stripped = platform(&s.name, group);
        let name = title(stripped.unwrap_or(&s.name));
        let key = station_key(name);
        let target = keys.get(&key).copied();
        let epg = s.epg_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
        if let Some(id) = epg {
            let entry = epg_names
                .entry((&s.source_id, id.to_ascii_lowercase()))
                .or_insert(target);
            if *entry != target {
                *entry = None;
            }
        }
        let Some(gap) = target.and_then(|number| gaps.get_mut(&number)) else {
            for suffix in [
                "+",
                "+1",
                "+2",
                "west",
                "east",
                "pacific",
                "tve",
                "alternate",
                "central",
            ] {
                if let Some(gap) = key
                    .strip_suffix(suffix)
                    .and_then(|base| keys.get(base))
                    .and_then(|n| gaps.get_mut(n))
                {
                    gap.conflict = true;
                }
            }
            continue;
        };
        if !us_market(&s.name, group, epg)
            || matcher::detect_timeshift(name).is_some()
            || matcher::is_group_header(name)
            || conflicting_group(group)
            || live_events::parse(name).is_some()
            || epg.is_some_and(|id| conflicting_id(id, &keys, gap.number))
            || saved
                .used
                .contains(&(s.source_id.clone(), s.raw_channel_id.clone()))
        {
            gap.conflict = true;
            continue;
        }
        shortlist.push(StreamCandidate {
            name: name.into(),
            ..s.clone()
        });
        origins.push((index, gap.number, stripped.is_some()));
    }

    let index = MatcherIndex::build(&shortlist);
    for gap in gaps.values_mut() {
        let mut labels = HashMap::new();
        let mut seen = HashSet::new();
        for spelling in std::iter::once(gap.name).chain(alias(gap.name)) {
            for &position in index.exact_candidates(spelling) {
                let (candidate, number, platform) = origins[position];
                if number != gap.number || !seen.insert(candidate) {
                    continue;
                }
                let s = &candidates[candidate].stream;
                if let Some(epg) = s
                    .epg_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                {
                    if epg_names.get(&(&s.source_id, epg.to_ascii_lowercase()))
                        != Some(&Some(number))
                    {
                        gap.conflict = true;
                        continue;
                    }
                }
                let evidence = if platform {
                    "platform"
                } else if spelling != gap.name {
                    "alias"
                } else {
                    "name"
                };
                let Some(stream) = label(&s.name) else {
                    gap.conflict = true;
                    continue;
                };
                let source =
                    label(&context.sources[&s.source_id].0).unwrap_or_else(|| "Live TV".into());
                let key = (source.to_lowercase(), stream.to_lowercase());
                let id = token(
                    signing_key,
                    json!([
                        "choice",
                        number,
                        s.source_id,
                        s.raw_channel_id,
                        s.name,
                        s.category_name,
                        s.epg_id,
                        candidates[candidate].identity,
                        context.sources[&s.source_id],
                        evidence,
                    ]),
                );
                labels
                    .entry(key)
                    .and_modify(|choice| *choice = None)
                    .or_insert(Some(Choice {
                        index: candidate,
                        id,
                        source,
                        stream,
                        evidence,
                    }));
            }
        }
        gap.conflict |= labels.values().any(Option::is_none);
        gap.choices = labels.into_values().flatten().collect();
        gap.choices.sort_by_cached_key(|choice| {
            let s = &candidates[choice.index].stream;
            (
                std::cmp::Reverse(matcher::extract_quality(&s.name)),
                &s.source_id,
                &s.raw_channel_id,
            )
        });
        gap.choices.truncate(8);
    }
    Ok(gaps.into_values().collect())
}
