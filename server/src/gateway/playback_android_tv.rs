use super::*;
use crate::app_state::StreamMediaFacts;

/// An Android TV can switch to an audio track it cannot decode and show a picture without sound,
/// so the original goes straight to the player only when the release facts leave no such doubt.
pub(super) fn route(facts: &StreamMediaFacts, client: &Facts) -> Direct {
    let playable = facts
        .audio_codecs
        .iter()
        .filter(|codec| client.audio_codecs.iter().any(|known| known.eq_ignore_ascii_case(codec)))
        .count();
    if (playable == 0 && !facts.audio_codecs.is_empty())
        || !direct_video_compatible(facts, client)
        || decoder(facts, client).is_some_and(|decoder| facts.height > Some(decoder.max_height()))
    {
        Direct::Never
    } else if playable > 0 && playable == facts.audio_codecs.len() && decodes_video(facts, client) {
        Direct::First
    } else {
        Direct::UnlessInspected
    }
}

fn decoder<'a>(facts: &StreamMediaFacts, client: &'a Facts) -> Option<&'a cast::VideoFact> {
    let codec = canonical_video_codec(facts.video_codec.as_deref()?);
    client.video.iter().find(|fact| canonical_video_codec(fact.codec()) == codec)
}

fn decodes_video(facts: &StreamMediaFacts, client: &Facts) -> bool {
    let (Some(codec), Some(height)) = (facts.video_codec.as_deref(), facts.height) else {
        return false;
    };
    let codec = canonical_video_codec(codec);
    let Some(decoder) = decoder(facts, client) else {
        // Older apps send no decoder limits; every Android TV decodes ordinary 1080p H.264.
        return client.video.is_empty()
            && codec == "h264"
            && height <= 1080
            && facts.hdr_formats.is_empty();
    };
    // Releases name no level, so the decoder has to cover the highest one common at their size.
    let level = match (codec.as_str(), height <= 1080) {
        ("h264", true) => 41,
        ("h264", false) => 51,
        ("hevc", true) => 123,
        ("hevc", false) => 153,
        _ => 0,
    };
    // Only H.264 releases can be assumed 8-bit when their label names no depth.
    (codec == "h264" || decoder.ten_bit())
        && decoder.max_level().is_none_or(|max| max >= level)
        && (facts.hdr_formats.iter().all(|format| format != "dv")
            || facts.hdr_formats.len() > 1
            || cast::supports_dolby_vision(client))
}

/// Whether a gateway failed before it could look at the source. Any other failure is about the
/// source, the provider or this playback, and the original would run into it as well.
pub(super) fn left_uninspected(error: &Error) -> bool {
    matches!(
        error,
        Error::Code(
            "gateway_required"
                | "gateway_not_found"
                | "gateway_unavailable"
                | "gateway_not_ready"
                | "gateway_key_rejected"
                | "gateway_scope_missing"
                | "gateway_capacity"
                | "gateway_encoder_capacity"
                | "gateway_cleanup_pending"
                | "gateway_checks_busy"
                | "gateway_dns_unavailable"
                | "gateway_private_destination"
                | "gateway_redirect_rejected"
                | "gateway_protocol_invalid"
                | "invalid_gateway_endpoint"
                | "invalid_gateway_key"
                | "invalid_secret_envelope"
                | "secret_key_unavailable"
                | "secret_authentication_failed"
        )
    )
}
