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

#[derive(Debug, PartialEq, Eq)]
enum Playback {
    Paused,
    Running,
    Started,
}

impl Save {
    /// Whether the position moved on with the clock since the last save of the same video.
    fn since(&self, last: Option<(u64, u64)>) -> Playback {
        let Some((saved_at, position)) = last else {
            return Playback::Started;
        };
        if !self.completed && self.position_millis.abs_diff(position) < MOVED_MILLIS {
            return Playback::Paused;
        }
        let elapsed = self.observed_at.saturating_sub(saved_at);
        if elapsed <= SAVES_APART_MILLIS && self.position_millis + STOPPED_MILLIS >= position + elapsed {
            Playback::Running
        } else {
            Playback::Started
        }
    }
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
        match save.since(last.map(|last| (last.updated, last.value.position_millis))) {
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

    #[test]
    fn a_save_belongs_to_the_running_playback_while_the_position_moves_with_the_clock() {
        const START: u64 = 1_700_000_000_000;
        let after = |elapsed: u64, position_millis: u64, completed: bool| {
            Save { observed_at: START + elapsed, position_millis, completed }.since(Some((START, 600_000)))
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
}
