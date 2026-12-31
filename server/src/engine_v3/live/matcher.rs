use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use unicode_normalization::UnicodeNormalization;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub(crate) enum QualityRank {
    Unknown = 0,
    Sd = 1,
    Hd = 2,
    Fhd = 3,
    Uhd = 4,
    FourK = 5,
}

impl QualityRank {
    pub(crate) fn as_i32(self) -> i32 {
        self as i32
    }

    pub(crate) fn from_i32(value: i32) -> Self {
        match value {
            5.. => Self::FourK,
            4 => Self::Uhd,
            3 => Self::Fhd,
            2 => Self::Hd,
            1 => Self::Sd,
            _ => Self::Unknown,
        }
    }

    pub(crate) fn from_height(height: i64) -> Self {
        if height >= 2160 {
            Self::FourK
        } else if height >= 1440 {
            Self::Uhd
        } else if height >= 1080 {
            Self::Fhd
        } else if height >= 720 {
            Self::Hd
        } else if height > 0 {
            Self::Sd
        } else {
            Self::Unknown
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::FourK => "4K",
            Self::Uhd => "UHD",
            Self::Fhd => "FHD",
            Self::Hd => "HD",
            Self::Sd => "SD",
            Self::Unknown => "SD",
        }
    }

    pub(crate) fn label_opt(self) -> Option<&'static str> {
        match self {
            Self::FourK => Some("4K"),
            Self::Uhd => Some("UHD"),
            Self::Fhd => Some("FHD"),
            Self::Hd => Some("HD"),
            Self::Sd => Some("SD"),
            Self::Unknown => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Sensitivity {
    Exact,
    Strict,
    #[default]
    #[serde(alias = "normal")]
    Balanced,
    Relaxed,
}

impl Sensitivity {
    pub(crate) fn parse(raw: Option<&str>) -> Result<Self, &'static str> {
        match raw.map(str::trim).filter(|s| !s.is_empty()) {
            None => Ok(Self::Balanced),
            Some(v) if v.eq_ignore_ascii_case("exact") => Ok(Self::Exact),
            Some(v) if v.eq_ignore_ascii_case("strict") => Ok(Self::Strict),
            Some(v) if v.eq_ignore_ascii_case("balanced") || v.eq_ignore_ascii_case("normal") => {
                Ok(Self::Balanced)
            }
            Some(v) if v.eq_ignore_ascii_case("relaxed") => Ok(Self::Relaxed),
            _ => Err("invalid_sensitivity"),
        }
    }

    pub(crate) fn threshold(self) -> i32 {
        match self {
            Self::Exact => 95,
            Self::Strict => 90,
            Self::Balanced => 80,
            Self::Relaxed => 70,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StreamCandidate {
    pub source_id: String,
    pub raw_channel_id: String,
    pub name: String,
    pub category_name: Option<String>,
    pub logo_url: Option<String>,
    pub epg_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MatchedStream {
    pub candidate_index: usize,
    pub method: &'static str,
    pub score: i32,
    pub quality_rank: QualityRank,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct RegionFlags {
    pub east: bool,
    pub west: bool,
    pub pacific: bool,
}

impl RegionFlags {
    pub(crate) fn any(self) -> bool {
        self.east || self.west || self.pacific
    }
}

const KNOWN_COUNTRY_CODES: &[&str] = &[
    "US", "UK", "CA", "AU", "DE", "FR", "IT", "ES", "NL", "BR", "MX", "IN", "IE", "SE", "NO",
    "DK", "PT", "PL", "AT", "CH", "BE", "FI", "TR", "GR", "IR", "AL", "BG", "RO", "RU", "AZ",
    "HR", "TH", "RS", "MK", "IL", "CO", "CR", "CY", "JP", "KR", "CZ", "HU", "NZ", "PH", "VN",
    "PK", "SI", "ET", "QA", "DO", "PE", "CL", "EC", "PA", "UY", "JM",
];

const BARE_COUNTRY_PREFIXES: &[&str] = &[
    "US", "UK", "CA", "AU", "FR", "DE", "ES", "NL", "MX", "MEX", "FRA", "GER", "ESP", "DO", "PE",
    "NZ",
];

const REGION_TAG_PREFIXES: &[&str] = &["AM", "NA", "EU", "LA", "OC"];

const FAST_PLATFORM_PREFIXES: &[&str] = &[
    "RK", "GO", "TUBI", "PLUTO", "XUMO", "PLEX", "STIRR", "FREEVEE", "GLANCE", "ADULT", "EROTIC",
    "PRIME", "GOLD", "VIP",
];

const CALLSIGN_DENYLIST: &[&str] = &[
    "WWE", "WWF", "WCW", "EAST", "WAR", "WARS", "WARM", "WASH", "WATCH", "WAVE", "WAVES", "WAY",
    "WAYS", "WEB", "WEEK", "WELL", "WENT", "WERE", "WEST", "WHAT", "WHEN", "WHERE", "WHICH",
    "WHILE", "WHITE", "WHO", "WHY", "WIDE", "WIFE", "WILD", "WILL", "WIND", "WINE", "WING",
    "WINGS", "WINS", "WIRE", "WISE", "WISH", "WITH", "WOLF", "WOMAN", "WOMEN", "WOOD", "WORD",
    "WORDS", "WORK", "WORKS", "WORLD", "WORM", "WORN", "WRAP", "KEEN", "KEEP", "KEPT", "KEY",
    "KEYS", "KICK", "KID", "KIDS", "KILL", "KIND", "KING", "KINGS", "KISS", "KITE", "KNEE",
    "KNEW", "KNOW", "KNOWN",
];

const COMMON_WORDS: &[&str] = &[
    "the",
    "and",
    "of",
    "in",
    "on",
    "at",
    "to",
    "for",
    "a",
    "an",
    "network",
    "channel",
    "television",
];

const NON_DISTINCTIVE_TOKENS: &[&str] = &["live", "now", "new"];

const US_MX_SHARED: &[&str] = &[
    "univision",
    "unimas",
    "telemundo",
    "galavision",
    "universo",
    "nbcuniverso",
    "tudn",
    "telexitos",
    "bandamax",
    "tlnovelas",
    "univisiontlnovelas",
    "telemundodeportes",
    "universonbc",
];

pub(super) fn normalize_country_token(token: &str) -> Option<&'static str> {
    let upper = token.to_ascii_uppercase();
    if let Some(&code) = KNOWN_COUNTRY_CODES.iter().find(|&&c| c == upper) {
        return Some(code);
    }
    match upper.as_str() {
        "USA" => Some("US"),
        "GBR" | "ENG" => Some("UK"),
        "CAN" => Some("CA"),
        "AUS" => Some("AU"),
        "MEX" => Some("MX"),
        "IRE" => Some("IE"),
        "GER" | "DEU" => Some("DE"),
        "FRA" => Some("FR"),
        "ITA" => Some("IT"),
        "ESP" => Some("ES"),
        "NLD" | "NED" => Some("NL"),
        "BRA" => Some("BR"),
        "IND" => Some("IN"),
        "ETH" => Some("ET"),
        "DOM" => Some("DO"),
        "PER" => Some("PE"),
        _ => None,
    }
}

fn country_name_to_code(name: &str) -> Option<&'static str> {
    let folded: String = name
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_uppercase();
    match folded.as_str() {
        "UNITED STATES" | "USA" => Some("US"),
        "UNITED KINGDOM" | "GREAT BRITAIN" => Some("UK"),
        "CANADA" => Some("CA"),
        "AUSTRALIA" => Some("AU"),
        "GERMANY" => Some("DE"),
        "FRANCE" => Some("FR"),
        "ITALY" => Some("IT"),
        "SPAIN" | "ESPANA" => Some("ES"),
        "NETHERLANDS" | "HOLLAND" => Some("NL"),
        "BRAZIL" => Some("BR"),
        "MEXICO" => Some("MX"),
        "INDIA" => Some("IN"),
        "IRELAND" => Some("IE"),
        "SWEDEN" => Some("SE"),
        "NORWAY" => Some("NO"),
        "DENMARK" => Some("DK"),
        "PORTUGAL" => Some("PT"),
        "POLAND" => Some("PL"),
        "AUSTRIA" => Some("AT"),
        "SWITZERLAND" => Some("CH"),
        "BELGIUM" => Some("BE"),
        "FINLAND" => Some("FI"),
        "TURKEY" | "TURKIYE" => Some("TR"),
        "GREECE" => Some("GR"),
        "IRAN" => Some("IR"),
        "ALBANIA" => Some("AL"),
        "BULGARIA" => Some("BG"),
        "ROMANIA" => Some("RO"),
        "RUSSIA" => Some("RU"),
        "AZERBAIJAN" => Some("AZ"),
        "CROATIA" => Some("HR"),
        "THAILAND" => Some("TH"),
        "SERBIA" => Some("RS"),
        "NORTH MACEDONIA" | "MACEDONIA" => Some("MK"),
        "ISRAEL" => Some("IL"),
        "COLOMBIA" => Some("CO"),
        "COSTA RICA" => Some("CR"),
        "CYPRUS" => Some("CY"),
        "JAPAN" => Some("JP"),
        "SOUTH KOREA" => Some("KR"),
        "CZECH REPUBLIC" | "CZECHIA" => Some("CZ"),
        "HUNGARY" => Some("HU"),
        "NEW ZEALAND" => Some("NZ"),
        "PHILIPPINES" => Some("PH"),
        "VIETNAM" | "VIET NAM" => Some("VN"),
        "PAKISTAN" => Some("PK"),
        "SLOVENIA" => Some("SI"),
        "ETHIOPIA" => Some("ET"),
        "QATAR" => Some("QA"),
        "DOMINICAN REPUBLIC" | "REPUBLICA DOMINICANA" => Some("DO"),
        "PERU" => Some("PE"),
        _ => None,
    }
}

fn is_zero_width(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{FE0E}'
            | '\u{FE0F}'
            | '\u{FEFF}'
    )
}

fn is_combining_mark(c: char) -> bool {
    matches!(
        c,
        '\u{0300}'..='\u{036F}'
            | '\u{1AB0}'..='\u{1AFF}'
            | '\u{1DC0}'..='\u{1DFF}'
            | '\u{20D0}'..='\u{20FF}'
            | '\u{FE20}'..='\u{FE2F}'
    )
}

fn is_decorative_char(c: char) -> bool {
    if c.is_ascii() {
        return false;
    }
    matches!(
        c,
        '\u{00B2}'
            | '\u{00B3}'
            | '\u{00B9}'
            | '\u{0262}'
            | '\u{026A}'
            | '\u{0274}'
            | '\u{0280}'
            | '\u{028F}'
            | '\u{0299}'
            | '\u{029C}'
            | '\u{029F}'
            | '\u{02B0}'..='\u{02FF}'
            | '\u{1D2C}'..='\u{1DBF}'
            | '\u{2070}'..='\u{209F}'
            | '\u{2500}'..='\u{27BF}'
            | '\u{2B00}'..='\u{2BFF}'
            | '\u{2C7C}'..='\u{2C7D}'
            | '\u{A700}'..='\u{A721}'
            | '\u{A7F8}'..='\u{A7FF}'
            | '\u{1F000}'..='\u{1FAFF}'
    )
}

fn is_delimiter_sep(c: char) -> bool {
    matches!(c, ':' | '-' | '|' | '┃' | '│' | '/')
}

fn strip_zero_width(input: &str) -> String {
    if input.is_ascii() {
        return input.to_owned();
    }
    input.chars().filter(|&c| !is_zero_width(c)).collect()
}

fn strip_leading_bar_tag(input: &str) -> &str {
    let trimmed = input.trim_start();
    let Some(first) = trimmed.chars().next() else {
        return trimmed;
    };
    if first != '┃' && first != '│' {
        return trimmed;
    }
    let rest = &trimmed[first.len_utf8()..];
    if let Some(end) = rest.find(|c| c == '┃' || c == '│') {
        rest[end + rest[end..].chars().next().map_or(1, char::len_utf8)..].trim_start()
    } else {
        trimmed
    }
}

fn normalize_emoji(input: &str) -> String {
    if input.is_ascii() {
        return input.to_owned();
    }
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    for (i, &c) in chars.iter().enumerate() {
        if c == '⚽' {
            let prev_alpha = i > 0 && chars[i - 1].is_ascii_alphabetic();
            let next_alpha = i + 1 < chars.len() && chars[i + 1].is_ascii_alphabetic();
            if prev_alpha && next_alpha {
                out.push('o');
            }
            continue;
        }
        if matches!(c, '♬' | '☾' | '⭐' | '★' | '◉' | '●' | '▶') {
            continue;
        }
        out.push(c);
    }
    out
}

fn strip_stylized_and_nfkd(input: &str) -> String {
    if input.is_ascii() {
        return input.to_owned();
    }
    let mut kept = Vec::new();
    for tok in input.split_whitespace() {
        let has_decorative = tok.chars().any(is_decorative_char);
        let has_ascii_alnum = tok.chars().any(|c| c.is_ascii_alphanumeric());
        let only_decorative_or_punct = tok
            .chars()
            .all(|c| is_decorative_char(c) || (c.is_ascii() && !c.is_ascii_alphanumeric()));
        if has_decorative && only_decorative_or_punct && !has_ascii_alnum {
            continue;
        }
        let cleaned: String = tok
            .chars()
            .map(|c| {
                if is_decorative_char(c) {
                    ' '
                } else {
                    c
                }
            })
            .collect();
        let trimmed = cleaned.trim();
        if !trimmed.is_empty() {
            kept.push(trimmed.to_owned());
        }
    }
    kept.join(" ")
        .nfkd()
        .filter(|&c| !is_combining_mark(c))
        .collect()
}

pub(crate) fn extract_quality(name: &str) -> QualityRank {
    let mut best = QualityRank::Unknown;
    let mut promote = |rank: QualityRank| {
        if rank > best {
            best = rank;
        }
    };

    if name.contains('⁴') && name.contains('ᴷ') {
        promote(QualityRank::FourK);
    }
    if name.contains("ᵁᴴᴰ") {
        promote(QualityRank::Uhd);
    }
    if name.contains("ᶠᴴᴰ") {
        promote(QualityRank::Fhd);
    }
    if name.contains("ᴴᴰ") {
        promote(QualityRank::Hd);
    }

    let cleaned = strip_zero_width(name);
    for raw_tok in cleaned.split(|c: char| !c.is_ascii_alphanumeric()) {
        if raw_tok.is_empty() {
            continue;
        }
        let upper = raw_tok.to_ascii_uppercase();
        match upper.as_str() {
            "4K" | "8K" | "2160P" | "3840P" | "4320P" | "US4K" | "UK4K" => {
                promote(QualityRank::FourK)
            }
            "UHD" | "USUHD" | "UKUHD" => promote(QualityRank::Uhd),
            "FHD" | "1080P" | "1080I" | "USFHD" | "UKFHD" => promote(QualityRank::Fhd),
            "HD" | "720P" | "720I" | "USHD" | "UKHD" => promote(QualityRank::Hd),
            "SD" | "480P" | "480I" | "576P" | "576I" | "USSD" | "UKSD" => promote(QualityRank::Sd),
            _ => {}
        }
    }
    best
}

pub(crate) fn is_group_header(name: &str) -> bool {
    let bytes = name.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if matches!(b, b'#' | b'=' | b'*') && i + 1 < bytes.len() && bytes[i + 1] == b {
            return true;
        }
        if b == b'|' && i + 2 < bytes.len() && bytes[i + 1] == b'|' && bytes[i + 2] == b'|' {
            return true;
        }
        i += 1;
    }
    false
}

fn match_delimited_prefix(input: &str) -> Option<(&str, &str)> {
    let s = input.trim_start();
    let first = s.chars().next()?;
    let close = match first {
        '(' => ')',
        '[' => ']',
        '|' => '|',
        '┃' => '┃',
        '│' => '│',
        _ => return None,
    };
    let rest = &s[first.len_utf8()..];
    let end = rest.find(close)?;
    let inner = rest[..end].trim();
    let after = rest[end + close.len_utf8()..].trim_start();
    Some((inner, after))
}

pub(super) fn strip_trailing_country(input: &str) -> Option<(&str, &'static str)> {
    let s = input.trim_end();
    for (open, close) in [('(', ')'), ('[', ']')] {
        if let Some(stripped) = s.strip_suffix(close) {
            if let Some(pos) = stripped.rfind(open) {
                let inner = stripped[pos + 1..].trim();
                if let Some(cc) = normalize_country_token(inner) {
                    return Some((stripped[..pos].trim_end(), cc));
                }
            }
        }
    }
    for sep in ['|', '┃', '│', '-'] {
        if let Some((head, tail)) = s.rsplit_once(sep) {
            let candidate = tail.trim();
            if (2..=3).contains(&candidate.len())
                && candidate.chars().all(|c| c.is_ascii_alphabetic())
            {
                if let Some(cc) = normalize_country_token(candidate) {
                    return Some((head.trim_end(), cc));
                }
            }
        }
    }
    None
}

pub(super) fn detect_leading_country_and_rest(input: &str) -> Option<(&'static str, &str)> {
    let s = input.trim_start();
    if s.is_empty() {
        return None;
    }

    if let Some((inner, after)) = match_delimited_prefix(s) {
        let parts: Vec<&str> = inner.split_whitespace().collect();
        if parts.len() == 2 && parts[0].eq_ignore_ascii_case("PLUTO") {
            if let Some(cc) =
                normalize_country_token(parts[1]).or_else(|| country_name_to_code(parts[1]))
            {
                return Some((cc, after));
            }
        }
        if parts.len() == 2
            && REGION_TAG_PREFIXES
                .iter()
                .any(|p| p.eq_ignore_ascii_case(parts[0]))
        {
            if let Some(cc) = normalize_country_token(parts[1]) {
                return Some((cc, after));
            }
        }
        if parts.len() == 1 && (2..=3).contains(&parts[0].len()) {
            if let Some(cc) = normalize_country_token(parts[0]) {
                return Some((cc, after));
            }
        }
    }

    let first_word_end = s
        .find(|c: char| !c.is_ascii_alphabetic())
        .unwrap_or(s.len());
    let first_word = &s[..first_word_end];
    let after_first = &s[first_word_end..];

    if REGION_TAG_PREFIXES
        .iter()
        .any(|p| p.eq_ignore_ascii_case(first_word))
        && after_first.starts_with(char::is_whitespace)
    {
        let tail = after_first.trim_start();
        let second_end = tail
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(tail.len());
        let second_word = &tail[..second_end];
        let after_second = &tail[second_end..];
        if (2..=3).contains(&second_word.len()) {
            if let Some(cc) = normalize_country_token(second_word) {
                let rem = after_second.trim_start();
                let rem = if rem.starts_with(is_delimiter_sep) {
                    rem[rem.chars().next().map_or(1, char::len_utf8)..].trim_start()
                } else {
                    rem
                };
                if !rem.is_empty() {
                    return Some((cc, rem));
                }
            }
        }
    }

    if (2..=3).contains(&first_word.len()) {
        let after_ws = after_first.trim_start();
        if let Some(sep) = after_ws.chars().next().filter(|&c| is_delimiter_sep(c)) {
            if let Some(cc) = normalize_country_token(first_word) {
                let rem = after_ws[sep.len_utf8()..].trim_start();
                return Some((cc, rem));
            }
        }
    }

    if first_word.len() >= 4 {
        let upper = first_word.to_ascii_uppercase();
        for prefix in ["US", "UK"] {
            if let Some(suffix) = upper.strip_prefix(prefix) {
                if matches!(suffix, "SD" | "HD" | "FHD" | "UHD" | "FD" | "HEVC" | "4K" | "8K") {
                    let rem = after_first.trim_start();
                    let rem = if rem.starts_with(is_delimiter_sep) {
                        rem[rem.chars().next().map_or(1, char::len_utf8)..].trim_start()
                    } else {
                        rem
                    };
                    if let Some(cc) = normalize_country_token(prefix) {
                        return Some((cc, rem));
                    }
                }
            }
        }
    }

    if after_first.starts_with(char::is_whitespace) {
        let rem = after_first.trim_start();
        if first_word.eq_ignore_ascii_case("USA") {
            let next_word = rem.split_whitespace().next().unwrap_or_default();
            if !next_word.eq_ignore_ascii_case("NETWORK") && !rem.is_empty() {
                return Some(("US", rem));
            }
        } else if BARE_COUNTRY_PREFIXES
            .iter()
            .any(|p| p.eq_ignore_ascii_case(first_word))
            && !rem.is_empty()
        {
            if let Some(cc) = normalize_country_token(first_word) {
                return Some((cc, rem));
            }
        }
    }

    None
}

pub(crate) fn us_guide_key(name: &str, group: Option<&str>) -> Option<live_match::NameKey> {
    let (country, station) = detect_leading_country_and_rest(name)?;
    if country != "US" || group.and_then(detect_category_country).is_some_and(|market| market != "US") {
        return None;
    }
    Some(live_match::name_key(station))
}

pub(super) fn guide_station(name: &str) -> Option<String> {
    let label = detect_leading_country_and_rest(name).map_or(name, |(_, rest)| rest);
    let label = strip_trailing_country(label).map_or(label, |(rest, _)| rest);
    let folded = label.to_lowercase();
    let mut words: Vec<_> = folded.split_whitespace().collect();
    let mut edition = None;
    while let Some(&word) = words.last() {
        let token = word.strip_prefix('(').and_then(|s| s.strip_suffix(')'))
            .or_else(|| word.strip_prefix('[').and_then(|s| s.strip_suffix(']')))
            .unwrap_or(word);
        if matches!(token, "hd" | "fhd" | "uhd" | "sd" | "4k" | "8k" | "720p" | "1080p" | "1080i") {
            words.pop();
            continue;
        }
        let feed = match word {
            "west" | "(west)" | "(w)" | "pacific" | "(pacific)" => "west",
            "east" | "(east)" | "(e)" => "east",
            _ => break,
        };
        if edition.replace(feed).is_some() {
            return None;
        }
        words.pop();
    }
    if words.is_empty() {
        return None;
    }
    if let Some(feed) = edition {
        words.push(feed);
    }
    Some(words.join(" "))
}

pub(crate) fn detect_stream_country(name: &str) -> Option<&'static str> {
    let cleaned = strip_zero_width(name);
    let trimmed = strip_leading_bar_tag(&cleaned);
    if let Some((cc, _)) = detect_leading_country_and_rest(trimmed) {
        return Some(cc);
    }
    if let Some((_, cc)) = strip_trailing_country(trimmed) {
        return Some(cc);
    }
    let mut rest = trimmed;
    while let Some(open) = rest.find('(') {
        let tail = &rest[open + 1..];
        let Some(close) = tail.find(')') else {
            break;
        };
        let inside = tail[..close].trim();
        if let Some(cc) = country_name_to_code(inside) {
            return Some(cc);
        }
        rest = &tail[close + 1..];
    }
    None
}

pub(crate) fn detect_category_country(category: &str) -> Option<&'static str> {
    let cleaned = strip_zero_width(category);
    let trimmed = strip_leading_bar_tag(&cleaned);
    if let Some(cc) = detect_stream_country(trimmed) {
        return Some(cc);
    }
    if let Some(cc) = country_name_to_code(trimmed) {
        return Some(cc);
    }
    let words: Vec<&str> = trimmed
        .split(|c: char| !c.is_ascii_alphabetic())
        .filter(|w| !w.is_empty())
        .collect();
    if words.len() >= 2 {
        let pair = format!("{} {}", words[0], words[1]);
        if let Some(cc) = country_name_to_code(&pair) {
            return Some(cc);
        }
    }
    if let Some(first) = words.first() {
        if let Some(cc) = country_name_to_code(first) {
            return Some(cc);
        }
    }
    None
}

