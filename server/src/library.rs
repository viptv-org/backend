//! Bounded personal libraries and deliberate viewing-history corrections.
use super::*;
use serde::Deserialize;
use viptv_engine::playback::reached_completion_seconds;

#[derive(Default, Deserialize)]
pub struct Page {
    offset: Option<u32>,
    limit: Option<u32>,
    exclude_live: Option<bool>,
}
pub async fn favorites_page(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(profile): Path<i64>,
    Query(page): Query<Page>,
) -> ApiResult {
    let app = app.with_lease(lease);
    blocking(move || {
        let db=app.db.lock().unwrap(); app.require_profile(&db,profile)?;
        let offset=page.offset.unwrap_or(0); let limit=page.limit.unwrap_or(40).clamp(1,100);
        let allowed=kids::sql_allowed("favorites.type","favorites.id","?1");
        let total:i64=db.query_row(&format!("SELECT count(*) FROM favorites WHERE profile_id=?1 AND (?2=0 OR type!='live') AND {allowed}"),params![profile,page.exclude_live.unwrap_or(false)],|r|r.get(0)).map_err(db_error)?;
        let items=db.prepare(&format!("SELECT id,type,name,poster FROM favorites WHERE profile_id=?1 AND (?4=0 OR type!='live') AND {allowed} ORDER BY name COLLATE NOCASE,type,id LIMIT ?2 OFFSET ?3")).map_err(db_error)?
            .query_map(params![profile,limit,offset,page.exclude_live.unwrap_or(false)],|r|Ok(json!({"id":r.get::<_,String>(0)?,"type":r.get::<_,String>(1)?,"name":r.get::<_,String>(2)?,"poster":r.get::<_,Option<String>>(3)?}))).map_err(db_error)?.collect::<Result<Vec<_>,_>>().map_err(db_error)?;
        Ok(axum::Json(json!({"items":items,"offset":offset,"total":total,"next_offset":((offset as i64 + limit as i64)<total).then_some(offset as i64+limit as i64)})))
    }).await
}
pub async fn toggle(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(profile): Path<i64>,
    axum::Json(item): axum::Json<Value>,
) -> ApiResult {
    let app = app.with_lease(lease);
    let raw = text(&item, "id", 512)?.to_owned();
    let kind = media_type(&item)?.to_owned();
    let id = engine_v3::anime_show::canonical_id(&app, &kind, &raw)
        .await
        .unwrap_or(raw);
    let tracking_app = app.clone();
    let (response, tracking_event) = blocking(move || {
        let name = text(&item, "name", 512)?;
        let mut db = app.db.lock().unwrap();
        app.require_profile(&db, profile)?;
        kids::require_item(&db, &app.identity(), &kind, &id)?;
        let tx = db.transaction().map_err(db_error)?;
        let removed = tx
            .execute(
                "DELETE FROM favorites WHERE profile_id=?1 AND type=?2 AND id=?3",
                params![profile, kind, id],
            )
            .map_err(db_error)?;
        if removed == 0 {
            let poster = item["poster"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| engine_v3::art::poster_url(&id));
            tx.execute(
                "INSERT INTO favorites(profile_id,id,type,name,poster,added_at_millis) VALUES(?1,?2,?3,?4,?5,?6)",
                params![profile, id, kind, name, poster,util::now_millis()],
            )
            .map_err(db_error)?;
        }
        tx.commit().map_err(db_error)?;
        let saved = removed == 0;
        let identity = viptv_engine::identity::MediaIdentity {
            id,
            kind,
            ids: Vec::new(),
            episode: None,
            edition: None,
        };
        Ok((
            axum::Json(json!({"ok":true,"saved":saved})),
            (identity, if saved { "libraryAdd" } else { "libraryRemove" }),
        ))
    })
    .await?;
    crate::addon::tracking::enqueue_library_event(
        &tracking_app,
        profile,
        &tracking_event.0,
        tracking_event.1,
        &[],
    );
    Ok(response)
}

