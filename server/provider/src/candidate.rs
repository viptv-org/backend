//! Xtream candidate parsing, validation, ranking, and episode resolution for the
//! backend's provider service.
use crate::normalize::{
    canonical_id, extension, imdb_id, is_placeholder_value, normalize, normalize_probe_language,
    parse_iso_date, parse_iptv_title, required_string, scalar, stream_id, text, timestamp,
    title_year, tmdb_id, valid_year,
};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Candidate {
    pub id: String,
    pub provider_id: i64,
    pub stream_id: String,
    pub kind: String,
    pub name: String,
    pub normalized: String,
    pub year: Option<i64>,
    pub imdb_id: Option<String>,
    pub tmdb_id: Option<String>,
    pub extension: String,
    pub poster: Option<String>,
    pub override_id: Option<String>,
    #[serde(default)]
    pub alternate_normalized: Vec<String>,
    #[serde(default)]
    pub languages: Vec<String>,
    #[serde(default)]
    pub subtitled: bool,
    #[serde(default)]
    pub quality_height: Option<u32>,
    #[serde(default)]
    pub hdr: bool,
}

pub fn candidate_from_json(provider_id: i64, kind: &str, value: &Value) -> Option<Candidate> {
    let stream_id = stream_id(
        value,
        if kind == "series" {
            "series_id"
        } else {
            "stream_id"
        },
    )?;
    let raw_name = value.get("name").and_then(Value::as_str).unwrap_or("").trim();
    // Keep the provider title (not the display fallback) as the matching input.
    let name = if raw_name.is_empty() {
        format!("Untitled {kind} #{stream_id}")
    } else {
        raw_name.to_owned()
    };
    let parsed = parse_iptv_title(raw_name);
    let year = ["year", "releaseDate", "releasedate", "release_date"]
        .iter()
        .find_map(|k| value.get(*k).and_then(valid_year))
        .or_else(|| parsed.year.map(i64::from));
    let mut candidate = Candidate {
        id: format!("iptv:{provider_id}:{kind}:{stream_id}"),
        provider_id,
        stream_id,
        kind: kind.into(),
        name,
        normalized: if parsed.normalized.is_empty() {
            normalize(raw_name)
        } else {
            parsed.normalized
        },
        year,
        imdb_id: imdb_id(value.get("imdb_id")).or_else(|| imdb_id(value.get("imdb"))),
        tmdb_id: tmdb_id(value.get("tmdb_id")).or_else(|| tmdb_id(value.get("tmdb"))),
        extension: extension(value.get("container_extension").and_then(Value::as_str)),
        poster: text(value, "stream_icon").or_else(|| text(value, "cover")),
        override_id: None,
        alternate_normalized: Vec::new(),
        languages: Vec::new(),
        subtitled: false,
        quality_height: None,
        hdr: false,
    };
    candidate.alternate_normalized = parsed.alternate_normalized;
    candidate.languages = parsed.languages;
    candidate.subtitled = parsed.subtitled;
    candidate.quality_height = parsed.quality_height;
    candidate.hdr = parsed.hdr;
    Some(candidate)
}

/// Lazy discovery must not use an ID match to erase contradictory year/namespace evidence.
pub fn evidence_conflicts(c: &Candidate, r: &MatchRequest) -> bool {
    c.year
        .zip(r.year)
        .is_some_and(|(a, b)| a.abs_diff(b) > 1)
        || [(&c.imdb_id, "tt"), (&c.tmdb_id, "tmdb:")]
            .iter()
            .any(|(id, prefix)| {
                id.as_ref().is_some_and(|id| {
                    r.ids.iter().any(|v| v.starts_with(prefix)) && !r.ids.contains(id)
                })
            })
}

