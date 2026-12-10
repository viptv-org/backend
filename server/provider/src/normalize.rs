//! Pure Xtream-provider normalization and validation primitives.
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::Value;
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};
use url::Url;

pub const MAX_ITEMS: usize = 300_000;

pub fn validate_url(raw: &str) -> Result<Url, String> {
    let u = Url::parse(raw).map_err(|_| "Invalid HTTP URL".to_string())?;
    if !matches!(u.scheme(), "http" | "https")
        || u.host_str().is_none()
        || !u.username().is_empty()
        || u.password().is_some()
        || u.fragment().is_some()
    {
        return Err("Only HTTP(S) URLs without userinfo or fragments are supported".into());
    }
    Ok(u)
}

pub fn optional_bool(value: &Value, key: &str) -> Result<Option<bool>, String> {
    value
        .get(key)
        .map(|v| v.as_bool().ok_or_else(|| format!("{key} must be boolean")))
        .transpose()
}

pub fn action_kind(action: &str) -> &'static str {
    match action {
        "get_vod_streams" | "get_vod_info" => "movie",
        "get_series" | "get_series_info" => "series",
        _ => "live",
    }
}

pub fn required_string(value: &Value, key: &str, max: usize) -> Result<String, String> {
    let s = value
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("Missing {key}"))?;
    if s.trim().is_empty() || s.len() > max || s.chars().any(char::is_control) {
        return Err(format!("Invalid {key}"));
    }
    Ok(s.to_owned())
}

pub fn base_url(raw: &str) -> Result<Url, String> {
    // Validation errors are deliberately redacted, too: user input can contain secrets.
    let mut url = validate_url(raw).map_err(|_| "Invalid provider HTTP(S) URL".to_string())?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("Provider URL must not contain credentials, a query, or a fragment".into());
    }
    let path = url
        .path()
        .trim_end_matches('/')
        .trim_end_matches("/player_api.php")
        .to_owned();
    url.set_path(&format!("{path}/"));
    Ok(url)
}

pub fn endpoint(base: &str, endpoint: &str) -> Result<Url, String> {
    base_url(base)?
        .join(endpoint)
        .map_err(|_| "Invalid provider URL".into())
}

pub fn media_url(
    base: &str,
    username: &str,
    password: &str,
    kind: &str,
    id: &str,
    ext: &str,
) -> Result<String, String> {
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
        return Err("Invalid provider stream ID".into());
    }
    let mut url = base_url(base)?;
    {
        let mut path = url
            .path_segments_mut()
            .map_err(|_| "Invalid provider URL".to_string())?;
        path.pop_if_empty()
            .push(kind)
            .push(username)
            .push(password)
            .push(&format!("{id}.{}", extension(Some(ext))));
    }
    Ok(url.to_string())
}

pub fn text(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}
pub fn scalar(value: &Value) -> Option<String> {
    match value {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}
pub fn stream_id(value: &Value, key: &str) -> Option<String> {
    scalar(value.get(key)?)
        .filter(|s| !s.is_empty() && s.len() <= 32 && s.bytes().all(|b| b.is_ascii_digit()))
}
pub fn array(value: &Value) -> Result<&Vec<Value>, String> {
    let result = value
        .as_array()
        .ok_or("Provider returned an invalid index (check credentials)")?;
    if result.len() > MAX_ITEMS {
        return Err("Provider index exceeds the item limit".into());
    }
    Ok(result)
}
pub fn episode_extension(value: Option<&Value>) -> String {
    // Xtream episodes without a declared container use the transport route. This
    // does not change the trusted series kind or infer the media's actual container.
    match value {
        None | Some(Value::Null) => "ts".into(),
        Some(Value::String(value)) if value.trim().is_empty() => "ts".into(),
        _ => extension(value.and_then(Value::as_str)),
    }
}

pub fn extension(value: Option<&str>) -> String {
    let ext = value
        .unwrap_or("mp4")
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase();
    if !ext.is_empty() && ext.len() <= 10 && ext.bytes().all(|b| b.is_ascii_alphanumeric()) {
        ext
    } else {
        "mp4".into()
    }
}
pub fn escape_like(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}
pub fn timestamp(v: &Value) -> Option<i64> {
    scalar(v)?.parse::<i64>().ok().filter(|n| *n >= 0)
}
pub fn decode_epg(v: Option<&Value>) -> String {
    let s = v.and_then(Value::as_str).unwrap_or_default();
    STANDARD
        .decode(s)
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .filter(|s| {
            !s.chars()
                .any(|c| c.is_control() && c != '\n' && c != '\t' && c != '\r')
        })
        .unwrap_or_else(|| s.to_owned())
}
pub fn is_placeholder_str(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "" | "0"
            | "n/a"
            | "na"
            | "null"
            | "none"
            | "undefined"
            | "-"
            | "false"
            | "0000"
            | "0000-00-00"
            | "0000-00-00 00:00:00"
            | "00/00/0000"
            | "00-00-0000"
    )
}

