//! What a save of a playback means for a title that was removed from the queue.
use super::super::scoped_library::{self, Key, Saved};
use super::*;
use std::collections::HashSet;
use viptv_engine::playback::PlaybackRecord;

const SAVES_APART_MILLIS: u64 = 60_000;
const STOPPED_MILLIS: u64 = 10_000;
const MOVED_MILLIS: u64 = 1_000;

#[derive(Clone, Copy)]
pub(crate) struct Save {
    pub observed_at: u64,
    pub position_millis: u64,
    pub completed: bool,
}

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
struct Place {
    saved_at: u64,
    position_millis: u64,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Correction {
    at: u64,
    played: Option<Place>,
}

#[derive(Debug, PartialEq, Eq)]
enum Playback {
    Paused,
    Running,
    Started,
}

impl Save {
    /// Whether the position moved on with the clock since the last save of the same video.
    fn since(&self, last: Option<Place>) -> Playback {
        let Some(last) = last else {
            return Playback::Started;
        };
        if self.rests_at(last) {
            return Playback::Paused;
        }
        let elapsed = self.observed_at.saturating_sub(last.saved_at);
        if elapsed <= SAVES_APART_MILLIS && self.position_millis + STOPPED_MILLIS >= last.position_millis + elapsed {
            Playback::Running
        } else {
            Playback::Started
        }
    }

    /// `played` is the last save from before the correction: a correction isn't a playback that could go on.
    fn since_correction(&self, corrected: Place, played: Option<Place>) -> Playback {
        match self.since(played) {
            Playback::Started if self.rests_at(corrected) => Playback::Paused,
            playback => playback,
        }
    }

    fn rests_at(&self, place: Place) -> bool {
        !self.completed && self.position_millis.abs_diff(place.position_millis) < MOVED_MILLIS
    }

    fn after(&self, db: &Connection, profile: i64, last: Option<&Saved<PlaybackRecord>>) -> Result<Playback, ApiError> {
        let Some(last) = last else {
            return Ok(Playback::Started);
        };
        let place = Place { saved_at: last.updated, position_millis: last.value.position_millis };
        let ids = [last.key.2.as_str(), last.value.identity.id.as_str()];
        Ok(match Correction::stored_db(db, profile, &last.key.1, ids, last.updated)? {
            Some(correction) => self.since_correction(place, correction.played),
            None => self.since(Some(place)),
        })
    }
}

impl Correction {
    fn stored_db(db: &Connection, profile: i64, kind: &str, ids: [&str; 2], at: u64) -> Result<Option<Self>, ApiError> {
        db.query_row(
            "SELECT json_extract(context,'$.correction') FROM progress WHERE profile_id=?1 AND type=?2 AND id IN (?3,?4) AND json_extract(context,'$.correction.at')=?5 LIMIT 1",
            params![profile, kind, ids[0], ids[1], at],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(db_error)?
        .map(|raw| serde_json::from_str(&raw).map_err(|_| ApiError::from("Invalid correction")))
        .transpose()
    }
}

/// Call it before the correction is written: it reads the save that the correction replaces.
pub(crate) fn correction_db(db: &Connection, profile: i64, kind: &str, id: &str, at: u64) -> Result<Value, ApiError> {
    let last = db
        .query_row(
            "SELECT saved_at,position FROM (SELECT updated_at*1000 AS saved_at,CAST(ROUND(position*1000) AS INTEGER) AS position FROM progress WHERE profile_id=?1 AND type=?2 AND id=?3 UNION ALL SELECT updated_at_millis,json_extract(value,'$.position_millis') FROM engine_scoped_records WHERE profile_id=?1 AND record_kind='playback' AND kind=?2 AND (identity_id=?3 OR lookup_id=?3)) ORDER BY saved_at DESC LIMIT 1",
            params![profile, kind, id],
            |r| Ok(Place { saved_at: r.get(0)?, position_millis: r.get(1)? }),
        )
        .optional()
        .map_err(db_error)?;
    let played = match last {
        Some(last) => match Correction::stored_db(db, profile, kind, [id, id], last.saved_at)? {
            Some(earlier) => earlier.played,
            None => Some(last),
        },
        None => None,
    };
    Ok(json!(Correction { at, played }))
}

pub(crate) enum Removal {
    Absent,
    Untouched,
    Stays(HashSet<Key>),
    Ends(Vec<Key>),
}

impl Removal {
    pub(crate) fn read(
        db: &Connection,
        app: &App,
        profile: i64,
        (key, title): (Key, &MediaIdentity),
        last: Option<&Saved<PlaybackRecord>>,
        save: Save,
    ) -> Result<Self, ApiError> {
        let mut keys = vec![key];
        if crate::engine_v3::anime_show::anime_season(&title.id) && keys[0].2 != title.id {
            keys.push(Key("legacy".into(), title.kind.clone(), title.id.clone()));
        }
        let mut removed_at = None;
        for key in &keys {
            removed_at = removed_at.max(scoped_library::hidden_since_db(db, profile, key)?);
        }
        let Some(removed_at) = removed_at else {
            return Ok(Self::Absent);
        };
        match save.after(db, profile, last)? {
            Playback::Paused => Ok(Self::Untouched),
            Playback::Started if save.observed_at > removed_at => {
                for key in scoped_library::queued_seasons_db(db, profile, title)? {
                    if !keys.contains(&key) {
                        keys.push(key);
                    }
                }
                Ok(Self::Ends(keys))
            }
            _ => Ok(Self::Stays(scoped_library::all_dropped_db(db, app, profile)?)),
        }
    }

