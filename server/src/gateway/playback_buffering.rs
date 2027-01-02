use serde_json::{Map, Value};

pub(super) const HEARTBEAT_BODY_LIMIT: usize = 2048;

#[derive(Debug, Default, PartialEq)]
pub(super) struct BufferingStats {
    pub rebuffer_count: Option<u64>,
    pub rebuffer_ms: Option<u64>,
    pub buffered_ahead_seconds: Option<f64>,
    pub throughput_kbps: Option<u64>,
    pub source_bitrate_kbps: Option<u64>,
    pub video_decoder: Option<String>,
    pub audio_decoder: Option<String>,
    pub dropped_frames: Option<u64>,
    pub subtitle_renderer: Option<&'static str>,
    pub subtitle_failure: Option<String>,
    pub live_joins: Option<u64>,
    pub live_start_seconds: Option<f64>,
    pub live_join: Option<&'static str>,
    pub live_dropped_seconds: Option<f64>,
    pub live_clock_restarted: Option<bool>,
}

impl BufferingStats {
    pub const EMPTY: Self = Self {
        rebuffer_count: None,
        rebuffer_ms: None,
        buffered_ahead_seconds: None,
        throughput_kbps: None,
        source_bitrate_kbps: None,
        video_decoder: None,
        audio_decoder: None,
        dropped_frames: None,
        subtitle_renderer: None,
        subtitle_failure: None,
        live_joins: None,
        live_start_seconds: None,
        live_join: None,
        live_dropped_seconds: None,
        live_clock_restarted: None,
    };
}

#[derive(Default)]
pub(super) struct NativeAudioTelemetry {
    reported_codecs: u16,
}

impl NativeAudioTelemetry {
    pub fn record(&mut self, stats: &BufferingStats) -> Option<NativeAudioCodec> {
        let codec = NativeAudioCodec::from_decoder(stats.audio_decoder.as_deref()?)?;
        let bit = codec as u16;
        if self.reported_codecs & bit != 0 {
            return None;
        }
        self.reported_codecs |= bit;
        Some(codec)
    }
}

#[derive(Clone, Copy)]
#[repr(u16)]
pub(super) enum NativeAudioCodec {
    Aac = 1 << 0,
    Ac3 = 1 << 1,
    Alac = 1 << 2,
    AmrNb = 1 << 3,
    AmrWb = 1 << 4,
    Dts = 1 << 5,
    Eac3 = 1 << 6,
    Flac = 1 << 7,
    Mp3 = 1 << 8,
    Opus = 1 << 9,
    Pcm = 1 << 10,
    TrueHd = 1 << 11,
    Vorbis = 1 << 12,
}

impl NativeAudioCodec {
    fn from_decoder(name: &str) -> Option<Self> {
        if let Some(codec) = name.strip_prefix("ffmpegLavc60.3.100-") {
            return Some(match codec {
                "aac" => Self::Aac,
                "ac3" => Self::Ac3,
                "alac" => Self::Alac,
                "amrnb" => Self::AmrNb,
                "amrwb" => Self::AmrWb,
                "dca" => Self::Dts,
                "eac3" => Self::Eac3,
                "flac" => Self::Flac,
                "mp3" => Self::Mp3,
                "opus" => Self::Opus,
                "pcm_mulaw" | "pcm_alaw" => Self::Pcm,
                "truehd" => Self::TrueHd,
                "vorbis" => Self::Vorbis,
                _ => return None,
            });
        }
        Some(match name {
            "c2.android.aac.decoder" | "OMX.google.aac.decoder" => Self::Aac,
            "c2.android.flac.decoder" | "OMX.google.flac.decoder" => Self::Flac,
            "c2.android.mp3.decoder" | "OMX.google.mp3.decoder" => Self::Mp3,
            "c2.android.opus.decoder" | "OMX.google.opus.decoder" => Self::Opus,
            "c2.android.raw.decoder" | "OMX.google.raw.decoder" => Self::Pcm,
            "c2.android.vorbis.decoder" | "OMX.google.vorbis.decoder" => Self::Vorbis,
            _ => return None,
        })
    }