pub fn is_placeholder_value(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => true,
        Value::Number(n) => n.as_i64() == Some(0) || n.as_u64() == Some(0),
        Value::String(s) => is_placeholder_str(s),
        _ => false,
    }
}

pub fn parse_iso_date(raw: &str) -> Option<String> {
    let s = raw.trim();
    if is_placeholder_str(s) {
        return None;
    }
    let bytes = s.as_bytes();
    if bytes.len() >= 10 && bytes[4] == b'-' && bytes[7] == b'-' {
        let valid_tail = bytes.len() == 10
            || matches!(bytes[10], b' ' | b'T' | b't');
        if valid_tail
            && bytes[..10]
                .iter()
                .enumerate()
                .all(|(i, b)| i == 4 || i == 7 || b.is_ascii_digit())
        {
            let y: i64 = s[0..4].parse().ok()?;
            let m: u32 = s[5..7].parse().ok()?;
            let d: u32 = s[8..10].parse().ok()?;
            if (1870..=2200).contains(&y) && (1..=12).contains(&m) && (1..=31).contains(&d) {
                return Some(format!("{y:04}-{m:02}-{d:02}"));
            }
        }
        return None;
    }
    if bytes.len() == 10
        && bytes[2] == bytes[5]
        && matches!(bytes[2], b'/' | b'-' | b'.')
        && bytes
            .iter()
            .enumerate()
            .all(|(i, b)| i == 2 || i == 5 || b.is_ascii_digit())
    {
        let a: u32 = s[0..2].parse().ok()?;
        let b: u32 = s[3..5].parse().ok()?;
        let y: i64 = s[6..10].parse().ok()?;
        if !(1870..=2200).contains(&y) || a == 0 || b == 0 {
            return None;
        }
        let (m, d) = if a > 12 && b <= 12 {
            (b, a)
        } else if b > 12 && a <= 12 {
            (a, b)
        } else if a <= 12 && b <= 31 {
            (b, a)
        } else {
            return None;
        };
        if (1..=12).contains(&m) && (1..=31).contains(&d) {
            return Some(format!("{y:04}-{m:02}-{d:02}"));
        }
    }
    None
}

pub fn parse_year_str(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if is_placeholder_str(s) {
        return None;
    }
    if s.len() == 4 && s.bytes().all(|b| b.is_ascii_digit()) {
        let year: i64 = s.parse().ok()?;
        return (1870..=2200).contains(&year).then_some(year);
    }
    if let Some(date) = parse_iso_date(s) {
        return date[..4].parse().ok();
    }
    let first = s.get(..4)?;
    if first.bytes().all(|b| b.is_ascii_digit()) {
        let rest = &s[4..];
        if let Some(after) = rest
            .strip_prefix('-')
            .or_else(|| rest.strip_prefix('\u{2013}'))
            .or_else(|| rest.strip_prefix('\u{2014}'))
        {
            let after = after.trim();
            if after.is_empty()
                || (after.len() == 4
                    && after.bytes().all(|b| b.is_ascii_digit())
                    && after
                        .parse::<i64>()
                        .is_ok_and(|y| (1870..=2200).contains(&y)))
            {
                let year: i64 = first.parse().ok()?;
                return (1870..=2200).contains(&year).then_some(year);
            }
        }
    }
    None
}