fn detail_text(value: &Value) -> Option<&str> {
    value.as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn apply_detail_year(enriched: &mut Candidate, year: i64) -> Option<()> {
    if enriched.year.is_some_and(|old| old != year) {
        return None;
    }
    enriched.year = Some(year);
    Some(())
}

fn probe_height(video: &Value) -> Option<u32> {
    let height = video
        .get("height")
        .and_then(Value::as_u64)
        .or_else(|| video.get("height").and_then(Value::as_str)?.parse().ok())?;
    Some(match height {
        2000.. => 2160,
        1000..=1999 => 1080,
        700..=999 => 720,
        560..=699 => 576,
        480..=559 => 480,
        1..=479 => 360,
        _ => return None,
    })
}

fn probe_language(value: &Value) -> Option<String> {
    let raw = value.get("tags").and_then(|tags| tags.get("language"))?;
    let raw = raw.as_str()?;
    normalize_probe_language(raw).map(str::to_owned)
}

fn add_probe_languages(target: &mut Vec<String>, audio: &Value) {
    let sources: Vec<&Value> = match audio {
        Value::Array(items) => items.iter().collect(),
        Value::Object(_) => vec![audio],
        _ => Vec::new(),
    };
    for entry in sources {
        if entry.get("tags").is_none() && entry.get("language").is_none() {
            continue;
        }
        if let Some(lang) = probe_language(entry) {
            if !target.iter().any(|existing| existing == &lang) {
                target.push(lang);
            }
        }
    }
}

fn apply_probe_facts(enriched: &mut Candidate, object: &serde_json::Map<String, Value>) {
    if let Some(height) = object.get("video").and_then(probe_height) {
        enriched.quality_height = Some(enriched.quality_height.map_or(height, |old| old.max(height)));
    }
    if let Some(audio) = object.get("audio") {
        add_probe_languages(&mut enriched.languages, audio);
    }
}

pub fn validated_details(c: &Candidate, details: &Value) -> Option<Candidate> {
    if c.normalized.is_empty() {
        return None;
    }
    let info = details.get("info")?.as_object()?;
    if details.get("movie_data").is_some_and(|v| !v.is_object()) {
        return None;
    }
    let mut enriched = c.clone();
    let mut named = false;
    for object in [
        Some(info),
        details.get("movie_data").and_then(Value::as_object),
    ]
    .into_iter()
    .flatten()
    {
        for key in ["stream_id", "vod_id", "series_id"] {
            if let Some(value) = object.get(key).filter(|v| !is_placeholder_value(v))
                && scalar(value).as_deref() != Some(c.stream_id.as_str())
            {
                return None;
            }
        }
        for key in ["name", "title"] {
            if let Some(value) = object.get(key).filter(|v| !is_placeholder_value(v)) {
                let name = detail_text(value)?;
                let (title, suffix_year) = title_year(name);
                let parsed = parse_iptv_title(name);
                let normalized = if parsed.normalized.is_empty() {
                    normalize(&title)
                } else {
                    parsed.normalized.clone()
                };
                if normalized != c.normalized
                    && !parsed.alternate_normalized.iter().any(|a| a == &c.normalized)
                    && !c.alternate_normalized.iter().any(|a| a == &normalized)
                {
                    return None;
                }
                named = true;
                if let Some(year) = suffix_year.or(parsed.year.map(i64::from)) {
                    apply_detail_year(&mut enriched, year)?;
                }
            }
        }
        for key in ["year", "releasedate", "releaseDate", "release_date"] {
            if let Some(value) = object.get(key).filter(|v| !is_placeholder_value(v)) {
                let year = valid_year(value)?;
                apply_detail_year(&mut enriched, year)?;
            }
        }
        for (keys, target, parse) in [
            (
                ["imdb_id", "imdb"],
                &mut enriched.imdb_id,
                imdb_id as fn(Option<&Value>) -> Option<String>,
            ),
            (
                ["tmdb_id", "tmdb"],
                &mut enriched.tmdb_id,
                tmdb_id as fn(Option<&Value>) -> Option<String>,
            ),
        ] {
            for key in keys {
                if let Some(value) = object.get(key).filter(|v| !is_placeholder_value(v)) {
                    let id = parse(Some(value))?;
                    if target.as_ref().is_some_and(|old| old != &id) {
                        return None;
                    }
                    *target = Some(id);
                }
            }
        }
        apply_probe_facts(&mut enriched, object);
    }
    named.then_some(enriched)
}

#[derive(Clone, Debug, Default)]
pub struct MatchRequest {
    pub ids: HashSet<String>,
    pub normalized: Option<String>,
    pub alternates: Vec<String>,
    pub year: Option<i64>,
    pub season: Option<i64>,
    pub episode: Option<i64>,
    pub episode_title: Option<String>,
    pub episode_air_date: Option<String>,
    pub episode_tmdb_id: Option<String>,
}
impl MatchRequest {
    pub fn parse(value: &Value, kind: &str) -> Result<Self, String> {
        let mut id = required_string(value, "id", 256)?;
        let number = |key: &str| -> Result<Option<i64>, String> {
            match value.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(v) => timestamp(v)
                    .map(Some)
                    .ok_or_else(|| format!("Invalid {key}")),
            }
        };
        let mut season = number("season")?;
        let mut episode = number("episode")?;
        if kind == "series" {
            // Strip only two numeric suffixes, preserving namespaced IDs such as tmdb:123.
            let pieces: Vec<&str> = id.rsplitn(3, ':').collect();
            if pieces.len() == 3
                && let (Ok(e), Ok(s)) = (pieces[0].parse::<i64>(), pieces[1].parse::<i64>())
            {
                if s < 0 || e < 0 {
                    return Err("Invalid season or episode".into());
                }
                if season.is_some_and(|v| v != s) || episode.is_some_and(|v| v != e) {
                    return Err("Episode ID conflicts with season or episode".into());
                }
                season = Some(s);
                episode = Some(e);
                id = pieces[2].to_owned();
            }
        }
        let mut ids = HashSet::from([canonical_id(&id)]);
        if let Some(id) = imdb_id(value.get("imdb_id")) {
            ids.insert(id);
        }
        if let Some(id) = tmdb_id(value.get("tmdb_id")) {
            ids.insert(id);
        }
        let raw_title = text(value, "name");
        // Requests are metadata titles, not provider listings: keep quality tags
        // literal so a differently named release cannot claim the same identity.
        let title = raw_title.as_deref().map(title_year);
        let year = value
            .get("year")
            .and_then(valid_year)
            .or_else(|| title.as_ref().and_then(|t| t.1));
        let normalized = title
            .map(|t| normalize(&t.0))
            .filter(|t| !t.is_empty());
        let alternates = raw_title
            .as_deref()
            .map(parse_iptv_title)
            .map(|parsed| parsed.alternate_normalized)
            .unwrap_or_default();
        let bounded_text = |keys: &[&str], max: usize| -> Option<String> {
            keys.iter().find_map(|key| {
                text(value, key).filter(|t| t.len() <= max && !t.chars().any(char::is_control))
            })
        };
        let episode_title = bounded_text(
            &["episode_title", "episodeTitle", "episode_name", "episodeName"],
            512,
        );
        let episode_air_date = bounded_text(
            &["episode_air_date", "episodeAirDate", "air_date", "airDate", "released"],
            64,
        )
        .map(|raw| parse_iso_date(&raw).unwrap_or(raw));
        let episode_tmdb_id = tmdb_id(value.get("episode_tmdb_id"));
        Ok(Self {
            ids,
            normalized,
            alternates,
            year,
            season,
            episode,
            episode_title,
            episode_air_date,
            episode_tmdb_id,
        })
    }
}

