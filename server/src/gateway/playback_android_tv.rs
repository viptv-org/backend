use super::*;
use crate::app_state::StreamMediaFacts;

pub(super) fn route(labels: &StreamMediaFacts, client: &Facts) -> Direct {
    let listed = |codec: &String| client.audio_codecs.iter().any(|known| known.eq_ignore_ascii_case(codec));
    // Android TV plays a file with undecodable audio silently instead of failing.
    if !labels.audio_codecs.iter().all(listed)
        || !direct_video_compatible(labels, client)
        || decoder(labels, client).is_some_and(|decoder| labels.height > Some(decoder.max_height()))
    {
        Direct::Never
    } else if !labels.audio_codecs.is_empty() && video_label_fits(labels, client) {
        Direct::First
    } else {
        Direct::UnlessInspected
    }
}

fn decoder<'a>(labels: &StreamMediaFacts, client: &'a Facts) -> Option<&'a cast::VideoFact> {
    let codec = canonical_video_codec(labels.video_codec.as_deref()?);
    client.video.iter().find(|fact| canonical_video_codec(fact.codec()) == codec)
}

fn video_label_fits(labels: &StreamMediaFacts, client: &Facts) -> bool {
    let (Some(codec), Some(height)) = (labels.video_codec.as_deref(), labels.height) else {
        return false;
    };
    let codec = canonical_video_codec(codec);
    let Some(decoder) = decoder(labels, client) else {
        let client_without_decoder_limits = client.video.is_empty();
        return client_without_decoder_limits
            && codec == "h264"
            && height <= 1080
            && labels.hdr_formats.is_empty();
    };
    // HEVC release names often leave out that the video is 10-bit.
    let bit_depth_fits = codec == "h264" || decoder.ten_bit();
    let dolby_vision_fits = labels.hdr_formats.iter().all(|format| format != "dv")
        || labels.hdr_formats.len() > 1
        || cast::supports_dolby_vision(client);
    bit_depth_fits
        && dolby_vision_fits
        && decoder.max_level().is_none_or(|max| max >= highest_usual_level(&codec, height))
}

fn highest_usual_level(codec: &str, height: u32) -> u32 {
    match (codec, height <= 1080) {
        ("h264", true) => 41,
        ("h264", false) => 51,
        ("hevc", true) => 123,
        ("hevc", false) => 153,
        _ => 0,
    }
}
