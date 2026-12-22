use super::*;
use viptv_engine::identity::MediaIdentity;

const LONGEST_CLIP_MILLIS: u64 = 150_000;
const LONGEST_CLIP_WITHOUT_SAVED_LENGTH_MILLIS: u64 = 35_000;
const TIMES_SHORTER: u64 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StandIn {
    pub evidence: &'static str,
    pub expected_millis: u64,
}

pub(crate) struct Title<'a> {
    pub kind: &'a str,
    pub id: &'a str,
    pub parent: Option<&'a str>,
    pub season: Option<u32>,
    pub runtime_minutes: Option<u32>,
}

impl<'a> Title<'a> {
    pub(crate) fn new(
        identity: &'a MediaIdentity,
        parent: Option<&'a MediaIdentity>,
        runtime_minutes: Option<u32>,
    ) -> Self {
        Self {
            kind: &identity.kind,
            id: &identity.id,
            parent: parent.map(|parent| parent.id.as_str()),
            season: identity.episode.as_ref().map(|episode| episode.season_number()),
            runtime_minutes,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Lengths {
    saved: Option<u64>,
    runtime: Option<u64>,
    season: Option<u64>,
    special: bool,
}

pub(crate) fn possible(duration: u64) -> bool {
    (1..=LONGEST_CLIP_MILLIS).contains(&duration)
}

fn judge(duration: u64, known: Lengths) -> Option<StandIn> {
    let far_shorter = |expected: &u64| duration.saturating_mul(TIMES_SHORTER) <= *expected;
    if !possible(duration)
        || known.runtime.is_some_and(|runtime| !far_shorter(&runtime))
    {
        return None;
    }
    let found = |evidence, expected: Option<u64>| {
        expected
            .filter(far_shorter)
            .map(|expected_millis| StandIn { evidence, expected_millis })
    };
    found("saved_length", known.saved).or_else(|| {
        if known.special || duration > LONGEST_CLIP_WITHOUT_SAVED_LENGTH_MILLIS {
            return None;
        }
        found("runtime", known.runtime).or_else(|| found("season", known.season))
    })
}

pub(crate) fn detect(
    db: &Connection,
    profile: i64,
    title: &Title,
    saved: Option<u64>,
    duration: u64,
) -> Result<Option<StandIn>, ApiError> {
    if title.kind == "live" || !possible(duration) {
        return Ok(None);
    }
    let known = Lengths {
        saved,
        runtime: title
            .runtime_minutes
            .filter(|minutes| *minutes > 0)
            .map(|minutes| u64::from(minutes) * 60_000),
        season: usual_season_length(db, profile, title)?,
        special: title.season == Some(0),
    };
    Ok(judge(duration, known))
}

fn usual_season_length(db: &Connection, profile: i64, title: &Title) -> Result<Option<u64>, ApiError> {
    let Some((parent, season)) = title.parent.zip(title.season) else {
        return Ok(None);
    };
    let mut lengths = db
        .prepare("SELECT CAST(json_extract(value,'$.duration_millis') AS INTEGER) AS length FROM engine_scoped_records WHERE profile_id=?1 AND record_kind='playback' AND kind=?2 AND identity_id!=?3 AND lookup_id!=?3 AND json_extract(value,'$.parent_identity.id')=?4 AND COALESCE(json_extract(value,'$.identity.episode.season'),1)=?5 AND length>0 UNION ALL SELECT CAST(duration*1000 AS INTEGER) AS length FROM progress WHERE profile_id=?1 AND type=?2 AND id!=?3 AND title_id=?4 AND json_extract(context,'$.season')=?5 AND length>0 LIMIT 500")
        .map_err(db_error)?
        .query_map(params![profile, title.kind, title.id, parent, season], |row| row.get::<_, u64>(0))
        .map_err(db_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(db_error)?;
    lengths.sort_unstable();
    Ok(lengths.get(lengths.len() / 2).copied())
}

// Several titles can share an opaque id; the shortest keeps a real short title from being refused.
pub(crate) fn saved_length(db: &Connection, profile: i64, kind: &str, id: &str) -> Result<Option<u64>, ApiError> {
    let scoped: Option<u64> = db
        .query_row("SELECT MIN(MAX(json_extract(value,'$.duration_millis'),json_extract(value,'$.position_millis'))) FROM engine_scoped_records r WHERE profile_id=?1 AND record_kind='playback' AND kind=?2 AND (identity_id=?3 OR lookup_id=?3 OR EXISTS(SELECT 1 FROM engine_verified_lookup_bindings b WHERE b.profile_id=r.profile_id AND b.kind=r.kind AND b.lookup_id=?3 AND b.identity_scope=r.identity_scope AND b.identity_id=r.identity_id))",
            params![profile, kind, id], |row| row.get(0))
        .map_err(db_error)?;
    if scoped.is_some() {
        return Ok(scoped);
    }
    db.query_row("SELECT CAST(MAX(duration,position)*1000 AS INTEGER) FROM progress WHERE profile_id=?1 AND type=?2 AND id=?3",
        params![profile, kind, id], |row| row.get(0))
        .optional()
        .map_err(db_error)
}

pub(crate) fn cached_runtime(app: &App, kind: &str, id: &str) -> Option<u32> {
    let principal = app.identity().key();
    let cards = app.verified_cards.lock().ok()?;
    cards
        .iter()
        .filter(|((owner, _, _, card_kind, card_id, _), _)| {
            *owner == principal && card_kind == kind && card_id == id
        })
        .filter_map(|(_, card)| card.metadata.as_ref()?.runtime_minutes)
        .min()
}

#[cfg(test)]
mod tests {
    use super::*;

    const EPISODE: u64 = 1_420_400;

    fn saved(length: u64) -> Lengths {
        Lengths { saved: Some(length), ..Default::default() }
    }

    #[test]
    fn every_clip_length_shipped_by_common_addons_is_recognised_against_a_saved_episode() {
        for clip in [8_000, 20_000, 30_000, 120_000] {
            assert_eq!(judge(clip, saved(EPISODE)).unwrap().evidence, "saved_length", "{clip}");
        }
    }

    #[test]
    fn real_short_titles_are_never_stand_ins() {
        let long = Lengths { saved: Some(EPISODE), runtime: Some(24 * 60_000), season: Some(EPISODE), special: false };
        for (name, duration, known) in [
            ("nothing is known", 30_000, Lengths::default()),
            ("a 3-minute episode in a 24-minute season", 180_000, long),
            ("the shortest 3-minute episode", 151_000, long),
            ("a 3-minute episode seen before", 180_000, saved(180_000)),
            ("a minute-long episode in a 24-minute season", 60_230, Lengths { season: Some(EPISODE), ..Default::default() }),
            ("a half-minute special", 30_000, Lengths { season: Some(EPISODE), runtime: Some(24 * 60_000), special: true, saved: None }),
            ("a short whose metadata says so", 100_000, Lengths { saved: Some(EPISODE), runtime: Some(2 * 60_000), ..Default::default() }),
            ("a season of half-minute episodes", 30_000, Lengths { season: Some(31_000), ..Default::default() }),
            ("an unknown length", 0, long),
        ] {
            assert_eq!(judge(duration, known), None, "{name}");
        }
    }

    #[test]
    fn a_first_viewing_is_judged_by_runtime_then_by_the_season() {
        let runtime = Lengths { runtime: Some(24 * 60_000), season: Some(EPISODE), ..Default::default() };
        assert_eq!(judge(30_000, runtime), Some(StandIn { evidence: "runtime", expected_millis: 1_440_000 }));
        let season = Lengths { season: Some(EPISODE), ..Default::default() };
        assert_eq!(judge(30_000, season), Some(StandIn { evidence: "season", expected_millis: EPISODE }));
        assert_eq!(judge(120_000, runtime), None);
    }

    #[test]
    fn a_half_minute_clip_replacing_a_three_minute_episode_is_recognised() {
        assert!(judge(30_000, saved(180_000)).is_some());
    }
}
