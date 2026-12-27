use super::*;

pub(crate) async fn profiles_authenticated(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
) -> ApiResult {
    profiles(State(app.with_lease(lease))).await
}
pub(crate) async fn create_profile_authenticated(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    value: axum::Json<Value>,
) -> ApiResult {
    create_profile(State(app.with_lease(lease)), value).await
}
pub(crate) async fn update_profile_authenticated(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    path: Path<i64>,
    value: axum::Json<Value>,
) -> ApiResult {
    update_profile(State(app.with_lease(lease)), path, value).await
}
pub(crate) async fn delete_profile_authenticated(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(id): Path<i64>,
) -> ApiResult {
    let app = app.with_lease(lease);
    let worker = app.clone();
    blocking(move || {
        let mut db = worker.db.lock().unwrap();
        let tx = db.transaction().map_err(db_error)?;
        worker.request_lease().validate(&tx)?;
        let principal = worker.identity();
        kids::require_parent(&tx, &principal)?;
        let account = principal.account_id().ok_or("Account required")?;
        let owns: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM profile_owners WHERE account_id=?1 AND profile_id=?2)",
                params![account, id],
                |r| r.get(0),
            )
            .map_err(db_error)?;
        if !owns {
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                "Profile access denied".into(),
            ));
        }
        if auth::primary_profile(&tx, account)? == Some(id) {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "The primary profile cannot be deleted".into(),
            ));
        }
        tx.execute("DELETE FROM profiles WHERE id=?1", [id])
            .map_err(db_error)?;
        tx.commit().map_err(db_error)?;
        Ok(())
    })
    .await?;
    app.release_resources(|principal| {
        matches!(principal, auth::Principal::Account { profile_id, .. } if *profile_id == Some(id))
    });
    Ok(axum::Json(json!({"deleted":true})))
}
pub(crate) async fn favorites_authenticated(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    path: Path<i64>,
) -> ApiResult {
    favorites(State(app.with_lease(lease)), path).await
}
pub(crate) async fn save_favorite_authenticated(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    path: Path<i64>,
    value: axum::Json<Value>,
) -> ApiResult {
    save_favorite(State(app.with_lease(lease)), path, value).await
}
pub(crate) async fn delete_favorite_authenticated(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    path: Path<(i64, String, String)>,
) -> ApiResult {
    delete_favorite(State(app.with_lease(lease)), path).await
}
pub(crate) async fn progress_authenticated(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    path: Path<i64>,
) -> ApiResult {
    progress(State(app.with_lease(lease)), path).await
}
pub(crate) async fn save_progress_authenticated(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    path: Path<i64>,
    value: axum::Json<Value>,
) -> ApiResult {
    save_progress(State(app.with_lease(lease)), path, value).await
}
pub(crate) fn text<'a>(v: &'a Value, key: &str, max: usize) -> Result<&'a str, ApiError> {
    let s = v[key]
        .as_str()
        .ok_or_else(|| ApiError::from(format!("Missing {key}")))?;
    if s.trim().is_empty() || s.len() > max {
        return Err(format!("Invalid {key}").into());
    }
    Ok(s)
}
pub(crate) fn media_type(v: &Value) -> Result<&str, ApiError> {
    let k = text(v, "type", 16)?;
    if !["movie", "series", "live"].contains(&k) {
        return Err("Invalid media type".into());
    }
    Ok(k)
}
pub(crate) async fn profiles(State(a): State<App>) -> ApiResult {
    blocking(move || {
        let db = a.db.lock().unwrap();
        a.request_lease().validate(&db)?;
        let account_id = a.identity().account_id().ok_or_else(auth::unauthorized)?;
        Ok(axum::Json(json!(auth::list_profiles(&db, account_id)?)))
    })
    .await
}
pub(crate) async fn create_profile(
    State(a): State<App>,
    axum::Json(v): axum::Json<Value>,
) -> ApiResult {
    blocking(move || {
        let mut db = a.db.lock().unwrap();
        let tx = db.transaction().map_err(db_error)?;
        a.request_lease().validate(&tx)?;
        let account_id = a.identity().account_id().ok_or_else(auth::unauthorized)?;
        kids::require_parent(&tx, &a.identity())?;
        let profile = auth::create_profile(&tx, account_id, &v)?;
        tx.commit().map_err(db_error)?;
        Ok(axum::Json(profile))
    })
    .await
}
pub(crate) async fn update_profile(
    State(a): State<App>,
    Path(id): Path<i64>,
    axum::Json(v): axum::Json<Value>,
) -> ApiResult {
    blocking(move || {
        let mut db = a.db.lock().unwrap();
        let tx = db.transaction().map_err(db_error)?;
        a.request_lease().validate(&tx)?;
        let account_id = a.identity().account_id().ok_or_else(auth::unauthorized)?;
        kids::require_parent(&tx, &a.identity())?;
        let profile = auth::update_profile(&tx, account_id, id, &v)?;
        tx.commit().map_err(db_error)?;
        Ok(axum::Json(profile))
    })
    .await
}

