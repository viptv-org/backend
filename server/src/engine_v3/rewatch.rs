use super::{scoped_library::Saved, *};
use viptv_engine::playback::{begins_rewatch, kept_length, reached_rewatch, PlaybackRecord, PAST_LENGTH_MILLIS};

pub(crate) fn short_open(
    db: &Connection,
    profile: i64,
    scope: Option<&str>,
    kind: &str,
    id: &str,
    position_millis: u64,
    duration_millis: u64,
) -> Result<bool, ApiError> {
    if reached_rewatch(position_millis, duration_millis) {
        return Ok(false);
    }
    Ok(crate::library::finished_length(db, profile, scope, kind, id)?
        .is_some_and(|length| !begins_rewatch(position_millis, duration_millis, length)))
}

pub(crate) fn known_length(position_millis: u64, duration_millis: u64, stored_millis: u64, ended: bool) -> (u64, u64) {
    if !ended {
        return (position_millis, kept_length(position_millis, duration_millis, stored_millis));
    }
    if duration_millis > 0 {
        return (duration_millis, duration_millis);
    }
    if stored_millis > 0 && position_millis <= stored_millis.saturating_add(PAST_LENGTH_MILLIS) {
        return (stored_millis, stored_millis);
    }
    (position_millis, 0)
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
    finished_length: Option<u64>,
) -> Option<u64> {
    let newer = |saved: &&Saved<PlaybackRecord>| at_millis < saved.updated;
    let overtaken = [own, other]
        .into_iter()
        .flatten()
        .filter(newer)
        .any(|saved| finished_length.is_none_or(|length| !finish_outlasts(&saved.value, at_millis, length)));
    if overtaken {
        return own.or(other).filter(newer).is_none().then_some(at_millis);
    }
    Some(other.filter(newer).map_or(at_millis, |other| other.updated + 1))
}

fn finish_outlasts(newer: &PlaybackRecord, finished_at: u64, finished_length: u64) -> bool {
    newer.position_millis > 0
        && !begins_rewatch(newer.position_millis, newer.duration_millis, finished_length)
        && newer.completed_at_millis.is_none_or(|completed| completed < finished_at)
}