    fn label(self) -> &'static str {
        match self {
            Self::Aac => "aac",
            Self::Ac3 => "ac3",
            Self::Alac => "alac",
            Self::AmrNb => "amrnb",
            Self::AmrWb => "amrwb",
            Self::Dts => "dts",
            Self::Eac3 => "eac3",
            Self::Flac => "flac",
            Self::Mp3 => "mp3",
            Self::Opus => "opus",
            Self::Pcm => "pcm",
            Self::TrueHd => "truehd",
            Self::Vorbis => "vorbis",
        }
    }

    pub async fn report(self) {
        service_telemetry::in_context(
            service_telemetry::Telemetry::default().background_context(),
            async {
                tracing::info!(target: crate::NATIVE_AUDIO_OTLP_TARGET, parent: None, audio_codec = self.label(), "Native playback audio decoder reported");
            },
        ).await;
    }
}

pub(super) enum HeartbeatBody {
    Empty,
    EmptyObject,
    Buffering(BufferingStats),
}

pub(super) fn parse(body: &[u8]) -> Option<HeartbeatBody> {
    if body.is_empty() {
        return Some(HeartbeatBody::Empty);
    }
    let Value::Object(mut fields) = serde_json::from_slice(body).ok()? else {
        return None;
    };
    let buffering = fields.remove("buffering");
    if !fields.is_empty() {
        return None;
    }
    match buffering {
        None => Some(HeartbeatBody::EmptyObject),
        Some(Value::Object(stats)) => Some(HeartbeatBody::Buffering(BufferingStats::from(&stats))),
        Some(_) => None,
    }
}

impl From<&Map<String, Value>> for BufferingStats {
    fn from(stats: &Map<String, Value>) -> Self {
        let count = |key: &str, max: u64| stats.get(key)?.as_u64().filter(|n| *n <= max);
        let seconds = |key: &str, range: std::ops::RangeInclusive<f64>| {
            stats.get(key)?.as_f64().filter(|s| range.contains(s))
        };
        Self {
            rebuffer_count: count("rebuffer_count", 10_000),
            rebuffer_ms: count("rebuffer_ms", 3_600_000),
            buffered_ahead_seconds: seconds("buffered_ahead_seconds", 0.0..=86_400.0),
            throughput_kbps: count("throughput_kbps", 10_000_000),
            source_bitrate_kbps: count("source_bitrate_kbps", 1_000_000),
            video_decoder: decoder(stats.get("video_decoder")),
            audio_decoder: decoder(stats.get("audio_decoder")),
            dropped_frames: count("dropped_frames", 10_000_000),
            subtitle_renderer: subtitle_renderer(stats.get("subtitle_renderer")),
            subtitle_failure: exception_class(stats.get("subtitle_failure")),
            live_joins: count("live_joins", 1_000),
            live_start_seconds: seconds("live_start_seconds", -86_400.0..=86_400.0),
            live_join: live_join(stats.get("live_join")),
            live_dropped_seconds: seconds("live_dropped_seconds", 0.0..=86_400.0),
            live_clock_restarted: stats.get("live_clock_restarted").and_then(Value::as_bool),
        }
    }
}

const MEDIA_EXTENSIONS: [&str; 12] = [
    ".mkv", ".mp4", ".m4v", ".avi", ".ts", ".m2ts", ".m3u8", ".mpd", ".webm", ".mov", ".wmv", ".iso",
];

fn decoder(value: Option<&Value>) -> Option<String> {
    safe_name(value, |b| matches!(b, b'.' | b'_' | b'-' | b' '))
}

fn exception_class(value: Option<&Value>) -> Option<String> {
    safe_name(value, |b| matches!(b, b'.' | b'_' | b'-'))
}

fn safe_name(value: Option<&Value>, punctuation: impl Fn(u8) -> bool) -> Option<String> {
    let name = value?.as_str()?.trim();
    let lower = name.to_ascii_lowercase();
    let allowed = !name.is_empty()
        && name.len() <= 64
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || punctuation(b))
        && !MEDIA_EXTENSIONS.iter().any(|ext| lower.ends_with(ext));
    allowed.then(|| name.to_owned())
}

fn subtitle_renderer(value: Option<&Value>) -> Option<&'static str> {
    match value?.as_str()? {
        "libass" => Some("libass"),
        "media3_fallback" => Some("media3_fallback"),
        _ => None,
    }
}