pub(crate) fn detect_timeshift(name: &str) -> Option<u8> {
    let bytes = name.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] == b'+' {
            let mut j = i + 1;
            let mut spaces = 0;
            while j < bytes.len() && bytes[j] == b' ' && spaces < 2 {
                j += 1;
                spaces += 1;
            }
            let start = j;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > start && j - start <= 2 {
                let boundary_after = j == bytes.len() || !bytes[j].is_ascii_alphanumeric();
                if boundary_after {
                    if let Ok(val) = name[start..j].parse::<u8>() {
                        if val > 0 {
                            return Some(val);
                        }
                    }
                }
            }
        }
    }
    None
}

pub(crate) fn has_brand_plus(name: &str) -> bool {
    let bytes = name.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] != b'+' {
            continue;
        }
        let mut j = i + 1;
        while j < bytes.len() && bytes[j] == b' ' {
            j += 1;
        }
        let is_shift_digits = j < bytes.len()
            && bytes[j].is_ascii_digit()
            && {
                let mut k = j;
                while k < bytes.len() && bytes[k].is_ascii_digit() {
                    k += 1;
                }
                k - j <= 2 && (k == bytes.len() || !bytes[k].is_ascii_alphanumeric())
            };
        if !is_shift_digits {
            return true;
        }
    }
    false
}

