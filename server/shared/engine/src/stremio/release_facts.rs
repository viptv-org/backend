//! Normalized release facts (SRC-BEST-MATCH-001): add-on declarations first,
//! then PTT-equivalent release-name rules. Ranking reads only these fields.
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::LazyLock;

macro_rules! pattern {
    ($pattern:literal) => {{
        static RE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new($pattern).expect("release facts pattern"));
        &*RE
    }};
}

pub const RELEASE_TYPES: [&str; 8] = [
    "web_dl",
    "webrip",
    "bluray",
    "remux",
    "hdtv",
    "dvd",
    "other_rip",
    "cam",
];
pub const DYNAMIC_RANGES: [&str; 5] = ["dv", "hdr10_plus", "hdr10", "hdr", "hlg"];
pub const DV_BASE_LAYERS: [&str; 3] = ["hdr10", "sdr", "none"];
pub const VIDEO_CODECS: [&str; 4] = ["avc", "hevc", "av1", "vp9"];
pub const AUDIO_CODECS: [&str; 8] = ["eac3", "ac3", "aac", "opus", "flac", "mp3", "dts", "truehd"];
pub const CONTAINERS: [&str; 9] = ["mp4", "m4v", "mov", "mkv", "webm", "hls", "ts", "avi", "flv"];
pub const AUDIO_FLAGS: [&str; 3] = ["dual", "multi", "dubbed"];
pub const DELIVERIES: [&str; 2] = ["direct", "torrent"];
pub const BINGE_GROUP_MAX: usize = 128;

/// Release facts derived from one stream. Delivery is deliberately absent: it
/// comes from the stream transport (`stream_delivery`), never from text.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseFacts {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_type: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub three_d: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dynamic_range: Vec<String>,
    /// HDR10/SDR base layer of a Dolby Vision row; absent is unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dv_base_layer: Option<String>,
    /// `avc`, `hevc`, `av1` or `vp9`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_codec: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audio_flags: Vec<String>,
    /// The complete set the source declares or its name gives; empty is unknown.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subtitle_languages: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seeders: Option<u32>,
    /// The add-on's `behaviorHints.bingeGroup`, add-on scoped at ranking time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binge_group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub debrid_cached: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_web_ready: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audio_codecs: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub video_ten_bit: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
}

/// `torrent` for infoHash, magnet or `.torrent` transports, otherwise `direct`.
pub fn stream_delivery(source: &Value) -> &'static str {
    let torrent = source.get("infoHash").is_some_and(|v| !v.is_null())
        || source["url"].as_str().is_some_and(|url| {
            let lower = url.trim().to_ascii_lowercase();
            lower.starts_with("magnet:")
                || lower
                    .split(['?', '#'])
                    .next()
                    .is_some_and(|path| path.ends_with(".torrent"))
        });
    if torrent { "torrent" } else { "direct" }
}

fn declared_list(value: &Value, allowed: &[&str]) -> Option<Vec<String>> {
    let values = value.as_array()?;
    let mut out: Vec<String> = Vec::new();
    for value in values.iter().take(16) {
        let value = value.as_str()?;
        if !allowed.contains(&value) {
            return None;
        }
        if !out.iter().any(|known| known == value) {
            out.push(value.to_owned());
        }
    }
    // Canonical order keeps equal facts byte-identical across producers.
    out.sort_by_key(|value| allowed.iter().position(|known| known == value));
    Some(out)
}

const STATS: [&str; 3] = ["👤", "💾", "⚙️"];

/// Release-name lines in evidence order: filename, then title, name and
/// description lines. Torrentio's seeders/size/site line is excluded.
fn release_lines(source: &Value) -> Vec<String> {
    text_lines(source, false)
}