fn live_join(value: Option<&Value>) -> Option<&'static str> {
    match value?.as_str()? {
        "kept" => Some("kept"),
        "dropped" => Some("dropped"),
        "no_match" => Some("no_match"),
        "only_old" => Some("only_old"),
        "too_late" => Some("too_late"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn stats(value: Value) -> BufferingStats {
        match parse(json!({ "buffering": value }).to_string().as_bytes()) {
            Some(HeartbeatBody::Buffering(stats)) => stats,
            _ => panic!("buffering body refused"),
        }
    }

    #[test]
    fn accepts_every_field_in_range_and_ignores_unknown_ones() {
        let parsed = stats(json!({
            "rebuffer_count": 2,
            "rebuffer_ms": 1500,
            "buffered_ahead_seconds": 12.5,
            "throughput_kbps": 24000,
            "source_bitrate_kbps": 8000,
            "video_decoder": "c2.android.hevc.decoder",
            "audio_decoder": "OMX.google.aac.decoder",
            "dropped_frames": 3,
            "subtitle_renderer": "media3_fallback",
            "subtitle_failure": "UnsatisfiedLinkError",
            "live_joins": 2,
            "live_start_seconds": -9.56,
            "live_join": "dropped",
            "live_dropped_seconds": 9.6,
            "live_clock_restarted": true,
            "future_field": "kept out"
        }));
        assert_eq!(
            parsed,
            BufferingStats {
                rebuffer_count: Some(2),
                rebuffer_ms: Some(1500),
                buffered_ahead_seconds: Some(12.5),
                throughput_kbps: Some(24000),
                source_bitrate_kbps: Some(8000),
                video_decoder: Some("c2.android.hevc.decoder".into()),
                audio_decoder: Some("OMX.google.aac.decoder".into()),
                dropped_frames: Some(3),
                subtitle_renderer: Some("media3_fallback"),
                subtitle_failure: Some("UnsatisfiedLinkError".into()),
                live_joins: Some(2),
                live_start_seconds: Some(-9.56),
                live_join: Some("dropped"),
                live_dropped_seconds: Some(9.6),
                live_clock_restarted: Some(true),
            }
        );
        for action in ["kept", "dropped", "no_match", "only_old", "too_late"] {
            assert_eq!(stats(json!({"live_join": action})).live_join, Some(action));
        }
        assert_eq!(stats(json!({"subtitle_renderer": "libass"})).subtitle_renderer, Some("libass"));
    }

    #[test]
    fn drops_wrong_types_out_of_range_values_and_unsafe_names() {
        let parsed = stats(json!({
            "rebuffer_count": -1,
            "rebuffer_ms": "1500",
            "buffered_ahead_seconds": 1e9,
            "throughput_kbps": 1.5,
            "source_bitrate_kbps": 2_000_000,
            "video_decoder": "https://host/movie",
            "audio_decoder": "Some.Movie.2024.1080p.mkv",
            "dropped_frames": null,
            "subtitle_renderer": "LIBASS",
            "subtitle_failure": "https://host/Some.Movie.ass",
            "live_joins": 1001,
            "live_start_seconds": -86_401,
            "live_join": "https://host/live/1.ts",
            "live_dropped_seconds": -1,
            "live_clock_restarted": "true"
        }));
        assert_eq!(parsed, BufferingStats::default());
        for name in ["", "a/b", "user:pass@host", "x".repeat(65).as_str(), "trailer.MP4"] {
            assert_eq!(decoder(Some(&json!(name))), None, "{name}");
            assert_eq!(exception_class(Some(&json!(name))), None, "{name}");
        }
        for renderer in ["", "ass", "media3", "libass ", "https://host/libass"] {
            assert_eq!(subtitle_renderer(Some(&json!(renderer))), None, "{renderer}");
        }
        for failure in ["Unsatisfied LinkError", "java.io.IOException: /sdcard/sub.ass", "Error@1"] {
            assert_eq!(exception_class(Some(&json!(failure))), None, "{failure}");
        }
        assert_eq!(subtitle_renderer(Some(&json!(1))), None);
    }

    #[test]
    fn keeps_the_heartbeat_envelope_strict() {
        assert!(matches!(parse(b""), Some(HeartbeatBody::Empty)));
        assert!(matches!(parse(b"{}"), Some(HeartbeatBody::EmptyObject)));
        for body in [
            json!([]),
            json!(0),
            json!({"extra": true}),
            json!({"buffering": 1}),
            json!({"buffering": {}, "extra": true}),
        ] {
            assert!(parse(body.to_string().as_bytes()).is_none(), "{body}");
        }
    }
}