pub(crate) async fn favorites(State(a): State<App>, Path(id): Path<i64>) -> ApiResult {
    blocking(move || {
    let db = a.db.lock().unwrap();
    a.require_profile(&db, id)?;
    let mut q=db.prepare("SELECT id,type,name,poster FROM favorites WHERE profile_id=?1 ORDER BY name LIMIT 5000").map_err(db_error)?;
    let r=q.query_map([id],|r|Ok(json!({"id":r.get::<_,String>(0)?,"type":r.get::<_,String>(1)?,"name":r.get::<_,String>(2)?,"poster":r.get::<_,Option<String>>(3)?}))).map_err(db_error)?.collect::<Result<Vec<_>,_>>().map_err(db_error)?;
    Ok(axum::Json(json!(r)))
    }).await
}
pub(crate) async fn save_favorite(
    State(a): State<App>,
    Path(profile): Path<i64>,
    axum::Json(v): axum::Json<Value>,
) -> ApiResult {
    let id = text(&v, "id", 512)?.to_owned();
    let kind = media_type(&v)?.to_owned();
    let stored = engine_v3::anime_show::canonical_id(&a, &kind, &id)
        .await
        .unwrap_or(id);
    let tracking_app = a.clone();
    let (response, added) = blocking(move || {
        let name = text(&v, "name", 512)?;
        let db = a.db.lock().unwrap();
        a.require_profile(&db, profile)?;
        let existed: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM favorites WHERE profile_id=?1 AND type=?2 AND id=?3) OR EXISTS(SELECT 1 FROM engine_scoped_records WHERE profile_id=?1 AND record_kind='favorite' AND identity_scope='shared' AND kind=?2 AND identity_id=?3)",
                params![profile, kind, stored],
                |r| r.get(0),
            )
            .map_err(db_error)?;
        let poster = v["poster"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| engine_v3::art::poster_url(&stored));
        db.execute("INSERT INTO favorites(profile_id,id,type,name,poster,added_at_millis) VALUES(?1,?2,?3,?4,?5,?6) ON CONFLICT(profile_id,type,id) DO UPDATE SET name=excluded.name,poster=excluded.poster",params![profile,stored,kind,name,poster,util::now_millis()]).map_err(db_error)?;
        let added = (!existed).then(|| viptv_engine::identity::MediaIdentity {
            id: stored,
            kind,
            ids: Vec::new(),
            episode: None,
            edition: None,
        });
        Ok((axum::Json(json!({"ok":true})), added))
    })
    .await?;
    if let Some(identity) = added {
        crate::addon::tracking::enqueue_library_event(
            &tracking_app,
            profile,
            &identity,
            "libraryAdd",
            &[],
        );
    }
    Ok(response)
}
pub(crate) async fn delete_favorite(
    State(a): State<App>,
    Path((profile, kind, id)): Path<(i64, String, String)>,
) -> ApiResult {
    let id = engine_v3::anime_show::canonical_id(&a, &kind, &id)
        .await
        .unwrap_or(id);
    let tracking_app = a.clone();
    let (response, removed) = blocking(move || {
        let db = a.db.lock().unwrap();
        a.require_profile(&db, profile)?;
        let count = db
            .execute(
                "DELETE FROM favorites WHERE profile_id=?1 AND type=?2 AND id=?3",
                params![profile, kind, id],
            )
            .map_err(db_error)?;
        let removed = (count > 0).then(|| viptv_engine::identity::MediaIdentity {
            id,
            kind,
            ids: Vec::new(),
            episode: None,
            edition: None,
        });
        Ok((axum::Json(json!({"ok":true})), removed))
    })
    .await?;
    if let Some(identity) = removed {
        crate::addon::tracking::enqueue_library_event(
            &tracking_app,
            profile,
            &identity,
            "libraryRemove",
            &[],
        );
    }
    Ok(response)
}