fn year_distance(request: Option<i64>, candidate: Option<i64>) -> Option<u32> {
    match (request, candidate) {
        (Some(a), Some(b)) => Some(a.abs_diff(b) as u32),
        // Unknown provider year is verified lazily through the detail call.
        (Some(_), None) => Some(1),
        (None, None) => Some(0),
        // A request without a year cannot vouch for a dated candidate.
        (None, Some(_)) => None,
    }
}

fn title_matches(request: &MatchRequest, candidate: &Candidate) -> bool {
    if candidate.normalized.is_empty() {
        return false;
    }
    let requested = request
        .normalized
        .iter()
        .chain(request.alternates.iter())
        .filter(|value| !value.is_empty());
    requested.clone().any(|value| {
        value == &candidate.normalized
            || candidate
                .alternate_normalized
                .iter()
                .any(|alternate| alternate == value)
    })
}

pub fn select_candidates<'a>(
    candidates: &'a [Candidate],
    request: &MatchRequest,
) -> Vec<&'a Candidate> {
    let mut selected: Vec<(u32, &Candidate)> = candidates
        .iter()
        .filter_map(|c| {
            // A manual mapping is authoritative, including when it rules a candidate out.
            if let Some(id) = &c.override_id {
                return request.ids.contains(id).then_some((0, c));
            }
            if c.imdb_id
                .as_ref()
                .is_some_and(|id| request.ids.contains(id))
                || c.tmdb_id
                    .as_ref()
                    .is_some_and(|id| request.ids.contains(id))
            {
                return Some((0, c));
            }
            // Do not override contradictory IDs from the same metadata namespace with a title.
            if c.imdb_id.is_some() && request.ids.iter().any(|id| id.starts_with("tt")) {
                return None;
            }
            if c.tmdb_id.is_some() && request.ids.iter().any(|id| id.starts_with("tmdb:")) {
                return None;
            }
            if !title_matches(request, c) {
                return None;
            }
            let distance = year_distance(request.year, c.year)?;
            (distance <= 1).then_some((distance, c))
        })
        .collect();
    selected.sort_by(|(a, left), (b, right)| a.cmp(b).then_with(|| left.id.cmp(&right.id)));
    selected.into_iter().map(|(_, c)| c).collect()
}

pub fn episode_rows(info: &Value, season: i64, episode: i64) -> Vec<&Value> {
    let Some(episodes) = info.get("episodes") else {
        return Vec::new();
    };
    let mut rows = Vec::new();
    if let Some(seasons) = episodes.as_object() {
        if let Some(items) = seasons.get(&season.to_string()).and_then(Value::as_array) {
            rows.extend(items.iter().filter(|v| {
                v.get("episode_num").and_then(timestamp) == Some(episode)
                    && v.get("season").is_none_or(|s| timestamp(s) == Some(season))
            }));
        }
    } else if let Some(items) = episodes.as_array() {
        rows.extend(items.iter().filter(|v| {
            v.get("season").and_then(timestamp) == Some(season)
                && v.get("episode_num").and_then(timestamp) == Some(episode)
        }));
    }
    rows
}

/// Everything the resolver knows about the requested episode besides its
/// coordinates. Owned so callers can build it once and move it into a task.
#[derive(Clone, Debug, Default)]
pub struct EpisodeTarget {
    pub season: i64,
    pub episode: i64,
    pub title: Option<String>,
    pub air_date: Option<String>,
    pub tmdb_id: Option<String>,
}