pub fn valid_year(v: &Value) -> Option<i64> {
    if is_placeholder_value(v) {
        return None;
    }
    parse_year_str(&scalar(v)?)
}

pub fn normalize_probe_language(raw: &str) -> Option<&'static str> {
    let trimmed = raw.trim().to_ascii_lowercase();
    let primary = trimmed.split(['-', '_']).next().unwrap_or("");
    match primary {
        "en" | "eng" | "english" => Some("en"),
        "es" | "spa" | "spanish" => Some("es"),
        "fr" | "fra" | "fre" | "french" => Some("fr"),
        "pt" | "por" | "portuguese" => Some("pt"),
        "de" | "deu" | "ger" | "german" => Some("de"),
        "it" | "ita" | "italian" => Some("it"),
        "ar" | "ara" | "arabic" => Some("ar"),
        "ja" | "jpn" | "japanese" => Some("ja"),
        "ko" | "kor" | "korean" => Some("ko"),
        "zh" | "zho" | "chi" | "chinese" => Some("zh"),
        "hi" | "hin" | "hindi" => Some("hi"),
        "ru" | "rus" | "russian" => Some("ru"),
        "nl" | "nld" | "dut" | "dutch" => Some("nl"),
        "pl" | "pol" | "polish" => Some("pl"),
        "tr" | "tur" | "turkish" => Some("tr"),
        "sv" | "swe" | "swedish" => Some("sv"),
        "da" | "dan" | "danish" => Some("da"),
        "no" | "nor" | "nob" | "nno" | "norwegian" => Some("no"),
        "fi" | "fin" | "finnish" => Some("fi"),
        "uk" | "ukr" | "ukrainian" => Some("uk"),
        "ro" | "ron" | "rum" | "romanian" => Some("ro"),
        "el" | "ell" | "gre" | "greek" => Some("el"),
        "he" | "heb" | "hebrew" => Some("he"),
        "cs" | "ces" | "cze" | "czech" => Some("cs"),
        "hu" | "hun" | "hungarian" => Some("hu"),
        "bg" | "bul" | "bulgarian" => Some("bg"),
        "hr" | "hrv" | "croatian" => Some("hr"),
        "sr" | "srp" | "serbian" => Some("sr"),
        "th" | "tha" | "thai" => Some("th"),
        "vi" | "vie" | "vietnamese" => Some("vi"),
        "id" | "ind" | "indonesian" => Some("id"),
        _ => None,
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ParsedIptvTitle {
    pub clean_title: String,
    pub normalized: String,
    pub alternate_normalized: Vec<String>,
    pub year: Option<u16>,
    pub languages: Vec<String>,
    pub subtitled: bool,
    pub quality_height: Option<u32>,
    pub hdr: bool,
}

impl ParsedIptvTitle {
    pub fn all_normalized(&self) -> impl Iterator<Item = &str> {
        let primary = (!self.normalized.is_empty()).then_some(self.normalized.as_str());
        primary
            .into_iter()
            .chain(self.alternate_normalized.iter().map(String::as_str))
    }
}

#[derive(Default)]
struct ExtractedFacts {
    year: Option<u16>,
    year_was_bare: bool,
    languages: Vec<String>,
    subtitled: bool,
    quality_height: Option<u32>,
    hdr: bool,
}

impl ExtractedFacts {
    fn add_language(&mut self, lang: &str) {
        if !self.languages.iter().any(|existing| existing == lang) {
            self.languages.push(lang.to_owned());
        }
    }

    fn set_quality(&mut self, height: u32) {
        self.quality_height = Some(self.quality_height.map_or(height, |cur| cur.max(height)));
    }

    fn merge(&mut self, other: &ExtractedFacts) {
        if self.year.is_none() {
            self.year = other.year;
            self.year_was_bare = other.year_was_bare;
        }
        for lang in &other.languages {
            self.add_language(lang);
        }
        self.subtitled |= other.subtitled;
        if let Some(h) = other.quality_height {
            self.set_quality(h);
        }
        self.hdr |= other.hdr;
    }
}

fn classify_tag_token(raw: &str, delimited: bool, bare_prefix_dash: bool) -> Option<ExtractedFacts> {
    let token = raw.trim().trim_matches(|c: char| matches!(c, '.' | ',' | ':' | ';'));
    if token.is_empty() {
        return None;
    }
    let lower = token.to_ascii_lowercase();
    let mut facts = ExtractedFacts::default();
    match lower.as_str() {
        "8k" | "4320p" => {
            facts.set_quality(4320);
            return Some(facts);
        }
        "4k" | "uhd" | "2160p" | "4k-q" | "uhd-q" | "4kq" | "4k-s" | "4k-vip" => {
            facts.set_quality(2160);
            return Some(facts);
        }
        "4k-hdr" | "uhd-hdr" => {
            facts.set_quality(2160);
            facts.hdr = true;
            return Some(facts);
        }
        "fhd" | "fullhd" | "full-hd" | "1080p" | "1080i" | "fhd-q" => {
            facts.set_quality(1080);
            return Some(facts);
        }
        "hd" | "720p" | "hd-q" => {
            facts.set_quality(720);
            return Some(facts);
        }
        "576p" => {
            facts.set_quality(576);
            return Some(facts);
        }
        "sd" | "480p" => {
            facts.set_quality(480);
            return Some(facts);
        }
        "360p" => {
            facts.set_quality(360);
            return Some(facts);
        }
        "hdr" | "hdr10" | "hdr10+" | "hdr10plus" | "hlg" | "dovi" => {
            facts.hdr = true;
            return Some(facts);
        }
        "dv" if delimited => {
            facts.hdr = true;
            return Some(facts);
        }
        "hevc" | "h265" | "h.265" | "x265" | "h264" | "h.264" | "x264" | "avc" | "av1"
        | "vp9" | "remux" | "bluray" | "bdrip" | "webrip" | "web-dl" | "webdl" | "10bit"
        | "10-bit" | "60fps" | "atmos" | "ac3" | "eac3" | "dts" | "aac" | "multi" | "dual"
        | "dubbed" => {
            return Some(facts);
        }
        "vstfr" | "vostfr" | "subfr" | "fr-sub" => {
            facts.subtitled = true;
            facts.add_language("fr");
            return Some(facts);
        }
        "vose" | "subesp" | "es-sub" | "sub-es" => {
            facts.subtitled = true;
            facts.add_language("es");
            return Some(facts);
        }
        "eng-sub" | "engsub" | "en-sub" => {
            facts.subtitled = true;
            facts.add_language("en");
            return Some(facts);
        }
        "subt" | "subbed" | "subtitulada" | "subtitulado" => {
            facts.subtitled = true;
            return Some(facts);
        }
        "legendado" => {
            facts.subtitled = true;
            facts.add_language("pt");
            return Some(facts);
        }
        "dublado" => {
            facts.add_language("pt");
            return Some(facts);
        }
        "vf" | "vff" | "vfq" | "vfi" | "truefrench" => {
            facts.add_language("fr");
            return Some(facts);
        }
        "latino" | "castellano" | "espanol" | "español" => {
            facts.add_language("es");
            return Some(facts);
        }
        _ => {}
    }
    if !delimited {
        return None;
    }
    if bare_prefix_dash
        && matches!(lower.as_str(), "it" | "us" | "no" | "in" | "at" | "be" | "he" | "id")
        && token.chars().any(char::is_lowercase)
    {
        return None;
    }
    match lower.as_str() {
        "sub" | "subs" => {
            facts.subtitled = true;
            return Some(facts);
        }
        "dub" | "dubs" | "vo" | "nf" | "netflix" | "amz" | "amzn" | "amazon" | "prime"
        | "disney" | "disney+" | "d+" | "dsnp" | "hbo" | "hbomax" | "max" | "apple"
        | "appletv" | "appletv+" | "atvp" | "atv" | "hulu" | "paramount" | "paramount+"
        | "pmtp" | "peacock" | "showtime" | "starz" | "sky" | "bbc" | "itv" | "cw" | "fx"
        | "amc" | "syfy" | "crunchyroll" | "funimation" | "anime" | "kids" | "vod" | "vip"
        | "top" | "new" | "3d" | "imax" | "cam" | "cine" | "cinema" | "exyu" | "raw" => {
            return Some(facts);
        }
        "en" | "eng" | "english" | "us" | "usa" | "uk" | "gb" | "au" | "aus" | "nz" | "ie"
        | "ca" | "en-us" | "en-gb" => {
            facts.add_language("en");
            return Some(facts);
        }
        "fr" | "fra" | "fre" | "french" | "fr-fr" | "fr-ca" => {
            facts.add_language("fr");
            return Some(facts);
        }
        "es" | "esp" | "spa" | "spanish" | "lat" | "mx" | "mex" | "cast" | "es-es" | "es-la"
        | "es-mx" => {
            facts.add_language("es");
            return Some(facts);
        }
        "pt" | "por" | "portuguese" | "br" | "bra" | "pt-br" | "pt-pt" => {
            facts.add_language("pt");
            return Some(facts);
        }
        "de" | "deu" | "ger" | "german" | "at" | "ch" => {
            facts.add_language("de");
            return Some(facts);
        }
        "it" | "ita" | "italian" => {
            facts.add_language("it");
            return Some(facts);
        }
        "ar" | "ara" | "arabic" => {
            facts.add_language("ar");
            return Some(facts);
        }
        "nl" | "nld" | "dut" | "dutch" | "be" => {
            facts.add_language("nl");
            return Some(facts);
        }
        "tr" | "tur" | "turkish" => {
            facts.add_language("tr");
            return Some(facts);
        }
        "pl" | "pol" | "polish" => {
            facts.add_language("pl");
            return Some(facts);
        }
        "ru" | "rus" | "russian" => {
            facts.add_language("ru");
            return Some(facts);
        }
        "ja" | "jpn" | "jp" | "japanese" => {
            facts.add_language("ja");
            return Some(facts);
        }
        "ko" | "kor" | "kr" | "korean" => {
            facts.add_language("ko");
            return Some(facts);
        }
        "zh" | "zho" | "chi" | "cn" | "tw" | "hk" | "chinese" => {
            facts.add_language("zh");
            return Some(facts);
        }
        "hi" | "hin" | "in" | "ind" | "hindi" => {
            facts.add_language("hi");
            return Some(facts);
        }
        "sv" | "swe" | "se" | "swedish" => {
            facts.add_language("sv");
            return Some(facts);
        }
        "da" | "dan" | "dk" | "danish" => {
            facts.add_language("da");
            return Some(facts);
        }
        "no" | "nor" | "norwegian" => {
            facts.add_language("no");
            return Some(facts);
        }
        "fi" | "fin" | "finnish" => {
            facts.add_language("fi");
            return Some(facts);
        }
        "ua" | "ukr" | "ukrainian" => {
            facts.add_language("uk");
            return Some(facts);
        }
        "ro" | "ron" | "romanian" => {
            facts.add_language("ro");
            return Some(facts);
        }
        "gr" | "el" | "gre" | "greek" => {
            facts.add_language("el");
            return Some(facts);
        }
        "he" | "heb" | "il" | "hebrew" => {
            facts.add_language("he");
            return Some(facts);
        }
        "cz" | "cs" | "czech" => {
            facts.add_language("cs");
            return Some(facts);
        }
        "hu" | "hun" | "hungarian" => {
            facts.add_language("hu");
            return Some(facts);
        }
        "bg" | "bul" | "bulgarian" => {
            facts.add_language("bg");
            return Some(facts);
        }
        "hr" | "hrv" => {
            facts.add_language("hr");
            return Some(facts);
        }
        "rs" | "sr" | "srp" => {
            facts.add_language("sr");
            return Some(facts);
        }
        "th" | "tha" => {
            facts.add_language("th");
            return Some(facts);
        }
        "vn" | "vi" | "vie" => {
            facts.add_language("vi");
            return Some(facts);
        }
        "id" => {
            facts.add_language("id");
            return Some(facts);
        }
        _ => None,
    }
}

fn classify_tag_group(raw: &str, bare_prefix_dash: bool) -> Option<ExtractedFacts> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(single) = classify_tag_token(trimmed, true, bare_prefix_dash) {
        return Some(single);
    }
    let parts: Vec<&str> = trimmed
        .split(|c: char| c.is_whitespace() || matches!(c, '/' | '|' | ','))
        .filter(|p| !p.is_empty())
        .collect();
    if parts.is_empty() {
        return None;
    }
    let mut combined = ExtractedFacts::default();
    for part in parts {
        if let Some(f) = classify_tag_token(part, true, bare_prefix_dash) {
            combined.merge(&f);
            continue;
        }
        let subparts: Vec<&str> = part.split('-').filter(|p| !p.is_empty()).collect();
        if subparts.len() >= 2 {
            let mut sub_ok = true;
            let mut sub_facts = ExtractedFacts::default();
            for sub in subparts {
                if let Some(f) = classify_tag_token(sub, true, bare_prefix_dash) {
                    sub_facts.merge(&f);
                } else {
                    sub_ok = false;
                    break;
                }
            }
            if sub_ok {
                combined.merge(&sub_facts);
                continue;
            }
        }
        return None;
    }
    Some(combined)
}