fn text_lines(source: &Value, with_stats: bool) -> Vec<String> {
    let mut lines = Vec::new();
    for value in [
        source.get("filename"),
        source.pointer("/behaviorHints/filename"),
        source.get("title"),
        source.get("name"),
        source.get("description"),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    {
        for line in value
            .chars()
            .take(4096)
            .collect::<String>()
            .lines()
            .take(32)
        {
            if !with_stats && STATS.iter().any(|marker| line.contains(marker)) {
                continue;
            }
            let line: String = line
                .split_whitespace()
                .filter(|word| {
                    !word.contains("://") && !word.to_ascii_lowercase().contains("magnet:")
                })
                .collect::<Vec<_>>()
                .join(" ")
                .replace('_', " ")
                .chars()
                .filter(|c| !c.is_control())
                .take(1024)
                .collect();
            if !line.is_empty() && !lines.contains(&line) {
                lines.push(line);
            }
        }
    }
    lines
}

fn seeders(source: &Value) -> Option<u32> {
    if let Some(n) = source["seeders"].as_u64() {
        return Some(u32::try_from(n).unwrap_or(u32::MAX));
    }
    [
        source.get("title"),
        source.get("description"),
        source.get("name"),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    .find_map(|text| {
        pattern!(r"👤\s*([0-9]{1,9})\b")
            .captures(&text.chars().take(4096).collect::<String>())
            .and_then(|m| m[1].parse::<u32>().ok())
    })
}

/// Bare upper-case `TS`/`TC` are telesync/telecine unless they are a file extension.
fn bare_cam_token(line: &str, token: &str) -> bool {
    let bytes = line.as_bytes();
    line.match_indices(token).any(|(start, _)| {
        let end = start + token.len();
        let before = start.checked_sub(1).map(|i| bytes[i]);
        let after = bytes.get(end).copied();
        let boundary = |b: Option<u8>| b.is_none_or(|b| !b.is_ascii_alphanumeric());
        boundary(before) && boundary(after) && !(before == Some(b'.') && after.is_none())
    })
}

fn cam(line: &str) -> bool {
    let camera = pattern!(r"(?i)\b(?:H[DQ][ .-]*)?CAM(?:H[DQ])?(?:[ .-]*Rip)?\b")
        .find_iter(line)
        .any(|m| {
            // PTT: not `Cam S01`, `Cam E01` or `Cam (2018)`/`Cam.2018` (a title word).
            !pattern!(r"(?i)^[ .-]*(?:S[0-9]|E[0-9]|\(?(?:19|20)[0-9]{2}\b)")
                .is_match(&line[m.end()..])
        });
    camera
        || pattern!(r"(?i)\b(?:HD[ .-]*)?TELE[ .-]?(?:SYNC|CINE)(?:[ .-]?Rip)?\b|\bHD[ .-]?T[SC]\b|\bT[SC][ .-]?Rip\b|\bP(?:re)?-HD(?:Rip)?\b|\b(?:DVD?|BD|BR|HD)?[ .-]*Scr(?:eener)?\b|\bP(?:re)?DVD(?:Rip)?\b|\bR5\b|\bTELESYNC\b|\bTELECINE\b").is_match(line)
        || bare_cam_token(line, "TS")
        || bare_cam_token(line, "TC")
}

/// PTT source handler order; remux beats BluRay and cameras beat everything.
fn release_type(line: &str) -> Option<&'static str> {
    if cam(line) {
        return Some("cam");
    }
    let rules: [(&Regex, &str); 12] = [
        (pattern!(r"(?i)\bREMUX\b|(?:BD|BR|UHD)[- ]?remux"), "remux"),
        (
            pattern!(
                r"(?i)\bBlu[ .-]*Ray[ .-]*Rip\b|\b(?:BR|BD)[ .-]*Rip\b|\bBDR\b|\bBD-RM\b|[\[(]BD[\]) .,-]"
            ),
            "bluray",
        ),
        (pattern!(r"(?i)\bBlu[ .-]*Ray\b"), "bluray"),
        (pattern!(r"(?i)\bUHD[ .-]*Rip\b"), "other_rip"),
        (
            pattern!(r"(?i)\bHD[ .-]*Rip\b|\bMicro[ .-]*HD\b"),
            "other_rip",
        ),
        (
            pattern!(r"(?i)\b(?:HD[ .-]*)?DVD[ .-]*Rip\b|\bVHS[ .-]*Rip\b"),
            "dvd",
        ),
        (
            pattern!(r"(?i)\bDVD(?:R[0-9]?|[0-9])?\b|\bDVD[ .-]?(?:5|9)\b"),
            "dvd",
        ),
        (
            pattern!(
                r"(?i)\bHD[ .-]*TV(?:Rip)?\b|\bPDTV\b|\bDVB(?:[ .-]*Rip)?\b|\bSAT[ .-]*Rips?\b|\bTV[ .-]?Rips?\b|\bPPV[ .-]?Rip\b"
            ),
            "hdtv",
        ),
        (
            pattern!(r"(?i)\bWEB[ .-]*DL(?:Rip)?\b|\bWEBDL\b|\b(?:WEB|DL)[ .-]?MUX\b"),
            "web_dl",
        ),
        (pattern!(r"(?i)\bWEB[ .-]*Rip\b"), "webrip"),
        (pattern!(r"(?i)\bWEB\b"), "web_dl"),
        (pattern!(r"(?i)\b(?:BD|BR)[ .-]?MUX\b"), "bluray"),
    ];
    // First match wins; WEB-DL/WEBRip precede a bare `WEB`.
    rules
        .iter()
        .find(|(re, _)| re.is_match(line))
        .map(|(_, kind)| *kind)
}

fn dynamic_range(line: &str, out: &mut Vec<&'static str>) {
    let mut push = |value: &'static str| {
        if !out.contains(&value) {
            out.push(value);
        }
    };
    if pattern!(r"(?i)\bDV\b|\bDoVi\b|\bdolby[ .-]?vision\b").is_match(line) {
        push("dv");
    }
    if pattern!(r"(?i)\bHDR10(?:\+|[ .-]?plus\b)").is_match(line) {
        push("hdr10_plus");
    }
    if pattern!(r"(?i)\bHDR10\b").find_iter(line).any(|m| {
        let rest = &line[m.end()..];
        !rest.starts_with('+') && !pattern!(r"(?i)^[ .-]?plus\b").is_match(rest)
    }) {
        push("hdr10");
    }
    if pattern!(r"(?i)\bHDR\b").is_match(line) {
        push("hdr");
    }
    if pattern!(r"(?i)\bHLG\b").is_match(line) {
        push("hlg");
    }
}