impl EpisodeTarget {
    pub fn from_request(request: &MatchRequest) -> Option<Self> {
        Some(Self {
            season: request.season?,
            episode: request.episode?,
            title: request.episode_title.clone(),
            air_date: request.episode_air_date.clone(),
            tmdb_id: request.episode_tmdb_id.clone(),
        })
    }
}

#[derive(Clone, Debug)]
pub struct ResolvedEpisode<'a> {
    pub row: &'a Value,
    pub score: i64,
    pub season: i64,
    pub episode: i64,
}

fn first_number(chars: &[char], start: usize) -> Option<(i64, usize)> {
    let mut end = start;
    while end < chars.len() && chars[end].is_ascii_digit() {
        if end - start >= 4 {
            return None;
        }
        end += 1;
    }
    if end == start {
        return None;
    }
    let value: i64 = chars[start..end].iter().collect::<String>().parse().ok()?;
    Some((value, end))
}

fn explicit_episode(title: &str) -> Option<(i64, i64)> {
    let chars: Vec<char> = title.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        let current = chars[index];
        if current == 's' || current == 'S' {
            if let Some((season, after)) = first_number(&chars, index + 1) {
                let mut cursor = after;
                while cursor < chars.len() && matches!(chars[cursor], ' ' | '.' | '-' | '_') {
                    cursor += 1;
                }
                if cursor < chars.len()
                    && matches!(chars[cursor], 'e' | 'E' | 'x' | 'X')
                    && let Some((episode, _)) = first_number(&chars, cursor + 1)
                {
                    return Some((season, episode));
                }
            }
        } else if current.is_ascii_digit() {
            if let Some((season, after)) = first_number(&chars, index)
                && after < chars.len()
                && matches!(chars[after], 'x' | 'X')
                && let Some((episode, _)) = first_number(&chars, after + 1)
            {
                return Some((season, episode));
            }
        }
        index += 1;
    }
    None
}

fn season_from_key(key: &str) -> Option<i64> {
    let chars: Vec<char> = key.trim().chars().collect();
    let mut index = 0;
    while index < chars.len() {
        if chars[index].is_ascii_digit() {
            return first_number(&chars, index).map(|(value, _)| value);
        }
        index += 1;
    }
    None
}

fn row_season(row: &Value, key: Option<i64>) -> Option<i64> {
    row.get("season").and_then(timestamp).or(key)
}

fn row_episode(row: &Value) -> Option<i64> {
    ["episode_num", "episode", "number"]
        .iter()
        .find_map(|key| row.get(*key).and_then(timestamp))
}

fn row_title(row: &Value) -> Option<&str> {
    ["title", "name"]
        .iter()
        .find_map(|key| row.get(*key).and_then(Value::as_str))
        .map(str::trim)
        .filter(|title| !title.is_empty())
}

fn rows_of(info: &Value) -> Vec<(Option<i64>, &Value)> {
    let Some(episodes) = info.get("episodes") else {
        return Vec::new();
    };
    let mut rows = Vec::new();
    if let Some(seasons) = episodes.as_object() {
        for (key, value) in seasons {
            let key_season = season_from_key(key);
            if let Some(items) = value.as_array() {
                rows.extend(items.iter().map(|row| (key_season, row)));
            } else if let Some(items) = value.get("episodes").and_then(Value::as_array) {
                rows.extend(items.iter().map(|row| (key_season, row)));
            }
        }
    } else if let Some(items) = episodes.as_array() {
        rows.extend(items.iter().map(|row| (None, row)));
    }
    rows
}

fn season_title_floor(rows: &[(Option<i64>, &Value)]) -> BTreeMap<i64, i64> {
    let mut floors = BTreeMap::new();
    for (key, row) in rows {
        let Some(title) = row_title(row) else {
            continue;
        };
        let Some((season, episode)) = explicit_episode(title) else {
            continue;
        };
        // A title's own season is the strongest evidence of the numbering the
        // provider used, so prefer it over the container key.
        let season = if season > 0 {
            season
        } else {
            row_season(row, *key).unwrap_or(season)
        };
        let floor = floors.entry(season).or_insert(episode);
        if episode < *floor {
            *floor = episode;
        }
    }
    floors
}

fn row_info_text<'a>(row: &'a Value, key: &str) -> Option<&'a str> {
    row.get("info")
        .and_then(|info| info.get(key))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn row_air_date(row: &Value) -> Option<String> {
    ["releasedate", "releaseDate", "air_date", "released"]
        .iter()
        .find_map(|key| {
            row_info_text(row, key)
                .or_else(|| row.get(*key).and_then(Value::as_str))
                .and_then(parse_iso_date)
        })
}

fn row_episode_tmdb(row: &Value) -> Option<String> {
    let raw = row
        .get("info")
        .and_then(|info| info.get("tmdb_id"))
        .filter(|value| !is_placeholder_value(value));
    tmdb_id(raw)
}

fn episode_title_matches(row: &Value, requested: Option<&str>) -> bool {
    let (Some(title), Some(requested)) = (row_title(row), requested) else {
        return false;
    };
    let requested = normalize(requested);
    if requested.is_empty() {
        return false;
    }
    normalize(title).contains(&requested)
}