pub(crate) fn detect_region(name: &str) -> RegionFlags {
    let lower = name.to_ascii_lowercase();
    let mut flags = RegionFlags::default();

    let mut rest = lower.as_str();
    while let Some(open) = rest.find('(') {
        let tail = &rest[open + 1..];
        let Some(close) = tail.find(')') else {
            break;
        };
        let inner = tail[..close].trim();
        match inner {
            "e" | "east" | "eastern" => flags.east = true,
            "w" | "west" => flags.west = true,
            "p" | "pacific" => flags.pacific = true,
            _ => {}
        }
        rest = &tail[close + 1..];
    }

    for word in lower.split(|c: char| !c.is_ascii_alphanumeric()) {
        match word {
            "east" | "eastern" => flags.east = true,
            "west" => flags.west = true,
            "pacific" => flags.pacific = true,
            _ => {}
        }
    }
    flags
}

fn region_compatible(query: RegionFlags, cand: RegionFlags, callsign_anchored: bool) -> bool {
    if callsign_anchored {
        return true;
    }
    if query.east {
        if (cand.west || cand.pacific) && !cand.east {
            return false;
        }
        return true;
    }
    if query.west {
        if cand.east && !cand.west && !cand.pacific {
            return false;
        }
        if !cand.any() {
            return false;
        }
        return true;
    }
    if query.pacific {
        if (cand.east || cand.west) && !cand.pacific {
            return false;
        }
        if !cand.any() {
            return false;
        }
        return true;
    }
    !(cand.west || cand.pacific)
}

fn is_callsign_denylisted(cs: &str) -> bool {
    CALLSIGN_DENYLIST.contains(&cs)
}

pub(crate) fn normalize_callsign(cs: &str) -> String {
    let upper = cs.to_ascii_uppercase();
    for suffix in ["-TV", "-CD", "-LP", "-DT", "-LD"] {
        if let Some(stem) = upper.strip_suffix(suffix) {
            return stem.to_owned();
        }
    }
    upper
}

fn parse_callsign_candidate(raw: &str, allow_three_letter: bool) -> Option<(String, bool)> {
    let upper = raw.trim().to_ascii_uppercase();
    let (stem, has_suffix) = match upper.split_once('-') {
        Some((left, right)) if matches!(right, "TV" | "CD" | "LP" | "DT" | "LD") => (left, true),
        _ => (upper.as_str(), false),
    };
    let min_len = if allow_three_letter || has_suffix { 3 } else { 4 };
    if !(min_len..=5).contains(&stem.len()) {
        return None;
    }
    let bytes = stem.as_bytes();
    if !matches!(bytes[0], b'K' | b'W') || !bytes.iter().all(u8::is_ascii_alphabetic) {
        return None;
    }
    if !has_suffix && is_callsign_denylisted(stem) {
        return None;
    }
    Some((upper, has_suffix))
}

pub(crate) fn extract_callsign(name: &str) -> (Option<String>, bool) {
    let cleaned = strip_zero_width(name);
    let mut s = cleaned.trim();
    if let Some((prefix, rest)) = s.split_once('-') {
        if prefix.len() >= 2
            && prefix.as_bytes()[0].eq_ignore_ascii_case(&b'D')
            && prefix[1..].bytes().all(|b| b.is_ascii_digit())
        {
            s = rest.trim_start();
        }
    }
    if let Some((_, rest)) = detect_leading_country_and_rest(s) {
        s = rest;
    }

    let mut scan = s;
    while let Some(open) = scan.find('(') {
        let tail = &scan[open + 1..];
        let Some(close) = tail.find(')') else {
            break;
        };
        let inside = tail[..close].trim();
        let first_part = inside.split_whitespace().next().unwrap_or_default();
        if let Some((cs, _)) = parse_callsign_candidate(first_part, true) {
            return (Some(cs), true);
        }
        scan = &tail[close + 1..];
    }

    let trimmed_end = s.trim_end();
    let last_token = trimmed_end
        .split(|c: char| c.is_whitespace() || matches!(c, '|' | ':' | '/' | '(' | ')' | '[' | ']'))
        .rfind(|t| !t.is_empty())
        .unwrap_or_default();
    let last_token = last_token.split('.').next().unwrap_or(last_token);
    if let Some((cs, _)) = parse_callsign_candidate(last_token, false) {
        return (Some(cs), true);
    }
    if let Some((cs, true)) = parse_callsign_candidate(last_token, true) {
        return (Some(cs), true);
    }

    for tok in s.split(|c: char| !c.is_ascii_alphanumeric() && c != '-') {
        if let Some((cs, has_suffix)) = parse_callsign_candidate(tok, false) {
            return (Some(cs), has_suffix);
        }
    }
    (None, false)
}

fn networks_named(name: &str) -> HashSet<&'static str> {
    let mut found = HashSet::new();
    for tok in name.split(|c: char| !c.is_ascii_alphanumeric()) {
        if tok.is_empty() {
            continue;
        }
        let upper = tok.to_ascii_uppercase();
        let letters: String = upper.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
        let rest = &upper[letters.len()..];
        if !rest.is_empty() && !rest.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        match letters.as_str() {
            "ABC" => {
                found.insert("ABC");
            }
            "NBC" => {
                found.insert("NBC");
            }
            "CBS" => {
                found.insert("CBS");
            }
            "FOX" => {
                found.insert("FOX");
            }
            "CW" => {
                found.insert("CW");
            }
            "PBS" => {
                found.insert("PBS");
            }
            "MY" | "MYTV" | "MYNETWORK" => {
                found.insert("MY");
            }
            _ => {}
        }
    }
    found
}

fn network_conflicts(channel_name: &str, stream_name: &str) -> bool {
    let ch = networks_named(channel_name);
    if ch.len() != 1 {
        return false;
    }
    let st = networks_named(stream_name);
    !st.is_empty() && ch.is_disjoint(&st)
}

fn is_quality_or_noise_token(tok: &str) -> bool {
    let upper = tok.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "4K" | "8K"
            | "UHD"
            | "FHD"
            | "HD"
            | "HDR"
            | "HEVC"
            | "SD"
            | "FD"
            | "RAW"
            | "H264"
            | "H265"
            | "60FPS"
            | "50FPS"
            | "30FPS"
            | "UNKNOWN"
            | "UNK"
            | "SLOW"
            | "DEAD"
            | "BACKUP"
            | "VIP"
    ) {
        return true;
    }
    if (4..=5).contains(&upper.len()) {
        let bytes = upper.as_bytes();
        let last = bytes[bytes.len() - 1];
        if (last == b'P' || last == b'I') && bytes[..bytes.len() - 1].iter().all(u8::is_ascii_digit)
        {
            return true;
        }
    }
    false
}

fn strip_parenthetical_groups(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut depth = 0usize;
    let mut sq_depth = 0usize;
    for c in input.chars() {
        match c {
            '(' => {
                depth += 1;
                out.push(' ');
            }
            ')' if depth > 0 => {
                depth -= 1;
                out.push(' ');
            }
            '[' => {
                sq_depth += 1;
                out.push(' ');
            }
            ']' if sq_depth > 0 => {
                sq_depth -= 1;
                out.push(' ');
            }
            _ if depth == 0 && sq_depth == 0 => out.push(c),
            _ => {}
        }
    }
    out
}

fn split_camel_and_digits(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len() + 8);
    let mut lower_run = 0usize;
    for (i, &c) in chars.iter().enumerate() {
        if i > 0 {
            let prev = chars[i - 1];
            let next = chars.get(i + 1).copied();
            if (prev.is_ascii_alphabetic() && c.is_ascii_digit())
                || (prev.is_ascii_digit() && c.is_ascii_alphabetic())
            {
                out.push(' ');
            } else if prev.is_ascii_lowercase()
                && c.is_ascii_uppercase()
                && next.is_some_and(|n| n.is_ascii_lowercase())
            {
                out.push(' ');
            } else if prev.is_ascii_lowercase()
                && lower_run >= 4
                && c.is_ascii_uppercase()
                && next.is_some_and(|n| n.is_ascii_uppercase())
            {
                out.push(' ');
            }
        }
        if c.is_ascii_lowercase() {
            lower_run += 1;
        } else {
            lower_run = 0;
        }
        out.push(c);
    }
    out
}

pub(super) fn number_word_to_digit(word: &str) -> Option<&'static str> {
    match word {
        "one" => Some("1"),
        "two" => Some("2"),
        "three" => Some("3"),
        "four" => Some("4"),
        "five" => Some("5"),
        "six" => Some("6"),
        "seven" => Some("7"),
        "eight" => Some("8"),
        "nine" => Some("9"),
        "ten" => Some("10"),
        "eleven" => Some("11"),
        "twelve" => Some("12"),
        _ => None,
    }
}