fn video_codec(value: &str) -> Option<&'static str> {
    let token: String = value
        .to_ascii_lowercase()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect();
    match token.as_str() {
        "h264" | "x264" | "avc" | "avc1" => Some("avc"),
        "h265" | "x265" | "hevc" | "hvc1" | "hev1" => Some("hevc"),
        "av1" | "av01" => Some("av1"),
        "vp9" | "vp09" => Some("vp9"),
        _ => None,
    }
}

fn declared_codec(value: &Value) -> Option<String> {
    ["video_codec", "codec"]
        .iter()
        .filter_map(|key| value[*key].as_str())
        .find_map(video_codec)
        .map(str::to_owned)
}

fn codec(line: &str) -> Option<&'static str> {
    pattern!(r"(?i)(?:^|[^a-z0-9])(h[ ._-]?26[45]|x[ ._-]?26[45]|avc|hevc|av1|vp9)\b")
        .find_iter(line)
        .find_map(|m| video_codec(m.as_str()))
}

fn derived_base_layer(lines: &[String], dynamic_range: &[String]) -> Option<String> {
    if !dynamic_range.iter().any(|range| range == "dv") {
        return None;
    }
    let has_p5 = lines.iter().any(|line| {
        pattern!(r"(?i)\b(?:DV|DoVi|Dolby[ .-]?Vision)[ .-]*P(?:rofile[ .-]*)?5\b|\bP5\b")
            .is_match(line)
    });
    let has_hdr10_line = lines.iter().any(|line| pattern!(r"(?i)\bHDR10\b").is_match(line));
    if has_p5 && !has_hdr10_line {
        return Some("none".into());
    }
    if dynamic_range
        .iter()
        .any(|range| matches!(range.as_str(), "hdr10" | "hdr10_plus" | "hdr"))
        || lines.iter().any(|line| {
            pattern!(
                r"(?i)\bHDR10\+?\b|\bHDR\b|\b(?:DV|DoVi|Dolby[ .-]?Vision)[ .-]*P(?:rofile[ .-]*)?[78]\b|\bP[78](?:\.[12])?\b|\bREMUX\b"
            )
            .is_match(line)
        })
    {
        return Some("hdr10".into());
    }
    if lines
        .iter()
        .any(|line| pattern!(r"(?i)\bSDR\b").is_match(line))
    {
        return Some("sdr".into());
    }
    Some("none".into())
}