fn air_date_matches(row: &Value, requested: Option<&str>) -> bool {
    let (Some(row_date), Some(requested)) = (row_air_date(row), requested) else {
        return false;
    };
    let requested = parse_iso_date(requested).unwrap_or_else(|| requested.to_owned());
    row_date == requested
}

fn episode_tmdb_matches(row: &Value, requested: Option<&str>) -> bool {
    let (Some(row_id), Some(requested)) = (row_episode_tmdb(row), requested) else {
        return false;
    };
    let requested = tmdb_id(Some(&Value::String(requested.to_owned())));
    requested.is_some_and(|requested| requested == row_id)
}

/// Resolve an episode across every supported season layout. Explicit `SxxEyy`
/// evidence wins, a season-local numbering offset is honoured, and title or
/// air-date signals cover flat anime lists without coordinates.
///
/// The function never falls back to array position: a provider list that starts
/// at season two must not answer a season-one request.
pub fn resolve_episodes<'a>(info: &'a Value, target: &EpisodeTarget) -> Vec<ResolvedEpisode<'a>> {
    let rows = rows_of(info);
    if rows.is_empty() {
        return Vec::new();
    }
    let floors = season_title_floor(&rows);
    let offset = floors
        .get(&target.season)
        .is_some_and(|floor| *floor > 1);
    let mut resolved = Vec::new();
    for (key, row) in rows {
        let season = row_season(row, key);
        let raw_episode = row_episode(row);
        let title = row_title(row);
        let explicit = title.and_then(explicit_episode);
        let season_matches = season.is_none() || season == Some(target.season);
        let mut score = 0i64;
        match explicit {
            Some((title_season, title_episode)) => {
                if title_season != target.season {
                    // An explicit contradictory season is authoritative.
                    continue;
                }
                if title_episode == target.episode {
                    score = 100;
                } else if offset && raw_episode == Some(target.episode) {
                    // The provider restarts episode numbers while titles keep a
                    // continuous count (Boruto-style absolute numbering).
                    score = 85;
                } else {
                    continue;
                }
            }
            None => {
                if season_matches && raw_episode == Some(target.episode) {
                    score = 70;
                }
            }
        }
        if score > 0 {
            if episode_title_matches(row, target.title.as_deref()) {
                score += 8;
            }
            if air_date_matches(row, target.air_date.as_deref()) {
                score += 6;
            }
        } else if episode_tmdb_matches(row, target.tmdb_id.as_deref()) {
            score = 90;
        } else if season_matches {
            if episode_title_matches(row, target.title.as_deref()) {
                score = 45;
            }
            if air_date_matches(row, target.air_date.as_deref()) && score == 0 {
                score = 35;
            }
        }
        if score == 0 {
            continue;
        }
        resolved.push(ResolvedEpisode {
            row,
            score,
            season: season.unwrap_or(target.season),
            episode: raw_episode.unwrap_or(target.episode),
        });
    }
    resolved.sort_by(|left, right| {
        right
            .score
            .cmp(&left.score)
            .then_with(|| left.season.cmp(&right.season))
            .then_with(|| left.episode.cmp(&right.episode))
    });
    resolved
}

/// Probe and title facts used to present a resolvable stream honestly.
#[derive(Clone, Debug, Default)]
pub struct EpisodeFacts {
    pub quality_height: Option<u32>,
    pub audio_languages: Vec<String>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub container: Option<String>,
    pub subtitled: bool,
    pub hdr: bool,
}

fn codec_label(raw: Option<&str>, video: bool) -> Option<String> {
    let raw = raw?.trim().to_ascii_lowercase();
    let label = match raw.as_str() {
        "h264" | "avc" | "x264" => "AVC",
        "h265" | "hevc" | "x265" => "HEVC",
        "av1" => "AV1",
        "vp9" => "VP9",
        "mpeg2" | "mpeg-2" => "MPEG-2",
        "aac" => "AAC",
        "ac3" => "AC3",
        "eac3" | "e-ac3" | "ddp" => "EAC3",
        "dts" => "DTS",
        "truehd" => "TrueHD",
        "flac" => "FLAC",
        "opus" => "Opus",
        "mp3" => "MP3",
        _ => {
            if video {
                return None;
            }
            return None;
        }
    };
    Some(label.into())
}

fn merge_languages(target: &mut Vec<String>, extra: impl IntoIterator<Item = String>) {
    for language in extra {
        let language = normalize_probe_language(&language)
            .map(str::to_owned)
            .unwrap_or(language);
        if !language.is_empty() && !target.iter().any(|existing| existing == &language) {
            target.push(language);
        }
    }
}

pub fn candidate_facts(c: &Candidate) -> EpisodeFacts {
    let parsed = parse_iptv_title(&c.name);
    let mut facts = EpisodeFacts {
        quality_height: c.quality_height.or(parsed.quality_height),
        audio_languages: c.languages.clone(),
        subtitled: c.subtitled || parsed.subtitled,
        hdr: c.hdr || parsed.hdr,
        container: Some(c.extension.clone()).filter(|value| !value.is_empty()),
        ..Default::default()
    };
    merge_languages(&mut facts.audio_languages, parsed.languages);
    facts
}

