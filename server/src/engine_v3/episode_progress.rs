use super::*;
use viptv_engine::{playback::PlaybackRecord, presentation::Card};

use super::scoped_library::{Key, PlaybackKeys, Stored};
use super::watched::BADGE as WATCHED;

#[derive(Clone, Copy)]
struct State {
    watched: bool,
    progress: Option<f64>,
    updated_millis: u64,
}

struct States {
    scoped: HashMap<Key, State>,
    legacy: HashMap<String, State>,
}

pub(super) fn mark(app: &App, profile: i64, detail: &mut Value) {
    let Some(episodes) = detail["episodes"].as_array_mut() else {
        return;
    };
    let Ok(db) = app.db.lock() else {
        return;
    };
    let mut playback = PlaybackKeys::new(&db, profile);
    let cards: Vec<Option<(Card, Vec<Key>)>> = episodes
        .iter()
        .map(|slot| {
            let mut card = serde_json::from_value::<Card>(slot.clone()).ok()?;
            // Never trust a provider or cached copy of private watch state.
            card.badges.retain(|badge| badge != WATCHED);
            card.progress = None;
            let episode = card.identity.kind == "series" && card.identity.episode.is_some();
            let keys = if episode { playback.of(&card) } else { Vec::new() };
            Some((card, keys))
        })
        .collect();
    let keys: Vec<&Key> = cards.iter().flatten().flat_map(|(_, keys)| keys).collect();
    let states = States {
        scoped: scoped(&db, profile, &keys).unwrap_or_default(),
        legacy: legacy(&db, profile, &keys).unwrap_or_default(),
    };
    for (slot, card) in episodes.iter_mut().zip(cards) {
        let Some((mut card, keys)) = card else {
            continue;
        };
        if let Some(state) = states.newest(&keys, scoped_library::anime_season_episode(&card)) {
            if state.progress.is_some() {
                card.progress = state.progress;
            } else if state.watched {
                card.badges.push(WATCHED.into());
            }
        }
        if let Ok(value) = serde_json::to_value(card) {
            *slot = value;
        }
    }
}

impl States {
    fn newest(&self, keys: &[Key], season: bool) -> Option<State> {
        let newer = |held: State, other: State| if other.updated_millis > held.updated_millis { other } else { held };
        let mut scoped = keys.iter().filter_map(|key| self.scoped.get(key).copied());
        let scoped = if season { scoped.reduce(newer) } else { scoped.next() };
        let legacy = keys.iter().filter(|key| in_legacy_store(key)).filter_map(|key| self.legacy.get(&key.2).copied());
        scoped.into_iter().chain(legacy).reduce(newer)
    }
}

fn in_legacy_store(key: &Key) -> bool {
    key.0 == "shared" || key.0 == "legacy" || anime_show::anime_season(&key.2)
}

fn scoped(db: &Connection, profile: i64, keys: &[&Key]) -> rusqlite::Result<HashMap<Key, State>> {
    let keys = json!(keys.iter().map(|key| [&key.0, &key.1, &key.2]).collect::<Vec<_>>()).to_string();
    let mut query = db.prepare(
        "SELECT r.identity_scope,r.kind,r.identity_id,r.value FROM json_each(?2) k CROSS JOIN engine_scoped_records r WHERE r.profile_id=?1 AND r.record_kind='playback' AND r.identity_scope=json_extract(k.value,'$[0]') AND r.kind=json_extract(k.value,'$[1]') AND r.identity_id=json_extract(k.value,'$[2]')",
    )?;
    let rows = query.query_map(params![profile, keys], |r| Ok((Key(r.get(0)?, r.get(1)?, r.get(2)?), r.get::<_, String>(3)?)))?;
    let mut states = HashMap::new();
    for row in rows {
        let (key, raw) = row?;
        let Ok(record) = PlaybackRecord::read(&raw) else {
            continue;
        };
        let resumable = record.can_resume();
        let state = State {
            watched: !resumable && record.completed_at_millis.is_some(),
            progress: resumable.then(|| record.progress()).flatten(),
            updated_millis: record.updated_at_millis,
        };
        states.insert(key, state);
    }
    Ok(states)
}

fn legacy(db: &Connection, profile: i64, keys: &[&Key]) -> rusqlite::Result<HashMap<String, State>> {
    let ids = json!(keys.iter().filter(|key| in_legacy_store(key)).map(|key| &key.2).collect::<Vec<_>>()).to_string();
    let mut query = db.prepare(
        "SELECT p.id,p.position,p.duration,p.updated_at,p.context FROM json_each(?2) k CROSS JOIN progress p WHERE p.profile_id=?1 AND p.type='series' AND p.id=k.value",
    )?;
    let rows = query.query_map(params![profile, ids], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?, r.get::<_, f64>(2)?, r.get::<_, i64>(3)?, r.get::<_, String>(4)?))
    })?;
    let mut states = HashMap::new();
    for row in rows {
        let (id, position, duration, updated, context) = row?;
        let context = serde_json::from_str::<Value>(&context).unwrap_or(Value::Null);
        let mut item = json!({"position":position,"duration":duration});
        crate::library::add_watch_fields(&mut item, &context);
        // A Stremio import writes a finished episode near offset zero, so the watched verdict outranks that offset.
        let watched = item["watched"] == true;
        let state = State {
            watched,
            progress: (!watched && duration > 0.0 && item["resume_active"] == true)
                .then(|| (position / duration).clamp(0.0, 1.0)),
            updated_millis: u64::try_from(updated).unwrap_or(0).saturating_mul(1000),
        };
        states.insert(id, state);
    }
    Ok(states)
}