pub(crate) fn normalize_name(name: &str) -> String {
    let cleaned = strip_zero_width(name);
    let mut s = strip_leading_bar_tag(&cleaned).to_owned();
    s = normalize_emoji(&s);
    s = strip_stylized_and_nfkd(&s);

    loop {
        let trimmed = s.trim_start();
        if let Some((_, rest)) = detect_leading_country_and_rest(trimmed) {
            if rest.len() < trimmed.len() {
                s = rest.to_owned();
                continue;
            }
        }
        let first_end = trimmed
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(trimmed.len());
        let first = &trimmed[..first_end];
        let after = trimmed[first_end..].trim_start();
        if FAST_PLATFORM_PREFIXES
            .iter()
            .any(|p| p.eq_ignore_ascii_case(first))
        {
            if let Some(sep) = after.chars().next().filter(|&c| is_delimiter_sep(c)) {
                s = after[sep.len_utf8()..].trim_start().to_owned();
                continue;
            }
        }
        break;
    }

    if let Some((head, _)) = strip_trailing_country(&s) {
        s = head.to_owned();
    }

    let without_parens = strip_parenthetical_groups(&s);
    let spaced = split_camel_and_digits(&without_parens);

    let chars: Vec<char> = spaced.chars().collect();
    let mut punctuation_cleaned = String::with_capacity(spaced.len());
    for (i, &c) in chars.iter().enumerate() {
        if c == '+' {
            punctuation_cleaned.push('+');
        } else if c == '.' {
            let prev_digit = i > 0 && chars[i - 1].is_ascii_digit();
            let next_digit = i + 1 < chars.len() && chars[i + 1].is_ascii_digit();
            if prev_digit && next_digit {
                punctuation_cleaned.push('.');
            } else {
                punctuation_cleaned.push(' ');
            }
        } else if c == '&' {
            punctuation_cleaned.push_str(" & ");
        } else if c.is_alphanumeric() {
            punctuation_cleaned.push(c);
        } else {
            punctuation_cleaned.push(' ');
        }
    }

    let raw_tokens: Vec<&str> = punctuation_cleaned.split_whitespace().collect();
    let mut tokens: Vec<String> = Vec::new();
    let mut i = 0;
    while i < raw_tokens.len() {
        let raw = raw_tokens[i];
        let lower = raw.to_ascii_lowercase();
        let next_lower = raw_tokens.get(i + 1).map(|t| t.to_ascii_lowercase());
        let digits_only = !lower.is_empty() && lower.chars().all(|c| c.is_ascii_digit());
        let split_quality = (digits_only && matches!(next_lower.as_deref(), Some("k" | "p" | "i")))
            || (digits_only && next_lower.as_deref() == Some("fps"))
            || (lower == "h" && matches!(next_lower.as_deref(), Some("264" | "265")));
        if split_quality {
            i += 2;
            continue;
        }
        i += 1;
        if lower == "+" {
            if let Some(prev) = tokens.last_mut() {
                if !prev.ends_with('+') {
                    prev.push('+');
                }
            }
            continue;
        }
        if is_quality_or_noise_token(&lower) {
            continue;
        }
        if matches!(
            lower.as_str(),
            "east" | "eastern" | "west" | "pacific" | "central" | "mountain" | "atlantic"
        ) {
            if lower == "central" && tokens.last().is_some_and(|t| t == "comedy" || t == "justice")
            {
                tokens.push(lower);
            } else if lower == "atlantic" && tokens.last().is_some_and(|t| t == "the") {
                tokens.push(lower);
            }
            continue;
        }
        if let Some(digit) = number_word_to_digit(&lower) {
            tokens.push(digit.to_owned());
        } else {
            tokens.push(lower);
        }
    }

    if tokens.len() > 1 && tokens.first().is_some_and(|t| t == "the") {
        tokens.remove(0);
    }
    while tokens.len() > 1
        && tokens
            .last()
            .is_some_and(|t| matches!(t.as_str(), "network" | "channel" | "tv"))
    {
        tokens.pop();
    }

    tokens.join(" ")
}

fn nospace_key(normalized_lower: &str) -> String {
    normalized_lower
        .chars()
        .filter(|&c| !c.is_whitespace() && c != '&' && c != '-')
        .collect()
}