fn trim_leading_separator(s: &str) -> &str {
    let mut cur = s.trim_start();
    for sep in ["-", "\u{2013}", "\u{2014}", "|", ":", "\u{00bb}", "\u{203a}", "\u{2022}"] {
        if let Some(rest) = cur.strip_prefix(sep) {
            cur = rest.trim_start();
            break;
        }
    }
    cur
}

fn strip_leading_prefixes<'a>(mut s: &'a str, facts: &mut ExtractedFacts) -> &'a str {
    for _ in 0..6 {
        s = s.trim();
        if s.is_empty() {
            break;
        }
        if let Some(rest) = s.strip_prefix("**")
            && let Some(end) = rest.find("**")
            && end <= 40
        {
            let inside = rest[..end].trim_matches('*').trim();
            let after = trim_leading_separator(rest[end + 2..].trim_start_matches('*'));
            if !after.is_empty() {
                for word in inside.split_whitespace() {
                    if let Some(f) = classify_tag_token(word, true, false) {
                        facts.merge(&f);
                    }
                }
                s = after;
                continue;
            }
        }
        if let Some(rest) = s.strip_prefix('|')
            && let Some(end) = rest.find('|')
            && end > 0
            && end <= 32
        {
            let inside = &rest[..end];
            let after = trim_leading_separator(&rest[end + 1..]);
            if !after.is_empty()
                && let Some(f) = classify_tag_group(inside, false)
            {
                facts.merge(&f);
                s = after;
                continue;
            }
        }
        if let Some(first) = s.chars().next()
            && matches!(first, '[' | '(')
        {
            let close = if first == '[' { ']' } else { ')' };
            if let Some(end) = s[1..].find(close)
                && end > 0
                && end <= 40
            {
                let inside = &s[1..1 + end];
                let after = trim_leading_separator(&s[2 + end..]);
                if !after.is_empty()
                    && let Some(f) = classify_tag_group(inside, false)
                {
                    facts.merge(&f);
                    s = after;
                    continue;
                }
            }
        }
        let mut stripped = false;
        if let Some((left, right)) = s.split_once('|') {
            let left_trim = left.trim();
            let right_trim = right.trim();
            if !left_trim.is_empty()
                && left_trim.len() <= 24
                && !right_trim.is_empty()
                && let Some(f) = classify_tag_group(left_trim, false)
            {
                facts.merge(&f);
                s = trim_leading_separator(right_trim);
                stripped = true;
            }
        }
        if stripped {
            continue;
        }
        for sep in [" - ", " \u{2013} ", " \u{2014} ", " \u{00bb} ", " \u{203a} ", " \u{2022} "] {
            if let Some((left, right)) = s.split_once(sep) {
                let left_trim = left.trim();
                let right_trim = right.trim();
                if !left_trim.is_empty()
                    && left_trim.len() <= 24
                    && !right_trim.is_empty()
                    && let Some(f) = classify_tag_group(left_trim, true)
                {
                    facts.merge(&f);
                    s = right_trim;
                    stripped = true;
                    break;
                }
            }
        }
        if !stripped {
            break;
        }
    }
    s.trim()
}