pub fn episode_facts(row: &Value, base: &EpisodeFacts) -> EpisodeFacts {
    let mut facts = base.clone();
    if let Some(title) = row_title(row) {
        let parsed = parse_iptv_title(title);
        facts.quality_height = max_height(facts.quality_height, parsed.quality_height);
        facts.subtitled |= parsed.subtitled;
        facts.hdr |= parsed.hdr;
        merge_languages(&mut facts.audio_languages, parsed.languages);
    }
    if let Some(info) = row.get("info") {
        if let Some(video) = info.get("video") {
            facts.quality_height = max_height(facts.quality_height, probe_height(video));
            if facts.video_codec.is_none() {
                facts.video_codec = codec_label(video.get("codec_name").and_then(Value::as_str), true);
            }
        }
        if let Some(audio) = info.get("audio") {
            let mut languages = Vec::new();
            add_probe_languages(&mut languages, audio);
            merge_languages(&mut facts.audio_languages, languages);
            let first = match audio {
                Value::Array(items) => items.first(),
                Value::Object(_) => Some(audio),
                _ => None,
            };
            if facts.audio_codec.is_none() {
                facts.audio_codec = first
                    .and_then(|entry| entry.get("codec_name"))
                    .and_then(Value::as_str)
                    .and_then(|codec| codec_label(Some(codec), false));
            }
        }
    }
    if let Some(container) = row
        .get("container_extension")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        facts.container = Some(extension(Some(container)));
    }
    facts
}