pub(crate) fn fold_key(name: &str) -> String {
    strip_stylized_and_nfkd(name)
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

pub(crate) fn process_for_matching(normalized: &str) -> String {
    let mut tokens: Vec<&str> = normalized
        .split(|c: char| !c.is_alphanumeric() && c != '+')
        .filter(|t| !t.is_empty())
        .collect();
    tokens.sort_unstable();
    tokens.join(" ")
}

pub(crate) fn normalize_for_dedup(name: &str) -> String {
    let norm = normalize_name(name);
    let region = detect_region(name);
    let shift = detect_timeshift(name);
    let mut key = nospace_key(&norm);
    if region.west && !region.east {
        key.push_str(":west");
    } else if region.pacific && !region.east {
        key.push_str(":pacific");
    }
    if let Some(s) = shift {
        key.push_str(&format!(":+{s}"));
    }
    key
}

pub(crate) fn levenshtein_similarity(a: &str, b: &str, min_ratio: f64) -> f64 {
    let mut s1: Vec<char> = a.chars().collect();
    let mut s2: Vec<char> = b.chars().collect();
    if s1.is_empty() || s2.is_empty() {
        return 0.0;
    }
    if s1.len() < s2.len() {
        std::mem::swap(&mut s1, &mut s2);
    }
    let len1 = s1.len();
    let len2 = s2.len();
    let max_len = len1 as f64;

    if min_ratio > 0.0 {
        let max_possible = (len1 - (len1 - len2)) as f64 / max_len;
        if max_possible < min_ratio {
            return 0.0;
        }
    }

    let mut prev: Vec<usize> = (0..=len2).collect();
    let mut curr = vec![0usize; len2 + 1];

    for (i, &c1) in s1.iter().enumerate() {
        curr[0] = i + 1;
        let mut row_min = curr[0];
        for (j, &c2) in s2.iter().enumerate() {
            let cost = usize::from(c1 != c2);
            let del = prev[j + 1] + 1;
            let ins = curr[j] + 1;
            let sub = prev[j] + cost;
            let val = del.min(ins).min(sub);
            curr[j + 1] = val;
            if val < row_min {
                row_min = val;
            }
        }
        if min_ratio > 0.0 {
            let remaining = len1 - i - 1;
            let best_possible_dist = row_min.saturating_sub(remaining);
            let best_possible_ratio = (len1 - best_possible_dist) as f64 / max_len;
            if best_possible_ratio < min_ratio {
                return 0.0;
            }
        }
        std::mem::swap(&mut prev, &mut curr);
    }

    let dist = prev[len2];
    (len1 - dist) as f64 / max_len
}

fn length_scaled_threshold(base: i32, shorter_len: usize) -> i32 {
    if shorter_len <= 4 {
        base.max(95)
    } else if shorter_len <= 8 {
        base.max(90)
    } else {
        base
    }
}

fn is_distinctive_token(tok: &str) -> bool {
    !NON_DISTINCTIVE_TOKENS.contains(&tok)
        && (tok.chars().count() >= 4
            || (tok.bytes().all(|b| b.is_ascii_digit()) && tok.len() >= 2))
}

fn extract_sibling_numbers(normalized: &str) -> Vec<u32> {
    normalized
        .split_whitespace()
        .filter_map(|tok| {
            let clean = tok.trim_end_matches('+');
            if !clean.is_empty() && clean.bytes().all(|b| b.is_ascii_digit()) {
                clean.parse::<u32>().ok().filter(|&n| !(1900..=2099).contains(&n))
            } else {
                None
            }
        })
        .collect()
}

fn sibling_numbers_compatible(query_nums: &[u32], cand_nums: &[u32]) -> bool {
    if query_nums == cand_nums {
        return true;
    }
    if !query_nums.is_empty() && !cand_nums.is_empty() {
        return false;
    }
    let only = if query_nums.is_empty() {
        cand_nums
    } else {
        query_nums
    };
    !only.iter().any(|&n| (1..=20).contains(&n))
}

fn has_token_overlap_majority(str_a: &str, str_b: &str) -> bool {
    let meaningful = |t: &str| {
        !COMMON_WORDS.contains(&t)
            && (t.chars().count() >= 2 || t.bytes().all(|b| b.is_ascii_digit()))
    };
    let tokens_a: HashSet<&str> = str_a.split_whitespace().filter(|t| meaningful(t)).collect();
    let tokens_b: HashSet<&str> = str_b.split_whitespace().filter(|t| meaningful(t)).collect();
    if tokens_a.is_empty() || tokens_b.is_empty() {
        return true;
    }
    let shared = tokens_a.intersection(&tokens_b).count();
    if shared == 0 {
        return false;
    }
    let smaller = tokens_a.len().min(tokens_b.len());
    if shared * 2 <= smaller {
        return false;
    }

    let unique_a: Vec<&str> = tokens_a.difference(&tokens_b).copied().collect();
    let unique_b: Vec<&str> = tokens_b.difference(&tokens_a).copied().collect();

    if unique_a.is_empty() && unique_b.iter().any(|t| is_distinctive_token(t)) {
        return false;
    }
    if unique_b.is_empty() && unique_a.iter().any(|t| is_distinctive_token(t)) {
        return false;
    }
    if !unique_a.is_empty()
        && !unique_b.is_empty()
        && unique_a
            .iter()
            .chain(unique_b.iter())
            .any(|t| t.chars().count() >= 4)
    {
        return false;
    }
    let is_num_tok = |t: &&str| {
        t.bytes().all(|b| b.is_ascii_digit())
            || matches!(
                *t,
                "first" | "second" | "third" | "fourth" | "fifth"
            )
    };
    if unique_a.iter().any(is_num_tok) && unique_b.iter().any(is_num_tok) {
        return false;
    }
    true
}

fn builtin_global_aliases() -> &'static [(&'static str, &'static [&'static str])] {
    &[
        ("ABC News Live", &["ABC News", "ABC News Live"]),
        ("AccuWeather", &["AccuWeather", "Accu Weather"]),
        ("BBC News", &["BBC News", "BBC World News"]),
        ("Bloomberg TV", &["Bloomberg", "Bloomberg Television", "Bloomberg TV"]),
        ("Bloomberg Television", &["Bloomberg", "Bloomberg TV", "Bloomberg Television"]),
        ("CNN", &["CNN", "CNN US", "CNN USA"]),
        ("CNN En Español", &["CNN Espanol", "CNN en Espanol", "CNN Spanish"]),
        ("CNNi", &["CNN International", "CNNi"]),
        ("CNN International", &["CNN International", "CNNi"]),
        ("CNBC", &["CNBC", "CNBC US"]),
        ("C-SPAN", &["C-SPAN", "CSPAN", "C SPAN"]),
        ("C-SPAN2", &["C-SPAN 2", "CSPAN 2", "C SPAN 2", "C-SPAN2"]),
        ("FOX Business Network", &["Fox Business", "FBN", "FOX Business"]),
        ("FOX News Channel", &["Fox News", "FNC", "FOX NEWS", "Fox News Channel"]),
        ("Fox News", &["Fox News", "FNC", "FOX NEWS", "Fox News Channel"]),
        ("E! Entertainment Television", &["E!", "E Entertainment", "E! Entertainment"]),
        ("E!", &["E!", "E Entertainment", "E! Entertainment", "E! Entertainment Television"]),
        ("FOX Weather", &["Fox Weather"]),
        ("HLN", &["HLN", "Headline News", "Headline News Network", "CNN HLN", "CNN Headline News"]),
        ("MSNBC", &["MSNBC", "MS Now", "MSNBC Now"]),
        ("MS Now", &["MSNBC", "MSNBC Now", "MS Now"]),
        ("Newsmax", &["Newsmax", "Newsmax TV"]),
        ("NewsNation", &["NewsNation", "News Nation", "WGN America", "WGN"]),
        ("WGN America", &["WGN America", "WGN", "NewsNation", "News Nation"]),
        ("Weather Channel", &["Weather Channel", "TWC", "The Weather Channel"]),
        ("Yahoo Finance", &["Yahoo Finance", "Yahoo Finance Live"]),
        ("ACC Network", &["ACC Network", "ACCN"]),
        ("Big Ten Network", &["Big Ten Network", "BTN", "Big 10 Network", "Big Ten"]),
        ("Big 10 Network", &["Big Ten Network", "BTN", "Big 10 Network", "Big Ten"]),
        ("CBS Sports Network", &["CBS Sports Network", "CBSSN", "CBS Sports"]),
        ("ESPN", &["ESPN", "ESPN US", "ESPN USA"]),
        ("ESPN2", &["ESPN 2", "ESPN2"]),
        ("ESPN 2", &["ESPN 2", "ESPN2"]),
        ("ESPNEWS", &["ESPN News", "ESPNEWS", "ESPNews"]),
        ("ESPNU", &["ESPNU", "ESPN U"]),
        ("ESPN+", &["ESPN+", "ESPN Plus"]),
        ("ESPN8: The Ocho", &["ESPN8 The Ocho", "ESPN 8 The Ocho", "ESPN Ocho"]),
        ("FanDuel TV", &["FanDuel TV", "FanDuel", "TVG"]),
        ("FS1", &["Fox Sports 1", "FS1", "FS 1", "Fox Sport 1"]),
        ("Fox Sports 1", &["Fox Sports 1", "FS1", "FS 1", "Fox Sport 1"]),
        ("FS2", &["Fox Sports 2", "FS2", "FS 2", "Fox Sport 2"]),
        ("Fox Sports 2", &["Fox Sports 2", "FS2", "FS 2", "Fox Sport 2"]),
        ("GOLF Channel", &["Golf Channel", "Golf Ch", "GOLF", "NBC Golf Channel", "NBC GOLF"]),
        ("Golf Channel", &["Golf Channel", "Golf Ch", "GOLF", "NBC Golf Channel", "NBC GOLF"]),
        ("MLB Network", &["MLB Network", "MLB Net", "MLBN"]),
        ("NBA TV", &["NBA TV", "NBATV"]),
        ("NFL Network", &["NFL Network", "NFL Net", "NFLN"]),
        ("NHL Network", &["NHL Network", "NHL Net", "NHLN"]),
        ("SEC Network", &["SEC Network", "SECN"]),
        ("Tennis Channel", &["Tennis Channel", "Tennis Ch"]),
        ("Tennis Channel HD", &["Tennis Channel", "Tennis Ch"]),
        ("TUDN", &["TUDN", "Univision Deportes", "Univision Deportes Network", "UDN"]),
        ("Univision Deportes", &["TUDN", "Univision Deportes", "Univision Deportes Network"]),
        ("Cinemax", &["Cinemax", "Cinemax US"]),
        ("Cinemax Action", &["Cinemax Action", "ActionMax", "Action Max"]),
        ("Cinemax Classics", &["Cinemax Classics", "5StarMax", "5 Star Max", "Five Star Max"]),
        ("Cinemax Hits HD", &["Cinemax Hits HD", "Cinemax Hits", "MoreMax", "More Max"]),
        ("Action Max", &["Action Max", "ActionMax", "Cinemax Action"]),
        ("Five Star Max", &["Five Star Max", "5StarMax", "5 Star Max", "Cinemax Classics"]),
        ("More Max", &["More Max", "MoreMax", "Cinemax Hits"]),
        ("FXM", &["FXM", "FX Movie Channel", "FXMovie", "Fox Movie Channel", "FXM Retro"]),
        ("FX Movie Channel", &["FXM", "FX Movie Channel", "FXMovie", "Fox Movie Channel"]),
        ("HBO", &["HBO", "HBO East", "HBO (East)"]),
        ("HBO East", &["HBO East", "HBO (East)", "HBO"]),
        ("HBO 2", &["HBO 2", "HBO2", "HBO Hits"]),
        ("HBO Hits HD East", &["HBO Hits East", "HBO Hits", "HBO 2", "HBO2"]),
        ("HBO Drama HD East", &["HBO Drama East", "HBO Drama", "HBO Signature"]),
        ("HBO Signature", &["HBO Signature", "HBO Drama"]),
        ("HBO Movies HD", &["HBO Movies", "HBO Movies East", "HBO Zone"]),
        ("HBO Zone", &["HBO Zone", "HBO Movies"]),
        ("HBO Comedy East HD", &["HBO Comedy East", "HBO Comedy"]),
        ("Paramount+ with SHOWTIME EAST", &["Showtime East", "Showtime (East)", "Showtime"]),
        ("Showtime (E)", &["Paramount+ with Showtime", "Showtime East", "Showtime"]),
        ("Showtime (W)", &["Paramount+ with Showtime (Pacific)", "Showtime West"]),
        ("Showtime 2", &["Showtime 2 East", "Showtime 2", "SHOWTIME 2"]),
        ("SHOWTIME EXTREME", &["Showtime Extreme", "SHO Extreme"]),
        ("Showtime Beyond", &["Showtime Beyond", "SHO BET", "SHOxBET", "Showtime BET"]),
        ("STARZ", &["Starz", "STARZ"]),
        ("STARZ Kids & Family", &["Starz Kids", "STARZ Kids & Family"]),
        ("STARZ ENCORE East", &["Starz Encore East", "Starz Encore"]),
        ("STARZ ENCORE West", &["Starz Encore West"]),
        ("STARZ ENCORE Westerns", &["Starz Encore Westerns", "StarzenCore Westerns"]),
        ("SundanceTV", &["Sundance", "SundanceTV", "Sundance TV"]),
        ("TCM", &["TCM", "Turner Classic Movies"]),
        ("Turner Classic Movies", &["Turner Classic Movies", "TCM"]),
        ("MGM+", &["MGM+", "MGM Plus", "MGM+ East", "EPIX", "Epix", "EPIX 1"]),
        ("MGM+ Hits", &["MGM+ Hits", "MGM Hits", "EPIX Hits"]),
        ("EPIX 1", &["EPIX", "Epix", "EPIX 1", "MGM+", "MGM+ East"]),
        ("EPIX 2", &["EPIX 2", "MGM 2", "MGM+ 2"]),
        ("EPIX Hits", &["EPIX Hits", "MGM+ Hits", "MGM Hits"]),
        ("EPIX Drive-In", &["EPIX Drive-In", "MGM+ Drive-In", "MGM Drive-In"]),
        ("The Movie Channel (E)", &["The Movie Channel", "Movie Channel East", "TMC", "TMC East"]),
        ("The Movie Channel (W)", &["The Movie Channel West", "Movie Channel West", "TMC West"]),
        ("Cartoon Network", &["Cartoon Network", "CN", "Cartoon Net"]),
        ("Cartoon Network East", &["Cartoon Network", "Cartoon Network East", "CN"]),
        ("Disney Channel", &["Disney Channel", "Disney Channel East", "Disney Ch"]),
        ("Disney Channel East", &["Disney Channel", "Disney Channel East", "Disney Ch"]),
        ("Disney+", &["Disney+", "Disney Plus"]),
        ("Disney Junior", &["Disney Junior", "Disney Jr"]),
        ("Disney Jr HD", &["Disney Junior", "Disney Jr"]),
        ("Nick Jr.", &["Nick Jr", "Nick Junior"]),
        ("Nickelodeon", &["Nickelodeon", "Nickelodeon East", "Nick", "Nick at Nite"]),
        ("Nickelodeon East", &["Nickelodeon", "Nickelodeon East", "Nick"]),
        ("A&E", &["A&E", "A and E", "AE"]),
        ("AMC", &["AMC", "AMC US"]),
        ("BBC America", &["BBC America", "BBCA"]),
        ("BET", &["BET", "Black Entertainment Television"]),
        ("Freeform", &["Freeform", "ABC Family"]),
        ("FX", &["FX", "FX US"]),
        ("FXX", &["FXX", "FX X"]),
        ("HISTORY Channel, The", &["History", "History Channel", "HISTORY"]),
        ("History", &["History", "History Channel", "HISTORY"]),
        ("Heroes & Icons (H&I)", &["Heroes & Icons", "Heroes and Icons", "H&I"]),
        ("ION East HD", &["ION", "ION East", "ION Television"]),
        ("Lifetime", &["Lifetime", "Lifetime US"]),
        ("LMN", &["LMN", "Lifetime Movie Network"]),
        ("Lifetime Movie Network", &["LMN", "Lifetime Movie Network"]),
        ("Paramount Network", &["Paramount", "Paramount Network"]),
        ("Paramount+", &["Paramount+", "Paramount Plus"]),
        ("Syfy", &["Syfy", "Sci-Fi", "SciFi"]),
        ("TBS", &["TBS", "TBS US"]),
        ("TNT", &["TNT", "TNT US", "TNT USA"]),
        ("USA Network", &["USA Network", "USA"]),
        ("UPTV", &["UP TV", "UPTV", "UPtv"]),
        ("UP", &["UPtv", "UPTV", "UP TV"]),
        ("truTV", &["truTV", "tru TV"]),
        ("DIY", &["DIY Network", "Magnolia Network", "Magnolia"]),
        ("Magnolia Network", &["Magnolia Network", "Magnolia", "DIY Network", "DIY"]),
        ("Bravo", &["Bravo", "Bravo US"]),
        ("HGTV", &["HGTV", "Home & Garden Television", "Home and Garden Television"]),
        ("OWN", &["OWN", "Oprah Winfrey Network"]),
        ("OWN: Oprah Winfrey Network", &["OWN", "Oprah Winfrey Network"]),
        ("TLC", &["TLC", "TLC US"]),
        ("Comedy Central", &["Comedy Central", "CC", "ComedyCentral"]),
        ("Animal Planet", &["Animal Planet", "Animal Planet US"]),
        ("Discovery", &["Discovery", "Discovery Channel"]),
        ("Discovery Channel", &["Discovery", "Discovery Channel"]),
        ("Discovery+", &["Discovery+", "Discovery Plus"]),
        ("Investigation Discovery", &["Investigation Discovery", "ID"]),
        ("National Geographic", &["National Geographic", "Nat Geo", "NatGeo"]),
        ("National Geographic Channel", &["Nat Geo", "National Geographic", "NatGeo"]),
        ("Nat Geo WILD", &["Nat Geo Wild", "NatGeo Wild", "National Geographic Wild"]),
        ("Nat Geo Wild", &["Nat Geo Wild", "NatGeo Wild", "National Geographic Wild"]),
        ("Science", &["Discovery Science", "Science Channel"]),
        ("Smithsonian Channel", &["Smithsonian", "Smithsonian Channel"]),
        ("Oxygen", &["Oxygen", "Oxygen True Crime"]),
        ("Oxygen True Crime", &["Oxygen", "Oxygen True Crime"]),
        ("Justice Network", &["Justice Network", "Justice Central", "True Crime Network"]),
        ("True Crime Network", &["True Crime Network", "Justice Network", "Justice Central"]),
        ("CMT", &["CMT", "Country Music Television"]),
        ("MTV", &["MTV", "MTV US", "MTV Music Television"]),
        ("MTV2", &["MTV2", "MTV 2", "MTV2 Music Television"]),
        ("VH1", &["VH1", "VH 1"]),
        ("Cooking Channel", &["Cooking Channel", "Cooking Ch"]),
        ("Food Network", &["Food Network", "Food Net"]),
        ("American Heroes Channel", &["AHC", "American Heroes Channel", "American Heroes"]),
        ("GSN", &["GSN", "Game Show Network"]),
        ("Pop", &["Pop TV", "Pop TV East"]),
        ("ReelzChannel", &["Reelz", "ReelzChannel", "REELZ"]),
        ("REELZ", &["REELZ", "Reelz", "ReelzChannel", "REELZCHANNEL"]),
        ("FETV", &["FETV", "Family Entertainment Television", "Family Entertainment TV"]),
        ("MeTV", &["ME TV", "MeTV"]),
        ("Hallmark Channel", &["Hallmark", "Hallmark Channel"]),
        ("Hallmark Mystery", &["Hallmark Movies", "Hallmark Mystery", "Hallmark Movies & Mysteries"]),
        ("Hallmark Movies & Mysteries", &["Hallmark Mystery", "Hallmark Movies & Mysteries"]),
        ("Hallmark Drama", &["Hallmark Drama", "Hallmark Family"]),
        ("MotorTrend", &["MotorTrend", "Motor Trend", "Velocity"]),
        ("Travel Channel", &["Travel Channel", "Travel Ch"]),
        ("Great American Family", &["Great American Family", "Great American Country", "GAC"]),
        ("Daystar", &["Daystar", "Daystar Television Network"]),
        ("TBN", &["TBN", "Trinity Broadcasting Network"]),
        ("Hillsong Channel", &["Hillsong Channel", "TBN Inspire", "Hillsong"]),
        ("Cheddar News", &["Cheddar News", "Cheddar"]),
        ("Galavisión", &["Galavision", "Galavision Cable Network"]),
        ("UniMás", &["UniMas", "UniMas East", "Unimas"]),
        ("NBC Universo", &["NBC Universo", "Universo"]),
        ("YES Network", &["YES Network", "YES National"]),
        ("Sportsnet New York National", &["Sportsnet New York National", "SNY", "Sportsnet New York"]),
        ("CCTV News", &["CCTV News", "CGTN"]),
        ("getTV", &["Get TV", "getTV", "GETTV", "Great Entertainment Television"]),
        ("Great! Movies", &["Great Movies"]),
        ("ITV", &["ITV1", "ITV 1"]),
        ("Sky Sports +", &["SkySp+", "Sky Sports Plus"]),
        ("Sky Sports Premier League", &["SkySp PL", "Sky Sports Premier League"]),
        ("Sky Sports Football", &["SkySp Fball", "Sky Sports Football"]),
        ("Sky Sports Cricket", &["SkySp Cricket", "SkySpCricket"]),
        ("Sky Sports Golf", &["SkySp Golf", "Sky Sports Golf"]),
        ("Sky Sports F1", &["SkySp F1", "Sky Sports F1"]),
        ("Sky Sports Action", &["SkySp Action", "Sky Sports Arena"]),
        ("Sky Sports Mix", &["SkySp Mix", "Sky Sports Mix"]),
        ("Sky Sports News", &["SkySp News", "Sky Sports News"]),
        ("Sky Sports Racing", &["SkySp Racing", "Sky Sports Racing"]),
        ("Sky Sports Main Event", &["SkySpMainEv", "Sky Sports Main Event"]),
        ("Sky Sports Tennis", &["SkySp Tennis", "Sky Sports Tennis"]),
        ("Sky Cinema Premiere", &["Sky Premiere", "SkyPremiere", "Sky Cinema Premier"]),
        ("Sky Cinema Family", &["Sky Family", "Sky Cinema Family"]),
        ("Sky Cinema Action", &["Sky Action", "Sky Cinema Action"]),
        ("Sky Cinema Greats", &["Sky Greats", "Sky Cinema Greats"]),
        ("Sky Cinema Thriller", &["Sky Thriller", "Sky Cinema Thriller"]),
        ("Sky Cinema Drama", &["Sky Drama", "Sky Cinema Drama"]),
        ("Sky Cinema Animation", &["Sky Animation", "Sky Cinema Animation"]),
        ("U&Dave", &["U and Dave", "Dave", "U&Dave"]),
        ("Dave", &["U&Dave", "Dave"]),
        ("U&GOLD", &["U and GOLD", "Gold", "U&GOLD"]),
        ("Gold", &["U&GOLD", "U&Gold", "Gold"]),
        ("U&W", &["U and W", "W", "U&W"]),
        ("U&YESTERDAY", &["U and YESTERDAY", "Yesterday", "U&Yesterday"]),
        ("Yesterday", &["U&Yesterday", "U&YESTERDAY", "Yesterday"]),
        ("U&alibi", &["U and alibi", "Alibi", "U&alibi"]),
        ("alibi", &["U&alibi", "Alibi"]),
        ("U&Drama", &["U and Drama", "Drama", "U&Drama"]),
        ("Drama", &["U&Drama", "Drama"]),
        ("Crime+Investigation", &["Crime+Inv", "Crime + Investigation", "Crime+Investigation"]),
        ("Canal+", &["Canal+", "Canal Plus"]),
        ("Canal+Sport 360", &["Canal+ 360", "Canal+Sport 360"]),
        ("BFM TV", &["BFMTV", "BFM TV"]),
        ("France 24", &["FR24", "France 24"]),
        ("RMC Sport 1", &["RMC Sport", "RMC Sport 1"]),
        ("Teletoon+", &["Teletoon+", "Teletoon Plus", "Télétoon+"]),
        ("CTV Wild Channel", &["CTV Wild Channel", "CTV Wild", "Animal Planet"]),
        ("CTV Nature Channel", &["CTV Nature Channel", "CTV Nature", "Discovery Science"]),
        ("CTV Speed Channel", &["CTV Speed Channel", "CTV Speed", "Discovery Velocity"]),
    ]
}

