use super::{scoped_library::Saved, *};
use viptv_engine::playback::PlaybackRecord;

const BEGINS_AT_PERCENT: u64 = 5;

pub(crate) fn begun(position_millis: u64, duration_millis: u64) -> bool {
    duration_millis > 0
        && position_millis.saturating_mul(100) >= duration_millis.saturating_mul(BEGINS_AT_PERCENT)
}

pub(crate) fn short_open(
    db: &Connection,
    profile: i64,
    scope: Option<&str>,
    kind: &str,
    id: &str,
    position_millis: u64,
    duration_millis: u64,
) -> Result<bool, ApiError> {
    Ok(!begun(position_millis, duration_millis)
        && crate::library::was_item_watched(db, profile, scope, kind, id)?)
}

pub(crate) fn corrected_since(
    db: &Connection,
    profile: i64,
    kind: &str,
    id: &str,
    at_millis: u64,
) -> Result<bool, ApiError> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM progress WHERE profile_id=?1 AND type=?2 AND id=?3 AND json_extract(context,'$.progress_corrected_at')>?4)",
        params![profile, kind, id, at_millis],
        |r| r.get(0),
    )
    .map_err(db_error)
}

pub(crate) fn settles_at(
    own: Option<&Saved<PlaybackRecord>>,
    other: Option<&Saved<PlaybackRecord>>,
    at_millis: u64,
    completed: bool,
) -> Option<u64> {
    let newer = |saved: &&Saved<PlaybackRecord>| at_millis < saved.updated;
    let overtaken = [own, other]
        .into_iter()
        .flatten()
        .filter(newer)
        .any(|saved| !completed || !finish_outlasts(&saved.value, at_millis));
    if overtaken {
        return own.or(other).filter(newer).is_none().then_some(at_millis);
    }
    Some(other.filter(newer).map_or(at_millis, |other| other.updated + 1))
}

fn finish_outlasts(newer: &PlaybackRecord, finished_at: u64) -> bool {
    newer.position_millis > 0
        && !begun(newer.position_millis, newer.duration_millis)
        && newer.completed_at_millis.is_none_or(|completed| completed < finished_at)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rewatch_begins_at_five_percent_of_a_known_length() {
        for (position, duration, expected) in [
            (0, 100_000, false),
            (4_999, 100_000, false),
            (5_000, 100_000, true),
            (71_049, 1_421_000, false),
            (71_050, 1_421_000, true),
            (1, 1, true),
            (0, 0, false),
            (3_000_000, 0, false),
            (u64::MAX, u64::MAX, true),
        ] {
            assert_eq!(begun(position, duration), expected, "{position} of {duration}");
        }
    }
}