fn parse_trailing_year(text: &str, max_year: i64) -> Option<u16> {
    let text = text.trim();
    if text.len() != 4 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let y: i64 = text.parse().ok()?;
    (1870..=max_year).contains(&y).then_some(y as u16)
}

fn strip_trailing_tags<'a>(mut s: &'a str, facts: &mut ExtractedFacts, allow_bare_year: bool) -> &'a str {
    for _ in 0..8 {
        s = s.trim();
        if s.is_empty() {
            break;
        }
        let mut stripped = false;
        for (open, close) in [('(', ')'), ('[', ']')] {
            if s.ends_with(close)
                && let Some(start) = s.rfind(open)
            {
                let before = s[..start].trim();
                let inside = s[start + 1..s.len() - 1].trim();
                if before.is_empty() || inside.is_empty() {
                    continue;
                }
                if let Some(y) = parse_trailing_year(inside, 2200) {
                    if facts.year.is_none() || facts.year == Some(y) {
                        facts.year = Some(y);
                        facts.year_was_bare = false;
                        s = before;
                        stripped = true;
                        break;
                    }
                }
                if let Some(f) = classify_tag_group(inside, false) {
                    facts.merge(&f);
                    s = before;
                    stripped = true;
                    break;
                }
            }
        }
        if stripped {
            continue;
        }
        for sep in [" - ", " \u{2013} ", " \u{2014} "] {
            if let Some((before, after)) = s.rsplit_once(sep) {
                let before = before.trim();
                let after = after.trim();
                if before.is_empty() {
                    continue;
                }
                if facts.year.is_none()
                    && let Some(y) = parse_trailing_year(after, 2035)
                {
                    facts.year = Some(y);
                    facts.year_was_bare = false;
                    s = before;
                    stripped = true;
                    break;
                }
                if let Some(f) = classify_tag_token(after, false, false) {
                    facts.merge(&f);
                    s = before;
                    stripped = true;
                    break;
                }
            }
        }
        if stripped {
            continue;
        }
        if let Some((before, last)) = s.rsplit_once(char::is_whitespace) {
            let before = before.trim();
            if !before.is_empty() {
                if let Some(f) = classify_tag_token(last, false, false) {
                    facts.merge(&f);
                    s = before;
                    continue;
                }
                if allow_bare_year
                    && facts.year.is_none()
                    && !before.ends_with(':')
                    && let Some(y) = parse_trailing_year(last, 2030)
                {
                    facts.year = Some(y);
                    facts.year_was_bare = true;
                    s = before;
                    continue;
                }
            }
        }
        break;
    }
    s.trim()
}