fn builtin_country_aliases(country: &str) -> &'static [(&'static str, &'static [&'static str])] {
    match country {
        "AU" => &[
            ("ABC News", &["ABC News Australia"]),
            ("Racing.com", &["Racing.com National"]),
            ("SBS Food", &["SBS Food National"]),
            ("SBS World Movies", &["SBS World Movies National"]),
            ("ESPN", &["ESPN 1"]),
            ("NITV", &["NITV Sydney"]),
        ],
        "FR" => &[
            ("TLC", &["Discovery Science"]),
            ("MTV", &["MTV France"]),
        ],
        "CA" => &[
            ("USA Network", &["Discovery Channel"]),
            ("Oxygen True Crime", &["Investigation Discovery"]),
        ],
        "DO" => &[
            ("CDN Sports Max", &["CDN Deportes", "CDN Sports", "CDN Deportes Max"]),
            ("Canal de las Estrellas", &["Las Estrellas"]),
            ("Telemicro", &["Canal 5", "Telemicro 5"]),
            ("Telesistema", &["Telesistema 11"]),
            ("Telecentro", &["Telecentro 13"]),
            ("Color Visión", &["Colorvision", "Color Vision"]),
        ],
        "PE" => &[
            ("América TV", &["America TV", "America Television"]),
            ("ATV", &["Andina de Television", "ATV Peru"]),
            ("Latina", &["Latina Television"]),
            ("Panamericana", &["Panamericana TV", "Panamericana Television"]),
            ("L1 HD", &["Liga 1", "Liga1", "L1"]),
            ("L1 MAX HD", &["Liga 1 Max", "Liga1 Max", "L1 Max"]),
            ("Willax", &["Willax TV"]),
            ("RPP", &["RPP TV", "RPP Noticias"]),
        ],
        _ => &[],
    }
}

pub(crate) fn aliases_for<'a>(
    lineup_name: &str,
    country: Option<&str>,
    extra: &'a [String],
) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut push = |val: &str| {
        if seen.insert(val.to_ascii_lowercase()) {
            out.push(val.to_owned());
        }
    };
    if let Some(cc) = country {
        for &(key, vals) in builtin_country_aliases(&cc.to_ascii_uppercase()) {
            if key.eq_ignore_ascii_case(lineup_name) {
                for &v in vals {
                    push(v);
                }
            }
        }
    }
    for &(key, vals) in builtin_global_aliases() {
        if key.eq_ignore_ascii_case(lineup_name) {
            for &v in vals {
                push(v);
            }
        }
    }
    for v in extra {
        push(v);
    }
    out
}

struct PreparedCandidate {
    index: usize,
    is_header: bool,
    norm_lower: String,
    nospace: String,
    processed: String,
    quality: QualityRank,
    stream_country: Option<&'static str>,
    category_country: Option<&'static str>,
    region: RegionFlags,
    timeshift: Option<u8>,
    brand_plus: bool,
    sibling_nums: Vec<u32>,
    callsign_norm: Option<String>,
    callsign_hc: bool,
    orig_tokens: HashSet<String>,
}

pub(crate) struct MatcherIndex {
    candidates: Vec<PreparedCandidate>,
    raw_names: Vec<String>,
    nospace_map: HashMap<String, Vec<usize>>,
    token_map: HashMap<String, Vec<usize>>,
    callsign_map: HashMap<String, Vec<usize>>,
}

impl MatcherIndex {
    pub(crate) fn build(candidates: &[StreamCandidate]) -> Self {
        let mut prepared = Vec::with_capacity(candidates.len());
        let mut raw_names = Vec::with_capacity(candidates.len());
        let mut nospace_map: HashMap<String, Vec<usize>> = HashMap::new();
        let mut token_map: HashMap<String, Vec<usize>> = HashMap::new();
        let mut callsign_map: HashMap<String, Vec<usize>> = HashMap::new();

        for (index, cand) in candidates.iter().enumerate() {
            raw_names.push(cand.name.clone());
            let header = is_group_header(&cand.name);
            let norm_lower = if header {
                String::new()
            } else {
                normalize_name(&cand.name)
            };
            let nospace = nospace_key(&norm_lower);
            let processed = process_for_matching(&norm_lower);
            let quality = extract_quality(&cand.name);
            let stream_country = detect_stream_country(&cand.name);
            let category_country = cand
                .category_name
                .as_deref()
                .and_then(detect_category_country);
            let region = detect_region(&cand.name);
            let timeshift = detect_timeshift(&cand.name);
            let brand_plus = has_brand_plus(&cand.name);
            let sibling_nums = extract_sibling_numbers(&norm_lower);
            let (cs, cs_hc) = extract_callsign(&cand.name);
            let callsign_norm = cs.as_deref().map(normalize_callsign);
            let orig_tokens = original_word_tokens(&cand.name);

            if !header && norm_lower.chars().count() >= 2 {
                nospace_map.entry(nospace.clone()).or_default().push(index);
                for tok in norm_lower.split_whitespace() {
                    if tok.chars().count() >= 2 || tok.bytes().all(|b| b.is_ascii_digit()) {
                        token_map.entry(tok.to_owned()).or_default().push(index);
                    }
                    if tok.chars().count() >= 4 {
                        let prefix: String = tok.chars().take(3).collect();
                        token_map.entry(format!("~{prefix}")).or_default().push(index);
                    }
                }
            }
            if let Some(ref csn) = callsign_norm {
                if cs_hc {
                    callsign_map.entry(csn.clone()).or_default().push(index);
                }
            }

            prepared.push(PreparedCandidate {
                index,
                is_header: header,
                norm_lower,
                nospace,
                processed,
                quality,
                stream_country,
                category_country,
                region,
                timeshift,
                brand_plus,
                sibling_nums,
                callsign_norm,
                callsign_hc: cs_hc,
                orig_tokens,
            });
        }

        Self {
            candidates: prepared,
            raw_names,
            nospace_map,
            token_map,
            callsign_map,
        }
    }