pub(crate) async fn progress(State(a): State<App>, Path(id): Path<i64>) -> ApiResult {
    blocking(move || {
    let db = a.db.lock().unwrap();
    a.require_profile(&db, id)?;
    let mut q=db.prepare("SELECT id,type,name,poster,position,duration,updated_at,context FROM progress WHERE profile_id=?1 ORDER BY updated_at DESC,rowid DESC LIMIT 500").map_err(db_error)?;
    let r=q.query_map([id],|r| {
        let mut item = json!({"id":r.get::<_,String>(0)?,"type":r.get::<_,String>(1)?,"name":r.get::<_,String>(2)?,"poster":r.get::<_,Option<String>>(3)?,"position":r.get::<_,f64>(4)?,"duration":r.get::<_,f64>(5)?,"updated_at":r.get::<_,i64>(6)?});
        if let Ok(raw) = serde_json::from_str::<Value>(&r.get::<_,String>(7)?) {
            library::add_watch_fields(&mut item,&raw);
            if let Ok(context) = matching_context(&raw) { item.as_object_mut().unwrap().extend(context.as_object().unwrap().clone()); }
        }
        Ok(item)
    }).map_err(db_error)?.collect::<Result<Vec<_>,_>>().map_err(db_error)?;
    Ok(axum::Json(json!(r)))
    }).await
}