    pub(crate) fn settle(self, db: &Connection, app: &App, profile: i64, saved_at: u64) -> Result<(), ApiError> {
        match self {
            Self::Absent | Self::Untouched => Ok(()),
            Self::Stays(dropped) => scoped_library::keep_dropped_db(db, app, profile, &dropped, saved_at),
            Self::Ends(keys) => visibility::set_db(db, profile, &keys, false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: u64 = 1_700_000_000_000;
    const PLAYED: Place = Place { saved_at: START, position_millis: 600_000 };

    #[test]
    fn a_save_belongs_to_the_running_playback_while_the_position_moves_with_the_clock() {
        let after = |elapsed: u64, position_millis: u64, completed: bool| {
            Save { observed_at: START + elapsed, position_millis, completed }.since(Some(PLAYED))
        };
        for (what, playback, expected) in [
            ("the next save", after(15_000, 615_000, false), Playback::Running),
            ("a slow one", after(40_000, 640_000, false), Playback::Running),
            ("half speed", after(15_000, 607_500, false), Playback::Running),
            ("double speed", after(15_000, 630_000, false), Playback::Running),
            ("a jump ahead", after(15_000, 900_000, false), Playback::Running),
            ("the finish", after(15_000, 2_400_000, true), Playback::Running),
            ("a second finish", after(1_000, 600_000, true), Playback::Running),
            ("paused", after(20_000, 600_000, false), Playback::Paused),
            ("paused for hours", after(7_200_000, 600_400, false), Playback::Paused),
            ("opened again at once", after(35_000, 602_000, false), Playback::Started),
            ("opened again from the start", after(35_000, 15_000, false), Playback::Started),
            ("the next day", after(86_400_000, 615_000, false), Playback::Started),
            ("watched to the end the next day", after(86_400_000, 600_000, true), Playback::Started),
        ] {
            assert_eq!(playback, expected, "{what}");
        }
        assert_eq!(Save { observed_at: START, position_millis: 15_000, completed: false }.since(None), Playback::Started);
    }

    #[test]
    fn a_save_after_a_correction_is_compared_with_the_playback_before_it() {
        let after = |corrected_to: u64, elapsed: u64, position_millis: u64, played: Option<Place>| {
            let corrected = Place { saved_at: START + 5_000, position_millis: corrected_to };
            Save { observed_at: START + elapsed, position_millis, completed: false }.since_correction(corrected, played)
        };
        for (what, playback, expected) in [
            ("the player goes on", after(1_800_000, 15_000, 615_000, Some(PLAYED)), Playback::Running),
            ("the player goes on just after the corrected place", after(610_000, 15_000, 615_000, Some(PLAYED)), Playback::Running),
            ("the player goes on at the corrected place", after(615_000, 15_000, 615_000, Some(PLAYED)), Playback::Running),
            ("the player goes on after a mark as unwatched", after(0, 15_000, 615_000, Some(PLAYED)), Playback::Running),
            ("the player is paused", after(1_800_000, 7_200_000, 600_000, Some(PLAYED)), Playback::Paused),
            ("played from the start", after(0, 20_000, 15_000, Some(PLAYED)), Playback::Started),
            ("played from an earlier place", after(300_000, 20_000, 315_000, Some(PLAYED)), Playback::Started),
            ("played from a later place, hours after the last save", after(1_800_000, 7_200_000, 1_815_000, Some(PLAYED)), Playback::Started),
            ("opened at the corrected place", after(1_800_000, 7_200_000, 1_800_400, Some(PLAYED)), Playback::Paused),
            ("played for the first time", after(1_800_000, 20_000, 1_815_000, None), Playback::Started),
        ] {
            assert_eq!(playback, expected, "{what}");
        }
    }
}