pub async fn history_page(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(profile): Path<i64>,
    Query(page): Query<Page>,
) -> ApiResult {
    let app = app.with_lease(lease);
    blocking(move || {
        let db=app.db.lock().unwrap(); app.require_profile(&db,profile)?;
        let offset=page.offset.unwrap_or(0); let limit=page.limit.unwrap_or(20).clamp(1,100);
        let allowed=kids::sql_allowed("progress.type","progress.id","?1");
        let total:i64=db.query_row(&format!("SELECT count(*) FROM progress WHERE profile_id=?1 AND type!='live' AND {allowed}"),[profile],|r|r.get(0)).map_err(db_error)?;
        let items=db.prepare(&format!("SELECT id,type,name,poster,position,duration,updated_at,context FROM progress WHERE profile_id=?1 AND type!='live' AND {allowed} ORDER BY updated_at DESC,rowid DESC LIMIT ?2 OFFSET ?3")).map_err(db_error)?
            .query_map(params![profile,limit,offset],|r|{
                let mut item=json!({"id":r.get::<_,String>(0)?,"type":r.get::<_,String>(1)?,"name":r.get::<_,String>(2)?,"poster":r.get::<_,Option<String>>(3)?,"position":r.get::<_,f64>(4)?,"duration":r.get::<_,f64>(5)?,"updated_at":r.get::<_,i64>(6)?});
                if let Ok(raw)=serde_json::from_str::<Value>(&r.get::<_,String>(7)?){add_watch_fields(&mut item,&raw);engine_v3::history::restore(&mut item,&raw);if let Ok(context)=matching_context(&raw){item.as_object_mut().unwrap().extend(context.as_object().unwrap().clone());}}
                Ok(item)
            }).map_err(db_error)?.collect::<Result<Vec<_>,_>>().map_err(db_error)?;
        Ok(axum::Json(json!({"items":items,"offset":offset,"total":total,"next_offset":((offset as i64+limit as i64)<total).then_some(offset as i64+limit as i64)})))
    }).await
}

pub(crate) fn was_item_watched(
    tx: &Connection,
    profile: i64,
    scope: Option<&str>,
    kind: &str,
    id: &str,
) -> Result<bool, ApiError> {
    Ok(finished_length(tx, profile, scope, kind, id)?.is_some())
}