    pub(super) fn exact_candidates(&self, name: &str) -> &[usize] {
        self.nospace_map
            .get(&nospace_key(&normalize_name(name)))
            .map_or(&[], Vec::as_slice)
    }

    pub(crate) fn match_channel(
        &self,
        lineup_name: &str,
        channel_number: Option<u32>,
        extra_aliases: &[String],
        lineup_country: Option<&str>,
        sensitivity: Sensitivity,
    ) -> Vec<MatchedStream> {
        if self.candidates.is_empty() {
            return Vec::new();
        }
        let threshold = sensitivity.threshold();
        let threshold_ratio = f64::from(threshold) / 100.0;

        let normalized_query = normalize_name(lineup_name);
        let query_nospace = nospace_key(&normalized_query);
        let processed_query = process_for_matching(&normalized_query);
        let query_shift = detect_timeshift(lineup_name);
        let query_plus = has_brand_plus(lineup_name);
        let query_nums = extract_sibling_numbers(&normalized_query);
        let query_region = detect_region(lineup_name);
        let (query_cs, query_cs_hc) = extract_callsign(lineup_name);
        let query_cs_norm = query_cs.as_deref().map(normalize_callsign);
        let query_orig_tokens = original_word_tokens(lineup_name);

        let mut all_matches: HashMap<usize, (i32, &'static str)> = HashMap::new();
        let mut callsign_anchored: HashSet<usize> = HashSet::new();

        // Stage 1: Alias lookup
        let aliases = aliases_for(lineup_name, lineup_country, extra_aliases);
        if !aliases.is_empty() {
            let mut alias_nospace: HashSet<String> = HashSet::new();
            let mut alias_spaced: Vec<(String, String, Option<u8>, bool, Vec<u32>)> = Vec::new();
            let mut alias_callsigns: Vec<String> = Vec::new();

            for alias in &aliases {
                let norm = normalize_name(alias);
                if !norm.is_empty() {
                    let ns = nospace_key(&norm);
                    alias_nospace.insert(ns);
                    alias_spaced.push((
                        norm.clone(),
                        process_for_matching(&norm),
                        detect_timeshift(alias),
                        has_brand_plus(alias),
                        extract_sibling_numbers(&norm),
                    ));
                }
                if let Some((cs, _)) = parse_callsign_candidate(alias.trim(), false) {
                    alias_callsigns.push(normalize_callsign(&cs));
                }
            }

            for ns in &alias_nospace {
                if let Some(indices) = self.nospace_map.get(ns) {
                    for &idx in indices {
                        let cand = &self.candidates[idx];
                        if cand.timeshift != query_shift {
                            continue;
                        }
                        all_matches.insert(idx, (100, "alias"));
                    }
                }
            }

            let alias_pool = self.candidate_pool_for_terms(
                alias_spaced.iter().map(|(n, ..)| n.as_str()),
                None,
            );
            for idx in alias_pool {
                if all_matches.contains_key(&idx) {
                    continue;
                }
                let cand = &self.candidates[idx];
                if cand.is_header || cand.norm_lower.chars().count() < 2 {
                    continue;
                }
                let mut best_score = 0;
                for (a_norm, a_proc, a_shift, a_plus, a_nums) in &alias_spaced {
                    if cand.timeshift != *a_shift || cand.brand_plus != *a_plus {
                        continue;
                    }
                    if !sibling_numbers_compatible(a_nums, &cand.sibling_nums) {
                        continue;
                    }
                    let ratio = levenshtein_similarity(a_norm, &cand.norm_lower, threshold_ratio);
                    let score = (ratio * 100.0) as i32;
                    let shorter = a_norm.chars().count().min(cand.norm_lower.chars().count());
                    let eff = length_scaled_threshold(threshold, shorter);
                    if score >= eff
                        && (score == 100 || has_token_overlap_majority(a_proc, &cand.processed))
                        && score > best_score
                    {
                        best_score = score;
                    }
                }
                if best_score > 0 {
                    all_matches.insert(idx, (best_score, "alias"));
                }
            }

            for acs in &alias_callsigns {
                if let Some(indices) = self.callsign_map.get(acs) {
                    for &idx in indices {
                        if all_matches.contains_key(&idx) {
                            continue;
                        }
                        if network_conflicts(lineup_name, &self.raw_names[idx]) {
                            continue;
                        }
                        all_matches.insert(idx, (95, "alias"));
                        callsign_anchored.insert(idx);
                    }
                }
            }
        }

        // Stages 2, 3, 4: Exact -> Substring -> Fuzzy token-sort
        if !normalized_query.is_empty() {
            if let Some(indices) = self.nospace_map.get(&query_nospace) {
                for &idx in indices {
                    if all_matches.contains_key(&idx) {
                        continue;
                    }
                    let cand = &self.candidates[idx];
                    if cand.timeshift != query_shift || cand.brand_plus != query_plus {
                        continue;
                    }
                    all_matches.insert(idx, (100, "exact"));
                }
            }

            let pool = self.candidate_pool_for_terms(
                std::iter::once(normalized_query.as_str()),
                query_cs_norm.as_deref(),
            );

            for idx in pool {
                if all_matches.contains_key(&idx) {
                    continue;
                }
                let cand = &self.candidates[idx];
                if cand.is_header || cand.norm_lower.chars().count() < 2 {
                    continue;
                }
                if cand.timeshift != query_shift || cand.brand_plus != query_plus {
                    continue;
                }
                if !sibling_numbers_compatible(&query_nums, &cand.sibling_nums) {
                    continue;
                }

                let mut score = 0;
                let mut method: Option<&'static str> = None;

                // Stage 2: Exact normalized match
                if query_nospace == cand.nospace {
                    score = 100;
                    method = Some("exact");
                } else {
                    let ratio = levenshtein_similarity(&normalized_query, &cand.norm_lower, 0.97);
                    if ratio >= 0.97 && has_token_overlap_majority(&normalized_query, &cand.norm_lower) {
                        score = (ratio * 100.0) as i32;
                        method = Some("exact");
                    }
                }

                // Stage 3: Substring match
                if method.is_none()
                    && (cand.norm_lower.contains(&normalized_query)
                        || normalized_query.contains(&cand.norm_lower))
                {
                    let q_len = normalized_query.chars().count();
                    let c_len = cand.norm_lower.chars().count();
                    let min_l = q_len.min(c_len);
                    let max_l = q_len.max(c_len);
                    if max_l > 0 && (min_l as f64 / max_l as f64) >= 0.75 {
                        let ratio =
                            levenshtein_similarity(&normalized_query, &cand.norm_lower, threshold_ratio);
                        let sub_score = (ratio * 100.0) as i32;
                        let eff = length_scaled_threshold(threshold, min_l);
                        if sub_score >= eff
                            && has_token_overlap_majority(&normalized_query, &cand.norm_lower)
                        {
                            score = sub_score;
                            method = Some("substring");
                        }
                    }
                }

                // Stage 4: Fuzzy token-sort Levenshtein
                if method.is_none() && !cand.processed.is_empty() {
                    let ratio =
                        levenshtein_similarity(&processed_query, &cand.processed, threshold_ratio);
                    let fuzzy_score = (ratio * 100.0) as i32;
                    let shorter = processed_query
                        .chars()
                        .count()
                        .min(cand.processed.chars().count());
                    let eff = length_scaled_threshold(threshold, shorter);
                    if fuzzy_score >= eff
                        && has_token_overlap_majority(&processed_query, &cand.processed)
                    {
                        score = fuzzy_score;
                        method = Some("fuzzy");
                    }
                }

                if let Some(m) = method {
                    if score > 0 {
                        let boost = channel_number_boost(&self.raw_names[idx], channel_number);
                        all_matches.insert(idx, ((score + boost).min(100), m));
                    }
                }
            }
        }

        // High-confidence US callsign anchoring & mismatch rejection
        if let Some(ref q_cs) = query_cs_norm {
            if query_cs_hc {
                if let Some(indices) = self.callsign_map.get(q_cs) {
                    for &idx in indices {
                        let cand = &self.candidates[idx];
                        if cand.is_header || network_conflicts(lineup_name, &self.raw_names[idx]) {
                            continue;
                        }
                        all_matches
                            .entry(idx)
                            .and_modify(|e| {
                                if e.0 < 95 {
                                    *e = (95, "callsign");
                                }
                            })
                            .or_insert((95, "callsign"));
                        callsign_anchored.insert(idx);
                    }
                }
                all_matches.retain(|&idx, _| {
                    let cand = &self.candidates[idx];
                    if let (Some(ref c_cs), true) = (&cand.callsign_norm, cand.callsign_hc) {
                        c_cs == q_cs && !network_conflicts(lineup_name, &self.raw_names[idx])
                    } else {
                        true
                    }
                });
            }
        }

        // Country filtering (stream-name tag, then parent category tag)
        let lc_norm = lineup_country.and_then(normalize_country_token);
        if let Some(lc) = lc_norm {
            let q_fold = fold_key(&normalized_query);
            all_matches.retain(|&idx, _| {
                let cand = &self.candidates[idx];
                let effective = cand.stream_country.or(cand.category_country);
                match effective {
                    None => true,
                    Some(sc) if sc == lc => true,
                    Some(sc) => is_cross_border_shared(lc, sc, &q_fold),
                }
            });
        }

        // Regional filtering (East / West / Pacific)
        if query_region.any() {
            all_matches.retain(|&idx, _| {
                region_compatible(
                    query_region,
                    self.candidates[idx].region,
                    callsign_anchored.contains(&idx),
                )
            });
        } else {
            let has_non_west = all_matches.keys().any(|&idx| {
                callsign_anchored.contains(&idx)
                    || !(self.candidates[idx].region.west || self.candidates[idx].region.pacific)
            });
            if has_non_west {
                all_matches.retain(|&idx, _| {
                    callsign_anchored.contains(&idx)
                        || !(self.candidates[idx].region.west || self.candidates[idx].region.pacific)
                });
            }
        }

        let mut results: Vec<MatchedStream> = all_matches
            .into_iter()
            .map(|(idx, (score, method))| MatchedStream {
                candidate_index: idx,
                method,
                score,
                quality_rank: self.candidates[idx].quality,
            })
            .collect();

        results.sort_by(|a, b| {
            let ca = &self.candidates[a.candidate_index];
            let cb = &self.candidates[b.candidate_index];
            let country_a = i32::from(lc_norm.is_some() && ca.stream_country == lc_norm);
            let country_b = i32::from(lc_norm.is_some() && cb.stream_country == lc_norm);
            let overlap_a = query_orig_tokens.intersection(&ca.orig_tokens).count();
            let overlap_b = query_orig_tokens.intersection(&cb.orig_tokens).count();
            b.score
                .cmp(&a.score)
                .then_with(|| country_b.cmp(&country_a))
                .then_with(|| b.quality_rank.cmp(&a.quality_rank))
                .then_with(|| overlap_b.cmp(&overlap_a))
                .then_with(|| a.candidate_index.cmp(&b.candidate_index))
        });

        results
    }

    fn candidate_pool_for_terms<'a>(
        &self,
        terms: impl Iterator<Item = &'a str>,
        callsign: Option<&str>,
    ) -> Vec<usize> {
        if self.candidates.len() <= 512 {
            return (0..self.candidates.len()).collect();
        }
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for term in terms {
            for tok in term.split_whitespace() {
                if let Some(indices) = self.token_map.get(tok) {
                    for &idx in indices {
                        if seen.insert(idx) {
                            out.push(idx);
                        }
                    }
                }
                if tok.chars().count() >= 4 {
                    let prefix: String = tok.chars().take(3).collect();
                    if let Some(indices) = self.token_map.get(&format!("~{prefix}")) {
                        for &idx in indices {
                            if seen.insert(idx) {
                                out.push(idx);
                            }
                        }
                    }
                }
            }
        }
        if let Some(cs) = callsign {
            if let Some(indices) = self.callsign_map.get(cs) {
                for &idx in indices {
                    if seen.insert(idx) {
                        out.push(idx);
                    }
                }
            }
        }
        out
    }
}