fn max_height(left: Option<u32>, right: Option<u32>) -> Option<u32> {
    match (left, right) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn target(season: i64, episode: i64) -> EpisodeTarget {
        EpisodeTarget {
            season,
            episode,
            ..Default::default()
        }
    }

    fn stream(row: &Value) -> Option<&str> {
        row.get("id").and_then(Value::as_str)
    }

    fn kim_possible() -> Value {
        json!({"episodes":{
            "2":[
                {"id":"k201","season":2,"episode_num":1,"title":"Kim Possible - S02E01 - Naked Genius",
                 "info":{"tmdb_id":"171214","releasedate":"2003-07-18",
                         "video":{"width":1920,"height":1080,"codec_name":"h264"},
                         "audio":{"codec_name":"aac","channels":2,"tags":{"language":"spa"}}}},
                {"id":"k202","season":2,"episode_num":2,"title":"Kim Possible - S02E02 - Grudge Match"}
            ],
            "3":[{"id":"k301","season":3,"episode_num":1,"title":"Kim Possible - S03E01 - Steal Away"}],
            "4":[{"id":"k401","season":4,"episode_num":1,"title":"Kim Possible - S04E01 - Ill Suited"}]
        }})
    }

    #[test]
    fn missing_first_season_never_maps_by_position() {
        let info = kim_possible();
        assert!(resolve_episodes(&info, &target(1, 1)).is_empty());
        let rows = resolve_episodes(&info, &target(2, 1));
        assert_eq!(rows.len(), 1);
        assert_eq!(stream(rows[0].row), Some("k201"));
    }

    #[test]
    fn episode_probe_facts_are_extracted_for_quality_and_audio() {
        let info = kim_possible();
        let candidate = candidate_from_json(1, "series", &json!({"series_id":"9","name":"Kim Possible"}))
            .expect("candidate");
        let rows = resolve_episodes(&info, &target(2, 1));
        let facts = episode_facts(rows[0].row, &candidate_facts(&candidate));
        assert_eq!(facts.quality_height, Some(1080));
        assert_eq!(facts.audio_languages, vec!["es".to_string()]);
        assert_eq!(facts.video_codec.as_deref(), Some("AVC"));
        assert_eq!(facts.audio_codec.as_deref(), Some("AAC"));
    }

    #[test]
    fn renumbered_episode_titles_reject_the_shifted_row() {
        let info = json!({"episodes":{"1":[
            {"id":"n1","season":1,"episode_num":1,"title":"Naruto Shippuden - S01E01 - Homecoming"},
            {"id":"n2","season":1,"episode_num":2,"title":"Naruto Shippuden - S01E03 - El resultado del entrenamiento"},
            {"id":"n3","season":1,"episode_num":3,"title":"Naruto Shippuden - S01E04 - The Reunion"}
        ]}});
        assert!(resolve_episodes(&info, &target(1, 2)).is_empty());
        let rows = resolve_episodes(&info, &target(1, 3));
        assert_eq!(rows.len(), 1);
        assert_eq!(stream(rows[0].row), Some("n2"));
    }

    #[test]
    fn continuous_season_numbering_detects_the_start_offset() {
        let info = json!({"episodes":{"2":[
            {"id":"b1","season":2,"episode_num":1,"title":"FR - Boruto: Naruto Next Generations - S02E27"},
            {"id":"b2","season":2,"episode_num":2,"title":"FR - Boruto: Naruto Next Generations - S02E28"}
        ]}});
        let rows = resolve_episodes(&info, &target(2, 1));
        assert_eq!(rows.len(), 1);
        assert_eq!(stream(rows[0].row), Some("b1"));
        let rows = resolve_episodes(&info, &target(2, 28));
        assert_eq!(rows.len(), 1);
        assert_eq!(stream(rows[0].row), Some("b2"));
    }

    #[test]
    fn duplicate_episode_rows_are_all_reported() {
        let info = json!({"episodes":{"2":[
            {"id":"d1","season":2,"episode_num":1,"title":"Dragon Ball Super - S02E01 - A New Chapter"},
            {"id":"d2","season":2,"episode_num":1,"title":"Dragon Ball Super - S02E01 - A New Chapter (1080p)"}
        ]}});
        let rows = resolve_episodes(&info, &target(2, 1));
        assert_eq!(rows.len(), 2);
    }

    #[test]
    fn zero_padded_and_named_season_keys_and_flat_arrays_resolve() {
        let padded = json!({"episodes":{"02":[{"id":"p1","episode_num":1,"title":"Show - S02E01"}]}});
        assert_eq!(resolve_episodes(&padded, &target(2, 1)).len(), 1);
        let named = json!({"episodes":{"Season 3":[{"id":"s1","episode_num":4,"title":"Show S03E04"}]}});
        assert_eq!(resolve_episodes(&named, &target(3, 4)).len(), 1);
        let flat = json!({"episodes":[{"id":"f1","season":"1","episode_num":"2"}]});
        assert_eq!(resolve_episodes(&flat, &target(1, 2)).len(), 1);
    }

    #[test]
    fn flat_season_lists_fall_back_to_title_and_air_date() {
        let info = json!({"episodes":[
            {"id":"a1","season":1,"episode_num":7,"title":"One Piece - 1071 - A New Era",
             "info":{"releasedate":"2023-08-06"}},
            {"id":"a2","season":1,"episode_num":8,"title":"One Piece - 1072 - The Final Lesson",
             "info":{"releasedate":"2023-08-13"}}
        ]});
        let mut request = target(1, 9);
        request.title = Some("The Final Lesson".into());
        let rows = resolve_episodes(&info, &request);
        assert_eq!(rows.len(), 1);
        assert_eq!(stream(rows[0].row), Some("a2"));
        let mut request = target(1, 9);
        request.air_date = Some("2023-08-06".into());
        assert_eq!(resolve_episodes(&info, &request).len(), 1);
    }

    #[test]
    fn title_prefixes_and_bilingual_titles_normalize_cleanly() {
        for (raw, title, year) in [
            (
                "FR - Breaking Bad",
                "Breaking Bad",
                None,
            ),
            (
                "[4K-Q] - Breaking Bad (2008) (US)",
                "Breaking Bad",
                Some(2008),
            ),
            (
                "EN - Ransom Canyon (2025) [1080p]",
                "Ransom Canyon",
                Some(2025),
            ),
            (
                "FR - Dragon Ball DAIMA (2024) Vstfr [1080p]",
                "Dragon Ball DAIMA",
                Some(2024),
            ),
            ("Naruto Shippuden (Subt)", "Naruto Shippuden", None),
            (
                "Como hacer que un hombre se comporte (Lat)",
                "Como hacer que un hombre se comporte",
                None,
            ),
            ("K.O. - 2025", "K.O.", Some(2025)),
        ] {
            let parsed = parse_iptv_title(raw);
            assert_eq!(parsed.clean_title, title, "{raw}");
            assert_eq!(parsed.year.map(i64::from), year, "{raw}");
        }
    }

    #[test]
    fn bilingual_titles_keep_a_normalized_alias() {
        let parsed = parse_iptv_title("Ataque a los Titanes / Attack on Titan");
        assert_eq!(parsed.normalized, "ataque a los titanes");
        assert!(
            parsed
                .alternate_normalized
                .contains(&"attack on titan".to_string())
        );
        let candidate = candidate_from_json(
            1,
            "series",
            &json!({"series_id":"1","name":"Ataque a los Titanes / Attack on Titan"}),
        )
        .expect("candidate");
        let request = MatchRequest::parse(
            &json!({"id":"tt2560140","name":"Attack on Titan"}),
            "series",
        )
        .expect("request");
        assert_eq!(select_candidates(&[candidate], &request).len(), 1);
    }

    #[test]
    fn provider_index_dates_and_ids_are_parsed_case_insensitively() {
        let candidate = candidate_from_json(
            1,
            "series",
            &json!({
                "series_id": "5",
                "name": "FR - Kim Possible",
                "releasedate": "2002-06-07 00:00:00",
                "tmdb": "2345"
            }),
        )
        .expect("candidate");
        assert_eq!(candidate.normalized, "kim possible");
        assert_eq!(candidate.year, Some(2002));
        assert_eq!(candidate.tmdb_id.as_deref(), Some("tmdb:2345"));
        assert_eq!(candidate.languages, vec!["fr".to_string()]);
    }

    #[test]
    fn tmdb_only_titles_keep_the_id_without_inventing_a_year() {
        let candidate = candidate_from_json(
            1,
            "series",
            &json!({"series_id": "6", "name": "Kim Possible", "tmdb": "2345", "releaseDate": ""}),
        )
        .expect("candidate");
        assert_eq!(candidate.year, None);
        assert_eq!(candidate.tmdb_id.as_deref(), Some("tmdb:2345"));
        let request = MatchRequest::parse(
            &json!({"id":"tt0278866","name":"Kim Possible","tmdb_id":"2345"}),
            "series",
        )
        .expect("request");
        assert_eq!(select_candidates(&[candidate], &request).len(), 1);
    }

    #[test]
    fn quality_language_and_subtitle_tags_are_facts_not_title_text() {
        let parsed = parse_iptv_title("EN - Ransom Canyon (2025) [1080p]");
        assert_eq!(parsed.clean_title, "Ransom Canyon");
        assert_eq!(parsed.quality_height, Some(1080));
        assert_eq!(parsed.languages, vec!["en".to_string()]);
        let parsed = parse_iptv_title("FR - Dragon Ball DAIMA (2024) Vstfr [1080p]");
        assert_eq!(parsed.clean_title, "Dragon Ball DAIMA");
        assert!(parsed.subtitled);
        assert_eq!(parsed.languages, vec!["fr".to_string()]);
        let parsed = parse_iptv_title("[4K-Q] - Breaking Bad (2008) (US)");
        assert_eq!(parsed.quality_height, Some(2160));
        assert!(parsed.languages.contains(&"en".to_string()));
        let parsed = parse_iptv_title("Como hacer que un hombre se comporte (Lat)");
        assert!(parsed.languages.contains(&"es".to_string()));
    }

    #[test]
    fn placeholder_metadata_never_aborts_validation() {
        let candidate = candidate_from_json(
            1,
            "movie",
            &json!({"stream_id":"7","name":"Breaking Bad (2008)"}),
        )
        .expect("candidate");
        let details = json!({"info":{
            "name":"FR - Breaking Bad",
            "tmdb":"0",
            "imdb_id":"N/A",
            "releasedate":"0000-00-00",
            "video":{"width":3840,"height":2160,"codec_name":"hevc"},
            "audio":{"codec_name":"eac3","tags":{"language":"fr"}}
        }});
        let enriched = validated_details(&candidate, &details).expect("placeholder details are usable");
        assert_eq!(enriched.year, Some(2008));
        assert_eq!(enriched.tmdb_id, None);
        assert_eq!(enriched.imdb_id, None);
        assert_eq!(enriched.quality_height, Some(2160));
        assert_eq!(enriched.languages, vec!["fr".to_string()]);
    }

    #[test]
    fn flexible_release_dates_and_zero_padded_keys_validate() {
        let candidate = candidate_from_json(
            1,
            "series",
            &json!({"series_id":"11","name":"Kim Possible"}),
        )
        .expect("candidate");
        let details = json!({"info":{"name":"Kim Possible","releaseDate":"2002-06-07 00:00:00"}});
        let enriched = validated_details(&candidate, &details).expect("date parses");
        assert_eq!(enriched.year, Some(2002));
    }

    #[test]
    fn title_only_requests_match_unknown_years_but_not_dated_candidates() {
        let unknown = candidate_from_json(1, "movie", &json!({"stream_id":"1","name":"Inception"}))
            .expect("candidate");
        let dated = candidate_from_json(
            1,
            "movie",
            &json!({"stream_id":"2","name":"Inception (2010)"}),
        )
        .expect("candidate");
        let request = MatchRequest::parse(&json!({"id":"tt1375666","name":"Inception"}), "movie")
            .expect("request");
        assert_eq!(select_candidates(&[unknown], &request).len(), 1);
        assert!(select_candidates(&[dated], &request).is_empty());
    }

    #[test]
    fn adjacent_release_years_match_and_exact_years_rank_first() {
        let exact =
            candidate_from_json(1, "movie", &json!({"stream_id":"1","name":"Inception (2010)"}))
                .expect("candidate");
        let adjacent =
            candidate_from_json(1, "movie", &json!({"stream_id":"2","name":"Inception (2009)"}))
                .expect("candidate");
        let request = MatchRequest::parse(
            &json!({"id":"tt1375666","name":"Inception","year":2010}),
            "movie",
        )
        .expect("request");
        let candidates = vec![adjacent.clone(), exact.clone()];
        let selected = select_candidates(&candidates, &request);
        assert_eq!(selected.len(), 2);
        assert_eq!(selected[0].stream_id, "1");

        let unrelated =
            candidate_from_json(1, "movie", &json!({"stream_id":"3","name":"Inception (2005)"}))
                .expect("candidate");
        assert!(select_candidates(&[unrelated], &request).is_empty());
    }
}