// `Some(0)` is a finished title whose length was never known.
pub(crate) fn finished_length(
    tx: &Connection,
    profile: i64,
    scope: Option<&str>,
    kind: &str,
    id: &str,
) -> Result<Option<u64>, ApiError> {
    use rusqlite::OptionalExtension;
    let legacy: Option<(f64, f64, i64, String)> = tx
        .query_row(
            "SELECT position,duration,updated_at,context FROM progress WHERE profile_id=?1 AND type=?2 AND id=?3",
            params![profile, kind, id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .map_err(db_error)?;
    let legacy_state = legacy.and_then(|(pos, dur, updated, raw)| {
        let context = serde_json::from_str::<Value>(&raw).unwrap_or(Value::Null);
        if scope.is_some_and(|scope| scope != "shared") && context["progress_corrected"] != true {
            return None;
        }
        let is_watched = watched(&json!({"position": pos, "duration": dur}), &context);
        let updated_millis = u64::try_from(updated).unwrap_or(0).saturating_mul(1000);
        Some((is_watched.then_some((pos.max(dur) * 1000.0).round() as u64), updated_millis))
    });
    let scoped: Option<(String, u64)> = tx
        .query_row(
            "SELECT value,updated_at_millis FROM engine_scoped_records WHERE profile_id=?1 AND record_kind='playback' AND kind=?2 AND (identity_id=?3 OR lookup_id=?3) AND (?4 IS NULL OR identity_scope=?4) ORDER BY updated_at_millis DESC LIMIT 1",
            params![profile, kind, id, scope],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(db_error)?;
    let scoped_state = scoped.and_then(|(raw, updated)| {
        let value = serde_json::from_str::<Value>(&raw).ok()?;
        let record = serde_json::from_value::<viptv_engine::playback::PlaybackRecord>(value.clone()).ok()?;
        let is_watched = crate::engine_v3::scoped_library::finished(&value, &record);
        Some((is_watched.then_some(record.position_millis.max(record.duration_millis)), updated))
    });
    Ok(match (legacy_state, scoped_state) {
        (Some((lw, lt)), Some((sw, st))) => {
            if st > lt {
                sw
            } else if lt > st {
                lw
            } else {
                lw.max(sw)
            }
        }
        (Some((lw, _)), None) => lw,
        (None, Some((sw, _))) => sw,
        (None, None) => None,
    })
}

fn simkl_episode_parts(id: &str) -> Option<(String, u32, u32)> {
    let parts: Vec<&str> = id.split(':').collect();
    if parts.len() != 5 || parts[0] != "simkl" {
        return None;
    }
    if !matches!(parts[1], "tv" | "anime" | "shows" | "tv_shows") {
        return None;
    }
    let title_num: u64 = parts[2].parse().ok().filter(|n| *n > 0)?;
    let season: u32 = parts[3].parse().ok()?;
    let episode: u32 = parts[4].parse().ok()?;
    let cat = if matches!(parts[1], "shows" | "tv_shows") {
        "tv"
    } else {
        parts[1]
    };
    Some((format!("simkl:{cat}:{title_num}"), season, episode))
}

fn single_tracking_target(
    kind: &str,
    id: &str,
    title: &str,
    merged: &Value,
) -> (
    viptv_engine::identity::MediaIdentity,
    Vec<crate::addon::tracking::LibraryVideo>,
) {
    if kind != "series" {
        return (
            viptv_engine::identity::MediaIdentity {
                id: id.to_owned(),
                kind: kind.to_owned(),
                ids: Vec::new(),
                episode: None,
                edition: None,
            },
            Vec::new(),
        );
    }
    let parsed_simkl = simkl_episode_parts(id);
    let season = merged["season"]
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())
        .or_else(|| parsed_simkl.as_ref().map(|(_, s, _)| *s));
    let episode = merged["episode"]
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())
        .or_else(|| parsed_simkl.as_ref().map(|(_, _, e)| *e));
    let meta_id = merged["series_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| parsed_simkl.map(|(series, _, _)| series))
        .unwrap_or_else(|| title.to_owned());
    let is_episode = season.is_some() || episode.is_some() || meta_id != id;
    let videos = if is_episode {
        vec![crate::addon::tracking::LibraryVideo {
            id: id.to_owned(),
            season,
            episode,
        }]
    } else {
        Vec::new()
    };
    (
        viptv_engine::identity::MediaIdentity {
            id: meta_id,
            kind: "series".into(),
            ids: Vec::new(),
            episode: None,
            edition: None,
        },
        videos,
    )
}

async fn correct_episodes_batch(
    app: App,
    profile: i64,
    item: Value,
) -> ApiResult {
    use rusqlite::OptionalExtension;
    let id = text(&item, "id", 512)?.to_owned();
    let kind = media_type(&item)?.to_owned();
    if kind != "series" {
        return Err("Episode batch corrections require a series".into());
    }
    let name = text(&item, "name", 512)?.to_owned();
    let action = text(&item, "action", 32)?.to_owned();
    if !matches!(action.as_str(), "watched" | "unwatched") {
        return Err("Invalid progress action".into());
    }
    let raw_series_id = item["series_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(&id)
        .to_owned();
    let series_id = engine_v3::anime_show::canonical_id(&app, "series", &raw_series_id)
        .await
        .unwrap_or(raw_series_id);
    let raw_episodes = item["episodes"]
        .as_array()
        .filter(|arr| !arr.is_empty() && arr.len() <= 2000)
        .ok_or("Invalid episodes list")?
        .clone();
    let parent_poster = item["poster"].as_str().map(str::to_owned);
    let parent_context = matching_context(&item)?;
    let tracking_app = app.clone();
    let action_for_tracking = action.clone();
    let (response, tracking_event) = blocking(move || {
        let mut db = app.db.lock().unwrap();
        app.require_profile(&db, profile)?;
        kids::require_item(&db, &app.identity(), "series", &series_id)?;
        let dropped = engine_v3::continuation::releases::settle_removals(&db, &app, &app.request_lease(), profile)?;
        let tx = db.transaction().map_err(db_error)?;
        let updated = activity_time(&tx, profile)?;
        let corrected_at = updated.max(0) as u64 * 1000;
        let mut changed_videos: Vec<crate::addon::tracking::LibraryVideo> = Vec::new();
        let mut updated_count: usize = 0;
        let title_id = continuation::title_id(&json!({
            "id": series_id,
            "type": "series",
            "series_id": series_id,
        }));
        for entry in raw_episodes {
            let mut ep_obj = match entry {
                Value::String(ep_id) => json!({"id": ep_id}),
                Value::Object(map) => Value::Object(map),
                _ => return Err("Invalid episode entry".into()),
            };
            let ep_id = text(&ep_obj, "id", 512)?.to_owned();
            if ep_id.chars().any(char::is_control) {
                return Err("Invalid id".into());
            }
            kids::require_item(&tx, &app.identity(), "series", &ep_id)?;
            ep_obj["series_id"] = json!(series_id);
            let ep_name = ep_obj["name"]
                .as_str()
                .filter(|s| !s.trim().is_empty() && s.len() <= 512)
                .unwrap_or(&name)
                .to_owned();
            let ep_poster = ep_obj["poster"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| parent_poster.clone());
            let ep_context = matching_context(&ep_obj)?;
            let was_watched = was_item_watched(&tx, profile, None, "series", &ep_id)?;
            let previous: Option<(f64, String)> = tx
                .query_row(
                    "SELECT duration,context FROM progress WHERE profile_id=?1 AND type='series' AND id=?2",
                    params![profile, ep_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(db_error)?;
            let mut duration = previous
                .as_ref()
                .map(|v| v.0)
                .filter(|v| *v > 0.0)
                .unwrap_or_else(|| ep_obj["duration"].as_f64().unwrap_or(0.0));
            if !duration.is_finite() || !(0.0..=1e9).contains(&duration) {
                return Err("Invalid duration".into());
            }
            let mut position = if action == "watched" { duration } else { 0.0 };
            let mut merged = previous
                .as_ref()
                .and_then(|v| serde_json::from_str::<Value>(&v.1).ok())
                .filter(|v| v.is_object())
                .unwrap_or(json!({}));
            merged
                .as_object_mut()
                .unwrap()
                .extend(parent_context.as_object().unwrap().clone());
            merged
                .as_object_mut()
                .unwrap()
                .extend(ep_context.as_object().unwrap().clone());
            merged["series_id"] = json!(series_id);
            merged["progress_corrected"] = json!(true);
            merged["progress_corrected_at"] = json!(util::now_millis());
            merged["watched_override"] = if action == "watched" {
                json!(true)
            } else {
                Value::Null
            };
            merged.as_object_mut().unwrap().remove("stremio_import_watched");
            merged.as_object_mut().unwrap().remove("stremio_completion_only");
            merged
                .as_object_mut()
                .unwrap()
                .remove("stremio_watch_date_unknown");
            merged["correction"] =
                engine_v3::continuation::replay::correction_db(&tx, profile, "series", &ep_id, corrected_at)?;
            let settled = engine_v3::scoped_library::correct_db(
                &tx,
                profile,
                "series",
                &ep_id,
                (position * 1000.0).round() as u64,
                (duration * 1000.0).round() as u64,
                action == "watched",
                corrected_at,
            )?;
            if let Some((at, total)) = settled {
                position = at;
                duration = total;
            }
            let completed = watched(&json!({"position":position,"duration":duration}), &merged);
            engine_v3::library_stats::observe(&tx, profile, "series", &ep_id, completed)?;
            tx.execute(
                "INSERT INTO progress(profile_id,id,type,name,poster,position,duration,updated_at,context,title_id) VALUES(?1,?2,'series',?3,?4,?5,?6,?7,?8,?9) ON CONFLICT(profile_id,type,id) DO UPDATE SET name=excluded.name,poster=COALESCE(excluded.poster,progress.poster),position=excluded.position,duration=excluded.duration,updated_at=excluded.updated_at,context=excluded.context,title_id=excluded.title_id",
                params![
                    profile,
                    ep_id,
                    ep_name,
                    ep_poster,
                    position,
                    duration,
                    updated,
                    merged.to_string(),
                    title_id
                ],
            )
            .map_err(db_error)?;
            updated_count += 1;
            let state_changed = (action == "watched" && !was_watched && completed)
                || (action == "unwatched" && was_watched && !completed);
            if state_changed {
                let parsed_simkl = simkl_episode_parts(&ep_id);
                let season = merged["season"]
                    .as_u64()
                    .and_then(|v| u32::try_from(v).ok())
                    .or_else(|| parsed_simkl.as_ref().map(|(_, s, _)| *s));
                let episode = merged["episode"]
                    .as_u64()
                    .and_then(|v| u32::try_from(v).ok())
                    .or_else(|| parsed_simkl.as_ref().map(|(_, _, e)| *e));
                changed_videos.push(crate::addon::tracking::LibraryVideo {
                    id: ep_id,
                    season,
                    episode,
                });
            }
        }
        tx.execute(
            "DELETE FROM continuation_cache WHERE profile_id=?1 AND series_id=?2",
            params![profile, title_id],
        )
        .map_err(db_error)?;
        engine_v3::scoped_library::keep_removed_db(&tx, &app, profile, ("series", &title_id), &dropped, corrected_at)?;
        tx.commit().map_err(db_error)?;
        let changed_count = changed_videos.len();
        let meta_identity = viptv_engine::identity::MediaIdentity {
            id: series_id,
            kind: "series".into(),
            ids: Vec::new(),
            episode: None,
            edition: None,
        };
        Ok((
            axum::Json(json!({
                "ok": true,
                "updated": updated_count,
                "changed": changed_count,
                "watched": action == "watched",
            })),
            (!changed_videos.is_empty()).then_some((meta_identity, changed_videos)),
        ))
    })
    .await?;
    if let Some((identity, videos)) = tracking_event {
        crate::addon::tracking::enqueue_library_event(
            &tracking_app,
            profile,
            &identity,
            &action_for_tracking,
            &videos,
        );
    }
    Ok(response)
}

pub async fn correct(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(profile): Path<i64>,
    axum::Json(item): axum::Json<Value>,
) -> ApiResult {
    use rusqlite::OptionalExtension;
    let app = app.with_lease(lease);
    if item.get("episodes").is_some_and(|v| !v.is_null()) {
        let corrected = correct_episodes_batch(app.clone(), profile, item).await?;
        engine_v3::continuation::releases::schedule(&app, &app.request_lease(), profile);
        return Ok(corrected);
    }
    let item=match engine_v3::anime_show::canonical_progress(&app,&item).await{Some(value)=>value,None=>item};
    let tracking_app = app.clone();
    let tracking_item = item.clone();
    let (result, library_event)=blocking(move || {
        let id=text(&item,"id",512)?; let kind=media_type(&item)?; let name=text(&item,"name",512)?;
        if kind=="live" {return Err("Live channels do not have episode progress".into());}
        let action=text(&item,"action",32)?;
        let context=matching_context(&item)?;
        let mut db=app.db.lock().unwrap(); app.require_profile(&db,profile)?;
        kids::require_item(&db,&app.identity(),kind,id)?;
        let dropped=engine_v3::continuation::releases::settle_removals(&db,&app,&app.request_lease(),profile)?;
        let tx=db.transaction().map_err(db_error)?;
        let was_watched = was_item_watched(&tx, profile, None, kind, id)?;
        let previous:Option<(f64,String)>=tx.query_row("SELECT duration,context FROM progress WHERE profile_id=?1 AND type=?2 AND id=?3",params![profile,kind,id],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(db_error)?;
        let mut duration=previous.as_ref().map(|v|v.0).filter(|v|*v>0.0).unwrap_or_else(||item["duration"].as_f64().unwrap_or(0.0));
        if !duration.is_finite() || !(0.0..=1e9).contains(&duration){return Err("Invalid duration".into());}
        let mut position=match action {
            "watched"=>duration,
            "unwatched"=>0.0,
            "position"=>item["position"].as_f64().ok_or("Invalid position")?,
            _=>return Err("Invalid progress action".into()),
        };
        if !position.is_finite() || !(0.0..=1e9).contains(&position) || (duration>0.0 && position>duration){return Err("Invalid position".into());}
        let mut merged=previous.as_ref().and_then(|v|serde_json::from_str::<Value>(&v.1).ok()).filter(|v|v.is_object()).unwrap_or(json!({}));
        merged.as_object_mut().unwrap().extend(context.as_object().unwrap().clone());
        merged["progress_corrected"]=json!(true);
        merged["progress_corrected_at"]=json!(util::now_millis());
        merged["watched_override"]=if action=="watched" {json!(true)}else{Value::Null};
        merged.as_object_mut().unwrap().remove("stremio_import_watched");
        merged.as_object_mut().unwrap().remove("stremio_completion_only");
        merged.as_object_mut().unwrap().remove("stremio_watch_date_unknown");
        let mut identity=merged.clone(); identity["id"]=json!(id); identity["type"]=json!(kind);
        let title=continuation::title_id(&identity);
        // A correction made in the same second must become the series' newest activity.
        let updated=activity_time(&tx,profile)?;
        let name=engine_v3::scoped_library::episode_name(&tx,profile,kind,id,name)?;
        let corrected_at=updated.max(0) as u64*1000;
        merged["correction"]=engine_v3::continuation::replay::correction_db(&tx,profile,kind,id,corrected_at)?;
        let settled=engine_v3::scoped_library::correct_db(&tx,profile,kind,id,(position*1000.0).round() as u64,(duration*1000.0).round() as u64,action=="watched",corrected_at)?;
        if let Some((at,total))=settled {position=at;duration=total;}
        let completed = watched(&json!({"position":position,"duration":duration}), &merged);
        engine_v3::library_stats::observe(&tx,profile,kind,id,completed)?;
        tx.execute("INSERT INTO progress(profile_id,id,type,name,poster,position,duration,updated_at,context,title_id) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10) ON CONFLICT(profile_id,type,id) DO UPDATE SET name=excluded.name,poster=COALESCE(excluded.poster,progress.poster),position=excluded.position,duration=excluded.duration,updated_at=excluded.updated_at,context=excluded.context,title_id=excluded.title_id",params![profile,id,kind,name,item["poster"].as_str(),position,duration,updated,merged.to_string(),title]).map_err(db_error)?;
        tx.execute("DELETE FROM continuation_cache WHERE profile_id=?1 AND series_id=?2",params![profile,title]).map_err(db_error)?;
        engine_v3::scoped_library::keep_removed_db(&tx,&app,profile,(kind,&title),&dropped,corrected_at)?;
        tx.commit().map_err(db_error)?;
        let state_changed = (action == "watched" && !was_watched && completed)
            || (action == "unwatched" && was_watched && !completed);
        let library_event = state_changed.then(|| {
            let (meta_identity, videos) = single_tracking_target(kind, id, &title, &merged);
            (meta_identity, action.to_owned(), videos)
        });
        let mut response = json!({"ok":true,"position":position,"duration":duration});
        add_watch_fields(&mut response, &merged);
        Ok((axum::Json(response), library_event))
    }).await?;
    if tracking_item["type"] == "series" {
        engine_v3::continuation::releases::schedule(&tracking_app, &tracking_app.request_lease(), profile);
    }
    if let Some((identity, action, videos)) = library_event {
        crate::addon::tracking::enqueue_library_event(
            &tracking_app,
            profile,
            &identity,
            &action,
            &videos,
        );
    }
    if tracking_item["action"] == "watched" {
        crate::simkl::schedule_progress(tracking_app, profile, tracking_item, true).await;
    }
    Ok(result)
}

#[derive(Deserialize)]
pub struct SeriesHistory {
    series_id: String,
}
pub async fn series_history(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(profile): Path<i64>,
    Query(query): Query<SeriesHistory>,
) -> ApiResult {
    let app = app.with_lease(lease);
    blocking(move || {
        if query.series_id.is_empty() || query.series_id.len()>512 {return Err("Invalid series identity".into());}
        let db=app.db.lock().unwrap(); app.require_profile(&db,profile)?;
        kids::require_item(&db,&app.identity(),"series",&query.series_id)?;
        // Matches the existing metadata episode ceiling; never fetch another show's history.
        let items=db.prepare("SELECT id,position,duration,updated_at,context FROM progress WHERE profile_id=?1 AND type='series' AND title_id=?2 ORDER BY updated_at DESC,rowid DESC LIMIT 2000").map_err(db_error)?
            .query_map(params![profile,query.series_id],|r|{
                let mut item=json!({"id":r.get::<_,String>(0)?,"type":"series","position":r.get::<_,f64>(1)?,"duration":r.get::<_,f64>(2)?,"updated_at":r.get::<_,i64>(3)?});
                if let Ok(raw)=serde_json::from_str::<Value>(&r.get::<_,String>(4)?){add_watch_fields(&mut item,&raw);engine_v3::history::restore(&mut item,&raw);if let Ok(context)=matching_context(&raw){item.as_object_mut().unwrap().extend(context.as_object().unwrap().clone());}}
                Ok(item)
            }).map_err(db_error)?.collect::<Result<Vec<_>,_>>().map_err(db_error)?;
        Ok(axum::Json(json!(items)))
    }).await
}

pub fn init(db: &Connection) -> rusqlite::Result<()> {
    let has_context: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('favorites') WHERE name='context')",
        [],
        |r| r.get(0),
    )?;
    if !has_context {
        db.execute_batch("ALTER TABLE favorites ADD COLUMN context TEXT NOT NULL DEFAULT '{}'")?;
    }
    let has_added:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('favorites') WHERE name='added_at_millis')",[],|r|r.get(0))?;
    if !has_added{db.execute_batch("ALTER TABLE favorites ADD COLUMN added_at_millis INTEGER")?;}
    db.execute_batch("CREATE INDEX IF NOT EXISTS favorites_paging ON favorites(profile_id,name COLLATE NOCASE,type,id); CREATE INDEX IF NOT EXISTS progress_paging ON progress(profile_id,updated_at DESC);")
}

pub fn add_watch_fields(item: &mut Value, context: &Value) {
    let position = item["position"].as_f64().unwrap_or(0.0);
    let duration = item["duration"].as_f64().unwrap_or(0.0);
    let completion_only = context["stremio_completion_only"] == true;
    let watched = watched(item, context);
    let unfinished = if duration > 0.0 { !reached_completion_seconds(position, duration) } else { !watched };
    item["watched"] = json!(watched);
    item["resume_active"] = json!(!completion_only && position > 0.0 && unfinished);
    item["watch_date_known"] = json!(context["stremio_watch_date_unknown"] != true);
    item["completion_only"] = json!(completion_only);
}
/// Explicit completion does not turn an unknown runtime into a fabricated duration.
pub fn watched(item: &Value, context: &Value) -> bool {
    if context["progress_corrected"] != true && context["stremio_import_watched"] == true {
        return true;
    }
    context["watched_override"].as_bool().unwrap_or_else(|| {
        reached_completion_seconds(item["position"].as_f64().unwrap_or(0.0), item["duration"].as_f64().unwrap_or(0.0))
    })
}

// Keep activity ordering stable when a correction and playback arrive in one second.
pub fn activity_time(db: &Connection, profile: i64) -> Result<i64, ApiError> {
    db.query_row(
        "SELECT MAX(?2,COALESCE(MAX(updated_at),0)+1) FROM progress WHERE profile_id=?1",
        params![profile, util::now()],
        |r| r.get(0),
    )
    .map_err(db_error)
}