pub(crate) async fn continue_watching_authenticated(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    path: Path<i64>,
) -> ApiResult {
    let axum::Json(page) = continuation::page(
        State(app),
        Extension(lease),
        path,
        Query(continuation::Page::default()),
    )
    .await?;
    Ok(axum::Json(page["items"].clone()))
}
pub(crate) async fn save_progress(
    State(a): State<App>,
    Path(profile): Path<i64>,
    axum::Json(v): axum::Json<Value>,
) -> ApiResult {
    let tracking_app=a.clone();
    let tracking_value=v.clone();
    let v=match engine_v3::anime_show::canonical_progress(&a,&v).await{Some(value)=>value,None=>v};
    crate::gateway::diagnostics::record_key("shared",v["type"].as_str().unwrap_or_default(),v["id"].as_str().unwrap_or_default());
    let played=engine_v3::history::record(&v);
    let saved=played.clone();
    let recorded=blocking(move || {
    let id = text(&v, "id", 512)?;
    let kind = media_type(&v)?;
    let name = text(&v, "name", 512)?;
    let mut p = v["position"].as_f64().ok_or("Invalid position")?;
    let mut d = v["duration"].as_f64().ok_or("Invalid duration")?;
    let ended = v["ended"] == true;
    if p < 0.0 || d < 0.0 || p > 1e9 || d > 1e9 {
        return Err("Invalid playback position".into());
    }
    let title = continuation::title_id(&v);
    let mut poster = v["poster"].as_str().map(str::to_owned);
    let mut context = engine_v3::history::context(&v)?;
    engine_v3::art::fill_progress(&title, &mut poster, &mut context);
    let mut db = a.db.lock().unwrap();
    a.require_profile(&db, profile)?;
    kids::require_item(&db, &a.identity(), kind, id)?;
    let position = (p * 1000.0).round() as u64;
    let duration = (d * 1000.0).round() as u64;
    if engine_v3::stand_in::possible(duration) {
        let item = engine_v3::stand_in::Title {
            kind,
            id,
            parent: Some(title.as_str()),
            season: v["season"].as_u64().and_then(|season| u32::try_from(season).ok()),
            runtime_minutes: engine_v3::stand_in::cached_runtime(&a, kind, id),
        };
        let saved = engine_v3::stand_in::saved_length(&db, profile, kind, id)?;
        if let Some(clip) = engine_v3::stand_in::detect(&db, profile, &item, saved, duration)? {
            crate::gateway::diagnostics::stand_in("progress_write", duration, &clip);
            return Ok(false);
        }
    }
    let reported = v["updated_at_millis"].as_u64().unwrap_or(0);
    let at = engine_v3::scoped_library::event_time(reported);
    if engine_v3::rewatch::corrected_since(&db, profile, kind, id, at)?
        || (!ended && engine_v3::rewatch::short_open(&db, profile, Some("shared"), kind, id, position, duration)?)
    {
        return Ok(false);
    }
    if ended || duration == 0 {
        let stored = engine_v3::scoped_library::saved_length_db(&db, profile, kind, id)?;
        let (position, duration) = engine_v3::rewatch::known_length(position, duration, stored, ended);
        (p, d) = (position as f64 / 1000.0, duration as f64 / 1000.0);
        if ended && duration == 0 {
            context["watched_override"] = json!(true);
        }
    }
    let tx=db.transaction().map_err(db_error)?;
    let completed = library::watched(&json!({"position":p,"duration":d}),&context);
    let updated = match engine_v3::scoped_library::late_time(reported) {
        None => library::activity_time(&tx,profile)?,
        Some(at) => match engine_v3::scoped_library::settle_progress_db(&tx,profile,kind,id,at,completed.then(|| (p.max(d) * 1000.0).round() as u64))? {
            Some(updated) => updated,
            None => {
                tx.commit().map_err(db_error)?;
                return Ok(true);
            }
        },
    };
    let removal = match &saved {
        Some(record) => engine_v3::continuation::replay::Removal::read(
            &tx,
            &a,
            profile,
            (engine_v3::scoped_library::queue_key(record, &title), record.parent_identity.as_ref().unwrap_or(&record.identity)),
            engine_v3::scoped_library::last_save_db(&tx, profile, kind, id)?.as_ref(),
            engine_v3::continuation::replay::Save {
                observed_at: engine_v3::scoped_library::observed_time(reported),
                position_millis: (p * 1000.0).round() as u64,
                completed,
            },
        )?,
        None => engine_v3::continuation::replay::Removal::Absent,
    };
    if matches!(removal, engine_v3::continuation::replay::Removal::Untouched) {
        return Ok(true);
    }
    engine_v3::library_stats::observe(&tx,profile,kind,id,completed)?;
    tx.execute("INSERT INTO progress(profile_id,id,type,name,poster,position,duration,updated_at,context,title_id) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10) ON CONFLICT(profile_id,type,id) DO UPDATE SET name=excluded.name,poster=excluded.poster,position=excluded.position,duration=excluded.duration,updated_at=excluded.updated_at,context=json_patch(json_remove(progress.context,'$.watched_override','$.stremio_import_watched','$.stremio_completion_only','$.stremio_watch_date_unknown'),excluded.context),title_id=CASE WHEN json_extract(excluded.context,'$.series_id') IS NULL AND json_extract(progress.context,'$.series_id') IS NOT NULL THEN json_extract(progress.context,'$.series_id') ELSE excluded.title_id END",params![profile,id,kind,name,poster,p,d,updated,context.to_string(),title]).map_err(db_error)?;
    removal.settle(&tx, &a, profile, updated.max(0) as u64 * 1000)?;
    tx.commit().map_err(db_error)?;
    Ok(true)
    }).await?;
    if recorded {
        if let Some(played)=played {
            engine_v3::continuation::releases::schedule_played(&tracking_app,&tracking_app.request_lease(),profile,played);
        }
        crate::simkl::schedule_progress(tracking_app,profile,tracking_value,false).await;
    }
    Ok(axum::Json(json!({"ok":true})))
}