fn debrid_cached(source: &Value) -> Option<bool> {
    if let Some(cached) = source["debrid_cached"].as_bool() {
        return Some(cached);
    }
    let raw_texts: Vec<String> = [
        source.get("name"),
        source.get("title"),
        source.get("description"),
        source.get("filename"),
        source.pointer("/behaviorHints/filename"),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    .map(|text| text.chars().take(4096).collect())
    .collect();
    if raw_texts.iter().any(|text| {
        text.contains('⏳')
            || pattern!(
                r"(?i)\[(?:RD|TB|AD|PM|DL|ED|OC)[ .-]+download\]|\[uncached\]|\[[a-z]{2,12}\s*⬇\u{FE0F}?\]|\bnot cached\b"
            )
            .is_match(text)
    }) {
        return Some(false);
    }
    if raw_texts.iter().any(|text| {
        text.contains('⚡') || pattern!(r"(?i)\[(?:RD|TB|AD|PM|DL|ED|OC)\+\]").is_match(text)
    }) {
        return Some(true);
    }
    None
}

fn canonical_container(value: &str) -> Option<&'static str> {
    match value.trim().trim_start_matches('.').to_ascii_lowercase().as_str() {
        "mp4" => Some("mp4"),
        "m4v" => Some("m4v"),
        "mov" => Some("mov"),
        "mkv" | "matroska" => Some("mkv"),
        "webm" => Some("webm"),
        "hls" | "m3u8" => Some("hls"),
        "ts" | "m2ts" => Some("ts"),
        "avi" => Some("avi"),
        "flv" => Some("flv"),
        _ => None,
    }
}

fn filename_container(name: &str) -> Option<&'static str> {
    let trimmed = name.trim();
    let (_, ext) = trimmed.rsplit_once('.')?;
    canonical_container(ext)
}

fn container(source: &Value, lines: &[String]) -> Option<String> {
    source["source_container"]
        .as_str()
        .and_then(canonical_container)
        .or_else(|| source["container"].as_str().and_then(canonical_container))
        .or_else(|| {
            [
                source.get("filename"),
                source.pointer("/behaviorHints/filename"),
            ]
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .find_map(filename_container)
        })
        .or_else(|| {
            super::streams::SourcePresentation::from_stream(source).and_then(|presentation| {
                presentation
                    .container
                    .as_deref()
                    .and_then(canonical_container)
                    .or_else(|| {
                        (presentation.delivery_format.as_deref() == Some("hls")).then_some("hls")
                    })
            })
        })
        .or_else(|| {
            lines.iter().find_map(|line| {
                let lower = line.trim().to_ascii_lowercase();
                if lower.ends_with(".m3u8") {
                    Some("hls")
                } else if lower.ends_with(".flv") {
                    Some("flv")
                } else {
                    None
                }
            })
        })
        .map(str::to_owned)
}

fn not_web_ready(source: &Value) -> Option<bool> {
    source["not_web_ready"].as_bool().or_else(|| {
        source
            .pointer("/behaviorHints/notWebReady")
            .and_then(Value::as_bool)
    })
}

fn canonical_audio_codec(value: &str) -> Option<&'static str> {
    let token: String = value
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '+')
        .collect();
    if token.starts_with("eac3") || token.starts_with("ddp") || token.starts_with("dd+") {
        Some("eac3")
    } else if token == "ac3" || token.starts_with("dd2") || token.starts_with("dd5") || token.starts_with("dd7") {
        Some("ac3")
    } else if token.starts_with("dts") {
        Some("dts")
    } else if token.starts_with("truehd") {
        Some("truehd")
    } else if token.starts_with("heaac") || token.starts_with("aac") {
        Some("aac")
    } else if token.starts_with("flac") {
        Some("flac")
    } else if token == "opus" {
        Some("opus")
    } else if token == "mp3" {
        Some("mp3")
    } else {
        None
    }
}

