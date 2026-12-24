use super::{scoped_library::Saved, *};
use viptv_engine::playback::{reached_rewatch, PlaybackRecord};

pub(crate) fn short_open(
    db: &Connection,
    profile: i64,
    scope: Option<&str>,
    kind: &str,
    id: &str,
    position_millis: u64,
    duration_millis: u64,
) -> Result<bool, ApiError> {
    Ok(!reached_rewatch(position_millis, duration_millis)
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
        && !reached_rewatch(newer.position_millis, newer.duration_millis)
        && newer.completed_at_millis.is_none_or(|completed| completed < finished_at)
}
