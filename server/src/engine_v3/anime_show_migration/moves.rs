use super::*;
use crate::engine_v3::{
    rewatch,
    scoped_library::{self, Key, Saved, Stored},
};
use viptv_engine::playback::PlaybackRecord;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Store {
    Progress,
    Scoped,
}
impl Store {
    fn other(self) -> Self {
        match self {
            Self::Progress => Self::Scoped,
            Self::Scoped => Self::Progress,
        }
    }
}

pub(super) struct Row {
    saved: Saved<PlaybackRecord>,
    completed: bool,
    corrected_at: Option<u64>,
    finished_at: Option<u64>,
    context: Value,
}

pub(super) fn key(id: &str) -> Key {
    Key("shared".into(), "series".into(), id.into())
}

impl Row {
    pub(super) fn read(
        db: &Connection,
        profile: i64,
        store: Store,
        key: &Key,
    ) -> Result<Option<Self>, ApiError> {
        if store == Store::Scoped {
            let Some(raw) = scoped_library::by_key::<Value>(db, profile, "playback", key)? else {
                return Ok(None);
            };
            let record = PlaybackRecord::read(&raw.value.to_string())?;
            return Ok(Some(Self {
                completed: scoped_library::finished(&raw.value, &record),
                corrected_at: None,
                finished_at: raw.value["completed_at_millis"].as_u64(),
                context: Value::Null,
                saved: Saved {
                    key: raw.key,
                    value: record,
                    added: raw.added,
                    updated: raw.updated,
                    verified: raw.verified,
                },
            }));
        }
        let Some(saved) = scoped_library::legacy_playback_key(db, profile, key)? else {
            return Ok(None);
        };
        let (position, duration, context): (f64, f64, String) = db
            .query_row(
                "SELECT position,duration,context FROM progress WHERE profile_id=?1 AND type='series' AND id=?2",
                params![profile, key.2],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map_err(db_error)?;
        let context: Value = serde_json::from_str(&context).unwrap_or(Value::Null);
        Ok(Some(Self {
            completed: crate::library::watched(
                &json!({"position":position,"duration":duration}),
                &context,
            ),
            corrected_at: context["progress_corrected_at"].as_u64(),
            finished_at: saved.value.completed_at_millis,
            context,
            saved,
        }))
    }

    pub(super) fn follow(&mut self, moved: &BTreeMap<String, String>) {
        let next = self.context["stremio_continuation"]["id"].as_str().and_then(|id| moved.get(id));
        if let Some(next) = next.cloned() {
            self.context["stremio_continuation"]["id"] = json!(next);
        }
    }

    fn is_correction(&self) -> bool {
        self.corrected_at.is_some_and(|at| at >= self.saved.updated)
    }

    fn marked_by_import(&self) -> bool {
        self.context["stremio_import_watched"] == true && self.context["progress_corrected"] != true
    }

    fn written_at(&self) -> u64 {
        self.corrected_at.unwrap_or(0).max(self.saved.updated)
    }

    pub(super) fn turn(&self) -> (bool, u64) {
        (!self.is_correction(), self.written_at())
    }
}

/// Settles a season's row under the show as if it were written there now, so call it in `Row::turn` order.
pub(super) fn episode(
    db: &Connection,
    profile: i64,
    store: Store,
    from: &Key,
    row: &Row,
    target: &Target,
    tvdb: TvdbEpisode,
) -> Result<(), ApiError> {
    let to = target.id.as_str();
    let at = row.saved.updated;
    if *from == key(to) {
        return rename_episode(db, profile, store, from, row, target, tvdb, at);
    }
    let (Ok(own), Ok(other)) = (
        Row::read(db, profile, store, &key(to)),
        Row::read(db, profile, store.other(), &key(to)),
    ) else {
        return Ok(());
    };
    let refused = rewatch::corrected_since(db, profile, "series", to, row.written_at())?
        || (!row.completed
            && !row.is_correction()
            && rewatch::short_open(
                db,
                profile,
                Some("shared"),
                "series",
                to,
                row.saved.value.position_millis,
                row.saved.value.duration_millis,
            )?);
    let settled = if refused {
        None
    } else {
        rewatch::settles_at(
            own.as_ref().map(|own| &own.saved),
            other.as_ref().map(|other| &other.saved),
            at,
            row.completed.then_some(row.saved.value.position_millis.max(row.saved.value.duration_millis)),
        )
    };
    let placed = settled.or((!refused && own.is_none()).then_some(at));
    if let Some(time) = placed {
        if own.is_some() {
            forget_episode(db, profile, store, &key(to))?;
        }
        rename_episode(db, profile, store, from, row, target, tvdb, time)?;
    } else {
        forget_episode(db, profile, store, from)?;
    }
    rebind(db, profile, from, to)?;
    if row.is_correction()
        && settled.is_some()
        && other.as_ref().is_some_and(|other| other.saved.updated <= row.written_at())
    {
        scoped_library::correct_db(
            db,
            profile,
            "series",
            to,
            row.saved.value.position_millis,
            row.saved.value.duration_millis,
            row.completed,
            row.written_at(),
        )?;
    }
    let overtaken = settled.is_none().then_some(row);
    let replaced = placed.and(own.as_ref());
    for lost in overtaken.into_iter().chain(replaced) {
        if let Some(corrected) = lost.corrected_at {
            db.execute(
                "UPDATE progress SET context=json_set(context,'$.progress_corrected_at',?3) WHERE profile_id=?1 AND type='series' AND id=?2 AND COALESCE(json_extract(context,'$.progress_corrected_at'),0)<?3",
                params![profile, to, corrected],
            )
            .map_err(db_error)?;
        }
        if lost.marked_by_import() && !rewatch::corrected_since(db, profile, "series", to, lost.written_at())? {
            db.execute(
                "UPDATE progress SET context=json_set(context,'$.stremio_import_watched',json('true')) WHERE profile_id=?1 AND type='series' AND id=?2 AND COALESCE(json_extract(context,'$.watched_override'),1)=1",
                params![profile, to],
            )
            .map_err(db_error)?;
        }
        if let Some(finished) = lost.finished_at {
            if !rewatch::corrected_since(db, profile, "series", to, finished)? {
                scoped_library::past_watch_db(db, profile, &key(to), finished)?;
            }
        }
    }
    Ok(())
}

fn rename_episode(
    db: &Connection,
    profile: i64,
    store: Store,
    from: &Key,
    row: &Row,
    target: &Target,
    tvdb: TvdbEpisode,
    time: u64,
) -> Result<(), ApiError> {
    if store == Store::Scoped {
        db.execute(
            "UPDATE engine_scoped_records SET identity_scope='shared',identity_id=?3,updated_at_millis=?4,value=json_set(value,'$.updated_at_millis',?4) WHERE profile_id=?1 AND record_kind='playback' AND identity_scope=?5 AND kind='series' AND identity_id=?2",
            params![profile, from.2, target.id, time, from.0],
        )
        .map_err(db_error)?;
        let held = &row.saved.value.identity;
        if held.episode.as_ref().map(|held| (held.season, held.episode)) != Some((Some(tvdb.season), tvdb.episode)) {
            // An add-on's id counts within the season, so it still names the episode.
            let id = if from.0 == "shared" { &target.id } else { &held.id };
            let shown = identity(id, &held.ids, Some((tvdb.season, tvdb.episode))).to_string();
            db.execute(
                "UPDATE engine_scoped_records SET lookup_id=json_extract(?3,'$.id'),lookup_identity=?3,value=CASE WHEN json_type(value,'$.presentation')='object' THEN json_set(value,'$.identity',json(?3),'$.presentation.identity',json(?3)) ELSE json_set(value,'$.identity',json(?3)) END WHERE profile_id=?1 AND record_kind='playback' AND identity_scope='shared' AND kind='series' AND identity_id=?2",
                params![profile, target.id, shown],
            )
            .map_err(db_error)?;
        }
        return Ok(());
    }
    db.execute(
        "UPDATE progress SET id=?3,title_id=?4,context=?5,poster=COALESCE(NULLIF(poster,''),?6),updated_at=?7 WHERE profile_id=?1 AND type='series' AND id=?2",
        params![
            profile,
            from.2,
            target.id,
            target.show,
            episode_context(&row.context, target, tvdb).to_string(),
            crate::engine_v3::art::identity_poster(&target.identity()),
            scoped_library::settled_seconds(time, row.saved.updated)
        ],
    )
    .map_err(db_error)?;
    db.execute(
        "UPDATE OR REPLACE engine_watch_counts SET id=?3 WHERE profile_id=?1 AND type='series' AND id=?2",
        params![profile, from.2, target.id],
    )
    .map_err(db_error)?;
    Ok(())
}

fn forget_episode(db: &Connection, profile: i64, store: Store, key: &Key) -> Result<(), ApiError> {
    if store == Store::Scoped {
        return scoped_library::delete_key(db, profile, "playback", key).map(drop);
    }
    db.execute(
        "DELETE FROM progress WHERE profile_id=?1 AND type='series' AND id=?2",
        params![profile, key.2],
    )
    .map_err(db_error)?;
    Ok(())
}

fn rebind(db: &Connection, profile: i64, from: &Key, to: &str) -> Result<(), ApiError> {
    db.execute(
        "UPDATE OR REPLACE engine_verified_lookup_bindings SET identity_scope='shared',identity_id=?3 WHERE profile_id=?1 AND identity_scope=?4 AND kind='series' AND identity_id=?2",
        params![profile, from.2, to, from.0],
    )
    .map_err(db_error)?;
    Ok(())
}

pub(super) fn saved_title(
    db: &Connection,
    profile: i64,
    store: Store,
    from: &Key,
    target: &Target,
) -> Result<(), ApiError> {
    let to = key(&target.id);
    let (table, id) = match store {
        Store::Progress => ("favorites WHERE type='series' AND ?3='shared'", "id"),
        Store::Scoped => (
            "engine_scoped_records WHERE record_kind='favorite' AND identity_scope=?3 AND kind='series'",
            "identity_id",
        ),
    };
    let added = |title: &Key| -> Result<Option<i64>, ApiError> {
        db.query_row(
            &format!("SELECT COALESCE(added_at_millis,0) FROM {table} AND profile_id=?1 AND {id}=?2"),
            params![profile, title.2, title.0],
            |r| r.get(0),
        )
        .optional()
        .map_err(db_error)
    };
    let Some(moved) = added(from)?.filter(|_| *from != to) else {
        return Ok(());
    };
    let held = added(&to)?;
    let loser = held.map(|held| if held >= moved { from } else { &to });
    if let Some(loser) = loser {
        db.execute(
            &format!("DELETE FROM {table} AND profile_id=?1 AND {id}=?2"),
            params![profile, loser.2, loser.0],
        )
        .map_err(db_error)?;
    }
    rebind(db, profile, from, &to.2)?;
    if loser == Some(from) {
        return Ok(());
    }
    if store == Store::Scoped {
        db.execute(
            "UPDATE engine_scoped_records SET identity_scope='shared',identity_id=?3 WHERE profile_id=?1 AND record_kind='favorite' AND identity_scope=?4 AND kind='series' AND identity_id=?2",
            params![profile, from.2, to.2, from.0],
        )
        .map_err(db_error)?;
        return Ok(());
    }
    let raw: String = db
        .query_row(
            "SELECT context FROM favorites WHERE profile_id=?1 AND type='series' AND id=?2",
            params![profile, from.2],
            |r| r.get(0),
        )
        .map_err(db_error)?;
    let mut context: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
    if context["identity"].is_object() {
        context["identity"] = identity(&target.id, &target.ids, None);
    }
    db.execute(
        "UPDATE favorites SET id=?3,context=?4,poster=COALESCE(NULLIF(poster,''),?5) WHERE profile_id=?1 AND type='series' AND id=?2",
        params![
            profile,
            from.2,
            to.2,
            context.to_string(),
            crate::engine_v3::art::identity_poster(&target.identity())
        ],
    )
    .map_err(db_error)?;
    Ok(())
}