pub(crate) fn parse_iptv_title_inner(raw: &str, allow_bare_year: bool) -> (ParsedIptvTitle, bool) {
    let mut facts = ExtractedFacts::default();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return (ParsedIptvTitle::default(), false);
    }
    let body = strip_leading_prefixes(trimmed, &mut facts);
    let body = strip_trailing_tags(body, &mut facts, allow_bare_year);
    let raw_parts: Vec<&str> = if body.contains(" / ") {
        let candidate_parts: Vec<&str> = body.split(" / ").map(str::trim).collect();
        if candidate_parts.len() >= 2
            && candidate_parts
                .iter()
                .all(|p| p.chars().count() >= 3 && classify_tag_group(p, false).is_none())
        {
            candidate_parts
        } else {
            vec![body]
        }
    } else if body.contains(" | ") {
        let candidate_parts: Vec<&str> = body.split(" | ").map(str::trim).collect();
        if candidate_parts.len() >= 2
            && candidate_parts
                .iter()
                .all(|p| p.chars().count() >= 3 && classify_tag_group(p, false).is_none())
        {
            candidate_parts
        } else {
            vec![body]
        }
    } else {
        vec![body]
    };
    let mut clean_parts: Vec<String> = Vec::new();
    let mut norms: Vec<String> = Vec::new();
    let split_multi = raw_parts.len() > 1;
    for part in raw_parts {
        let cleaned = if split_multi {
            let p = strip_leading_prefixes(part, &mut facts);
            strip_trailing_tags(p, &mut facts, allow_bare_year)
        } else {
            part
        };
        let cleaned = cleaned.trim();
        let norm = normalize(cleaned);
        if norm.is_empty() {
            continue;
        }
        if !norms.iter().any(|existing| existing == &norm) {
            norms.push(norm);
            clean_parts.push(cleaned.to_owned());
        }
    }
    let (clean_title, normalized, alternate_normalized) = if let Some(first_clean) = clean_parts.into_iter().next() {
        let mut norm_iter = norms.into_iter();
        let primary = norm_iter.next().unwrap_or_default();
        let alternates = norm_iter.collect();
        (first_clean, primary, alternates)
    } else {
        (trimmed.to_owned(), normalize(trimmed), Vec::new())
    };
    let year_was_bare = facts.year_was_bare;
    (
        ParsedIptvTitle {
            clean_title,
            normalized,
            alternate_normalized,
            year: facts.year,
            languages: facts.languages,
            subtitled: facts.subtitled,
            quality_height: facts.quality_height,
            hdr: facts.hdr,
        },
        year_was_bare,
    )
}