fn is_cross_border_shared(country_a: &str, country_b: &str, folded_name: &str) -> bool {
    let is_us_mx = (country_a == "US" && country_b == "MX")
        || (country_a == "MX" && country_b == "US");
    is_us_mx && US_MX_SHARED.contains(&folded_name)
}

fn original_word_tokens(name: &str) -> HashSet<String> {
    name.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(|t| t.to_ascii_lowercase())
        .collect()
}

fn channel_number_boost(stream_name: &str, expected: Option<u32>) -> i32 {
    let Some(num) = expected else {
        return 0;
    };
    if num < 100 {
        return 0;
    }
    let needle = num.to_string();
    for tok in stream_name.split(|c: char| !c.is_ascii_alphanumeric()) {
        if tok == needle {
            return 5;
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(name: &str, category: Option<&str>) -> StreamCandidate {
        StreamCandidate {
            source_id: "iptv:1".into(),
            raw_channel_id: format!("raw:{name}"),
            name: name.into(),
            category_name: category.map(str::to_owned),
            logo_url: None,
            epg_id: None,
        }
    }

    #[test]
    fn preserves_plus_brand_and_strips_unicode_badges() {
        assert_eq!(normalize_name("◉ US| Disney+ ᴿᴬᵂ 4K"), "disney+");
        assert_eq!(normalize_name("⭐ US: ESPN+ FHD 60FPS"), "espn+");
        assert_eq!(normalize_name("FR - Canal+ ᵁᴴᴰ"), "canal+");
        assert_eq!(normalize_name("beIN SP⚽RTS 1 HD"), "bein sports 1");

        let candidates = vec![
            cand("US| Disney Channel FHD", None),
            cand("US| Disney+ 4K", None),
            cand("US| ESPN HD", None),
            cand("US| ESPN+ FHD", None),
        ];
        let index = MatcherIndex::build(&candidates);
        let d_plus = index.match_channel("Disney+", None, &[], Some("US"), Sensitivity::Balanced);
        assert_eq!(d_plus.len(), 1);
        assert_eq!(candidates[d_plus[0].candidate_index].name, "US| Disney+ 4K");

        let espn_plus = index.match_channel("ESPN+", None, &[], Some("US"), Sensitivity::Balanced);
        assert_eq!(espn_plus.len(), 1);
        assert_eq!(candidates[espn_plus[0].candidate_index].name, "US| ESPN+ FHD");

        let espn_base = index.match_channel("ESPN", None, &[], Some("US"), Sensitivity::Balanced);
        assert_eq!(espn_base.len(), 1);
        assert_eq!(candidates[espn_base[0].candidate_index].name, "US| ESPN HD");
    }

    #[test]
    fn separates_numbered_siblings_and_timeshifts() {
        let candidates = vec![
            cand("US| ESPN FHD", None),
            cand("US| ESPN 2 FHD", None),
            cand("US| ESPN 3 HD", None),
            cand("US| Fox Sports 1 4K", None),
            cand("US| Fox Sports 2 FHD", None),
            cand("US| HBO HD", None),
            cand("US| HBO 2 HD", None),
            cand("UK| ITV 2 HD", None),
            cand("UK| ITV 2 +1 HD", None),
        ];
        let index = MatcherIndex::build(&candidates);

        let espn = index.match_channel("ESPN", None, &[], Some("US"), Sensitivity::Relaxed);
        assert_eq!(espn.len(), 1);
        assert_eq!(candidates[espn[0].candidate_index].name, "US| ESPN FHD");

        let espn2 = index.match_channel("ESPN2", None, &[], Some("US"), Sensitivity::Balanced);
        assert_eq!(espn2.len(), 1);
        assert_eq!(candidates[espn2[0].candidate_index].name, "US| ESPN 2 FHD");

        let fs1 = index.match_channel("Fox Sports 1", None, &[], Some("US"), Sensitivity::Relaxed);
        assert_eq!(fs1.len(), 1);
        assert_eq!(candidates[fs1[0].candidate_index].name, "US| Fox Sports 1 4K");

        let fs2 = index.match_channel("FS2", None, &[], Some("US"), Sensitivity::Balanced);
        assert_eq!(fs2.len(), 1);
        assert_eq!(candidates[fs2[0].candidate_index].name, "US| Fox Sports 2 FHD");

        let hbo = index.match_channel("HBO", None, &[], Some("US"), Sensitivity::Relaxed);
        assert_eq!(hbo.len(), 1);
        assert_eq!(candidates[hbo[0].candidate_index].name, "US| HBO HD");

        let itv2 = index.match_channel("ITV2", None, &[], Some("UK"), Sensitivity::Relaxed);
        assert_eq!(itv2.len(), 1);
        assert_eq!(candidates[itv2[0].candidate_index].name, "UK| ITV 2 HD");
    }

    #[test]
    fn filters_wrong_country_from_stream_name_and_category() {
        assert_eq!(detect_stream_country("AM USA | CNN FHD"), Some("US"));
        assert_eq!(detect_stream_country("[UK] Sky Sports F1"), Some("UK"));
        assert_eq!(detect_stream_country("ES | Movistar LaLiga"), Some("ES"));
        assert_eq!(detect_stream_country("FR - Canal+ HD"), Some("FR"));
        assert_eq!(detect_stream_country("USA Network HD"), None);
        assert_eq!(detect_category_country("UK: Entertainment"), Some("UK"));

        let candidates = vec![
            cand("US| CNN FHD", Some("US News")),
            cand("UK| CNN HD", Some("UK News")),
            cand("CNN International", Some("UK News")),
            cand("AM USA CNN 4K", None),
        ];
        let index = MatcherIndex::build(&candidates);
        let matches = index.match_channel("CNN", None, &[], Some("US"), Sensitivity::Balanced);
        let names: Vec<&str> = matches
            .iter()
            .map(|m| candidates[m.candidate_index].name.as_str())
            .collect();
        assert_eq!(names, vec!["AM USA CNN 4K", "US| CNN FHD"]);
    }

    #[test]
    fn preserves_east_west_and_pacific_variants() {
        let candidates = vec![
            cand("US| HBO East FHD", None),
            cand("US| HBO West FHD", None),
            cand("US| HBO Pacific HD", None),
        ];
        let index = MatcherIndex::build(&candidates);
        let east = index.match_channel("HBO East", None, &[], Some("US"), Sensitivity::Balanced);
        assert_eq!(east.len(), 1);
        assert_eq!(candidates[east[0].candidate_index].name, "US| HBO East FHD");

        let west = index.match_channel("HBO West", None, &[], Some("US"), Sensitivity::Balanced);
        let west_names: Vec<&str> = west
            .iter()
            .map(|m| candidates[m.candidate_index].name.as_str())
            .collect();
        assert!(west_names.contains(&"US| HBO West FHD"));
        assert!(west_names.contains(&"US| HBO Pacific HD"));
        assert!(!west_names.contains(&"US| HBO East FHD"));
    }

    #[test]
    fn anchors_us_callsigns_and_rejects_mismatched_callsigns() {
        let candidates = vec![
            cand("US| ABC 7 New York (WABC)", None),
            cand("US| ABC 7 Los Angeles (KABC)", None),
            cand("US| WABC-DT News", None),
            cand("US| FOX 7 (WABC)", None),
        ];
        let index = MatcherIndex::build(&candidates);
        let matches = index.match_channel("ABC (WABC)", None, &[], Some("US"), Sensitivity::Balanced);
        let names: Vec<&str> = matches
            .iter()
            .map(|m| candidates[m.candidate_index].name.as_str())
            .collect();
        assert!(names.contains(&"US| ABC 7 New York (WABC)"));
        assert!(names.contains(&"US| WABC-DT News"));
        assert!(!names.contains(&"US| ABC 7 Los Angeles (KABC)"));
        assert!(!names.contains(&"US| FOX 7 (WABC)"));
    }

    #[test]
    fn ranks_quality_tags_in_expected_order() {
        assert!(extract_quality("ESPN 4K") > extract_quality("ESPN UHD"));
        assert!(extract_quality("ESPN UHD") > extract_quality("ESPN FHD"));
        assert!(extract_quality("ESPN FHD") > extract_quality("ESPN HD"));
        assert!(extract_quality("ESPN HD") > extract_quality("ESPN SD"));
        assert!(extract_quality("ESPN SD") > extract_quality("ESPN"));
        assert_eq!(extract_quality("ESPN 4K").as_i32(), 5);
        assert_eq!(extract_quality("ESPN UHD").as_i32(), 4);
        assert_eq!(extract_quality("ESPN 1080p").as_i32(), 3);
        assert_eq!(extract_quality("ESPN 720p").as_i32(), 2);
        assert_eq!(extract_quality("ESPN SD").as_i32(), 1);
    }

    #[test]
    fn alias_lookup_resolves_rebrands_and_abbreviations() {
        let candidates = vec![
            cand("US| FNC FHD", None),
            cand("US| Turner Classic Movies HD", None),
            cand("US| EPIX 1 4K", None),
        ];
        let index = MatcherIndex::build(&candidates);

        let fox = index.match_channel("FOX News Channel", None, &[], Some("US"), Sensitivity::Strict);
        assert_eq!(fox.len(), 1);
        assert_eq!(fox[0].method, "alias");
        assert_eq!(fox[0].score, 100);

        let tcm = index.match_channel("TCM", None, &[], Some("US"), Sensitivity::Strict);
        assert_eq!(tcm.len(), 1);
        assert_eq!(tcm[0].method, "alias");

        let mgm = index.match_channel("MGM+", None, &[], Some("US"), Sensitivity::Strict);
        assert_eq!(mgm.len(), 1);
        assert_eq!(mgm[0].method, "alias");
    }
}