fn audio_codecs_from_line(line: &str, out: &mut Vec<String>) {
    let normalized = pattern!(r"(?i)\bdd\+").replace_all(line, "DDP");
    let normalized = pattern!(
        r"(?i)(\d)x((?:e[ ._-]?)?ac[ ._-]?3|ddp|dd|dts|true[ ._-]?hd|aac|flac|opus|mp3)"
    )
    .replace_all(&normalized, "${1}x ${2}");
    let normalized = pattern!(r"(?i)(e?ac3|ddp|dts|truehd|aac|flac|opus|mp3)([257][.][01]|x\d)")
        .replace_all(&normalized, "${1} ${2}");
    for captures in pattern!(
        r"(?i)(?:^|[^a-z0-9])(e[ ._-]?ac[ ._-]?3|ddp(?:[ ._-]?[257][.]1)?|dd[ ._-]?[257][.][01]|ac[ ._-]?3|dts(?:[ ._-]?hd(?:[ ._-]?ma)?|[ ._-]?:?x)?|true[ ._-]?hd|(?:he[ ._-]?)?aac(?:[ ._-]?[257][.][01])?|flac(?:[ ._-]?[257][.][01])?|opus|mp3)\b"
    )
    .captures_iter(&normalized)
    {
        if let Some(codec) = canonical_audio_codec(&captures[1]) {
            if !out.iter().any(|existing| existing == codec) {
                out.push(codec.to_owned());
            }
        }
    }
}

fn audio_codecs(source: &Value) -> Vec<String> {
    if let Some(values) = source["audio_codecs"].as_array() {
        let mut declared = Vec::new();
        for value in values.iter().take(16) {
            if let Some(codec) = value.as_str().and_then(canonical_audio_codec) {
                if !declared.iter().any(|existing| existing == codec) {
                    declared.push(codec.to_owned());
                }
            }
        }
        if !declared.is_empty() {
            return declared;
        }
    }
    let mut out = Vec::new();
    for line in text_lines(source, true) {
        audio_codecs_from_line(&line, &mut out);
    }
    if out.is_empty() {
        if let Some(presentation) = super::streams::SourcePresentation::from_stream(source) {
            for raw in presentation.audio_codecs {
                if let Some(codec) = canonical_audio_codec(&raw) {
                    if !out.iter().any(|existing| existing == codec) {
                        out.push(codec.to_owned());
                    }
                }
            }
        }
    }
    out
}

fn video_ten_bit(source: &Value, lines: &[String]) -> bool {
    source["video_ten_bit"].as_bool().unwrap_or_else(|| {
        lines.iter().any(|line| {
            pattern!(r"(?i)\b(?:10[ .-]?bit|hi10p|yuv420p10(?:le)?)\b").is_match(line)
        })
    })
}

fn binge_group(source: &Value) -> Option<String> {
    let value = source.pointer("/behaviorHints/bingeGroup")?.as_str()?.trim();
    (!value.is_empty()
        && value.chars().count() <= BINGE_GROUP_MAX
        && !value.chars().any(char::is_control))
    .then(|| value.to_owned())
}

fn three_d(line: &str) -> bool {
    pattern!(r"(?i)\b(?:BD)?3D\b").find_iter(line).any(|m| {
        // `3D audio` is spatial audio, not a stereoscopic video release.
        !pattern!(r"(?i)^[ .-]*audio\b").is_match(&line[m.end()..])
    }) || pattern!(r"(?i)\bH(?:alf)?[ .-]?(?:SBS|OU)\b").is_match(line)
}

/// `Multi`/`Multiple` count audio tracks; `Multi Subs`/`Multiple Subtitle` are
/// subtitle evidence only.
fn multi_audio(line: &str) -> bool {
    pattern!(r"(?i)\bmulti(?:ple)?\b")
        .find_iter(line)
        .any(|m| !pattern!(r"(?i)^[ .-]*m?sub").is_match(&line[m.end()..]))
        || pattern!(r"(?i)\btri(?:ple)?[ .-]*(?:audio|dub\w*)\b").is_match(line)
}