pub fn parse_iptv_title(raw: &str) -> ParsedIptvTitle {
    parse_iptv_title_inner(raw, true).0
}

pub fn title_year(name: &str) -> (String, Option<i64>) {
    let name = name.trim();
    for (open, close) in [('(', ')'), ('[', ']')] {
        if name.ends_with(close)
            && let Some(start) = name.rfind(open)
        {
            let before = name[..start].trim();
            let year_text = &name[start + 1..name.len() - 1];
            if !before.is_empty()
                && year_text.len() == 4
                && let Some(year) = parse_year_str(year_text)
            {
                return (before.to_owned(), Some(year));
            }
        }
    }
    for sep in [" - ", " \u{2013} ", " \u{2014} "] {
        if let Some((title, last)) = name.rsplit_once(sep)
            && !title.trim().is_empty()
            && let Some(year) = parse_trailing_year(last, 2035)
        {
            return (title.trim().to_owned(), Some(i64::from(year)));
        }
    }
    if let Some((title, last)) = name.rsplit_once(' ')
        && !title.trim().is_empty()
        && !title.trim().ends_with(':')
        && let Some(year) = parse_trailing_year(last, 2030)
    {
        return (title.trim().to_owned(), Some(i64::from(year)));
    }
    (name.to_owned(), None)
}
pub fn normalize(name: &str) -> String {
    let mut out = String::new();
    let mut space = false;
    for c in name
        .nfkd()
        .filter(|c| !is_combining_mark(*c))
        .flat_map(char::to_lowercase)
    {
        if c.is_alphanumeric() {
            if space && !out.is_empty() {
                out.push(' ');
            }
            out.push(c);
            space = false;
        } else {
            space = true;
        }
    }
    out
}
pub fn imdb_id(v: Option<&Value>) -> Option<String> {
    let s = scalar(v?)?.to_ascii_lowercase();
    let digits = s.strip_prefix("imdb:").unwrap_or(&s).strip_prefix("tt")?;
    if (5..=12).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit()) {
        Some(format!("tt{digits}"))
    } else {
        None
    }
}
pub fn tmdb_id(v: Option<&Value>) -> Option<String> {
    let s = scalar(v?)?;
    let s = s.strip_prefix("tmdb:").unwrap_or(&s);
    if s.is_empty() || s.len() > 12 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let number = s.parse::<u64>().ok()?;
    (number > 0).then(|| format!("tmdb:{number}"))
}
pub fn canonical_id(s: &str) -> String {
    let value = Value::String(s.trim().to_owned());
    imdb_id(Some(&value))
        .or_else(|| {
            s.trim()
                .starts_with("tmdb:")
                .then(|| tmdb_id(Some(&value)))
                .flatten()
        })
        .unwrap_or_else(|| s.trim().to_owned())
}