/// `Dual` counts audio tracks; `Dual Sub`/`Dual Subs` are subtitle evidence only.
fn dual_audio(line: &str) -> bool {
    pattern!(r"(?i)\bdual[ .-]*(?:audio|áudio|line|lang\w*)\b").is_match(line)
        || pattern!(r"(?i)\bdual\b")
            .find_iter(line)
            .any(|m| !pattern!(r"(?i)^[ .-]*(?:sub|!)").is_match(&line[m.end()..]))
}

/// The whole-token dub markers add-ons write. `DUAL` and `MULTI` count audio
/// tracks and never imply a dub; only one of these words does.
fn dubbed(line: &str) -> bool {
    pattern!(r"(?i)\b(?:dub|dubs|dubbed|dubbing|dublado)\b").is_match(line)
}

fn audio_flags(line: &str, out: &mut Vec<&'static str>) {
    let mut push = |value: &'static str| {
        if !out.contains(&value) {
            out.push(value);
        }
    };
    if multi_audio(line) {
        push("multi");
    }
    if dual_audio(line) {
        push("dual");
    }
    if dubbed(line) {
        push("dubbed");
    }
}

fn canonical(values: Vec<&'static str>, order: &[&str]) -> Vec<String> {
    let mut values = values;
    values.sort_by_key(|value| order.iter().position(|known| known == value));
    values.into_iter().map(str::to_owned).collect()
}

/// Declared fields (same names as the output) win per field; otherwise the
/// release name decides. Flags never become audio languages.
pub fn source_release_facts(source: &Value) -> ReleaseFacts {
    let lines = release_lines(source);
    let declared_type = source["release_type"]
        .as_str()
        .and_then(|value| RELEASE_TYPES.iter().find(|known| **known == value))
        .map(|value| (*value).to_owned());
    let release_type = declared_type.or_else(|| {
        // A camera marker anywhere wins, as Torrentio's quality label does.
        if lines.iter().any(|line| cam(line)) {
            return Some("cam".into());
        }
        lines
            .iter()
            .find_map(|line| release_type(line))
            .map(str::to_owned)
    });
    let three_d = source["three_d"]
        .as_bool()
        .unwrap_or_else(|| lines.iter().any(|line| three_d(line)));
    let dynamic_range =
        declared_list(&source["dynamic_range"], &DYNAMIC_RANGES).unwrap_or_else(|| {
            let mut out = Vec::new();
            for line in &lines {
                dynamic_range(line, &mut out);
            }
            canonical(out, &DYNAMIC_RANGES)
        });
    let declared_base_layer = source["dv_base_layer"]
        .as_str()
        .and_then(|value| DV_BASE_LAYERS.iter().find(|known| **known == value))
        .map(|value| (*value).to_owned());
    let dv_base_layer = declared_base_layer.or_else(|| derived_base_layer(&lines, &dynamic_range));
    let video_codec = declared_codec(&source)
        .or_else(|| lines.iter().find_map(|line| codec(line).map(str::to_owned)));
    let audio_flags = declared_list(&source["audio_flags"], &AUDIO_FLAGS).unwrap_or_else(|| {
        let mut out = Vec::new();
        for line in &lines {
            audio_flags(line, &mut out);
        }
        canonical(out, &AUDIO_FLAGS)
    });
    ReleaseFacts {
        release_type,
        three_d,
        dynamic_range,
        dv_base_layer,
        video_codec,
        audio_flags,
        subtitle_languages: super::release_subtitles::subtitle_languages(source, &lines),
        seeders: seeders(source),
        binge_group: binge_group(&source),
        debrid_cached: debrid_cached(source),
        container: container(source, &lines),
        not_web_ready: not_web_ready(source),
        audio_codecs: audio_codecs(source),
        video_ten_bit: video_ten_bit(source, &lines),
        size_bytes: super::source_metadata::source_size_bytes(source),
    }
}
