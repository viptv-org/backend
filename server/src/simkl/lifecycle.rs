use super::*;
use tracking::Target;
use viptv_engine::identity::MediaIdentity;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Playback {
    attempt_id: String,
    sequence: u64,
    identity: MediaIdentity,
    parent_identity: Option<MediaIdentity>,
    event: String,
    position_millis: u64,
    duration_millis: u64,
    #[serde(default)]
    ended: bool,
}

pub(super) fn identity_value(
    identity: &MediaIdentity,
    parent: Option<&MediaIdentity>,
) -> Result<Value, ApiError> {
    if identity.id.is_empty()
        || identity.id.len() > 512
        || identity.id.chars().any(char::is_control)
        || !matches!(identity.kind.as_str(), "movie" | "series" | "live")
    {
        return Err("Invalid media identity".into());
    }
    if (identity.id.starts_with("simkl:tv:") || identity.id.starts_with("simkl:anime:"))
        && identity.id.split(':').count() == 5
        && identity.episode.is_none()
    {
        return Err("A typed Simkl episode identity is required".into());
    }
    let mut value = json!({"id":identity.id,"type":identity.kind});
    if let Some(episode) = &identity.episode {
        if identity.kind != "series" || episode.order != "aired" {
            return Err("An exact aired episode is required".into());
        }
        let parent = parent
            .filter(|p| p.kind == "series" && p.episode.is_none())
            .ok_or("A parent title identity is required")?;
        value["series_id"] = json!(parent.id);
        value["season"] = json!(episode.season_number());
        value["episode"] = json!(episode.episode);
    } else if parent.is_some() {
        return Err("Unexpected parent title identity".into());
    }
    Ok(value)
}

fn admit_and_enqueue_player(
    app: &App,
    lease: &ResourceLease,
    profile: i64,
    q: &Playback,
) -> Result<(), ApiError> {
    {
        let db = app
            .db
            .lock()
            .map_err(|_| ApiError::from("Database unavailable"))?;
        app.require_profile(&db, profile)?;
        let _fence = app.simkl.tracking.events.admit(
            &db,
            lease,
            profile,
            &q.attempt_id,
            &q.identity.id,
            q.sequence,
            &q.event,
        )?;
    }
    crate::addon::tracking::enqueue_player_event(
        app,
        profile,
        &q.identity,
        q.parent_identity.as_ref(),
        &q.attempt_id,
        &q.event,
        q.position_millis,
        q.duration_millis,
    );
    Ok(())
}

fn stand_in(app: &App, lease: &ResourceLease, profile: i64, q: &Playback) -> Result<bool, ApiError> {
    use crate::engine_v3::stand_in::{cached_runtime, detect, possible, saved_length, Title};
    if !possible(q.duration_millis) {
        return Ok(false);
    }
    let runtime = cached_runtime(app, &q.identity.kind, &q.identity.id);
    let title = Title::new(&q.identity, q.parent_identity.as_ref(), runtime);
    let db = app
        .db
        .lock()
        .map_err(|_| ApiError::from("Database unavailable"))?;
    let saved = saved_length(&db, profile, title.kind, title.id)?;
    let Some(clip) = detect(&db, profile, &title, saved, q.duration_millis)? else {
        return Ok(false);
    };
    crate::gateway::diagnostics::stand_in("playback_event", q.duration_millis, &clip);
    admit_unreported(app, &db, lease, profile, q);
    Ok(true)
}

async fn short_open(app: &App, lease: &ResourceLease, profile: i64, q: &Playback) -> Result<bool, ApiError> {
    use crate::engine_v3::{anime_show::canonical_progress, rewatch};
    if q.ended || rewatch::begun(q.position_millis, q.duration_millis) {
        return Ok(false);
    }
    let Ok(value) = identity_value(&q.identity, q.parent_identity.as_ref()) else {
        return Ok(false);
    };
    let canonical = canonical_progress(app, &value).await.unwrap_or(value);
    let db = app
        .db
        .lock()
        .map_err(|_| ApiError::from("Database unavailable"))?;
    let mut ids = vec![q.identity.id.as_str()];
    ids.extend(canonical["id"].as_str().filter(|id| *id != q.identity.id));
    for id in ids {
        if rewatch::short_open(&db, profile, None, &q.identity.kind, id, q.position_millis, q.duration_millis)? {
            admit_unreported(app, &db, lease, profile, q);
            return Ok(true);
        }
    }
    Ok(false)
}

// Later events of an attempt are refused unless its first one was admitted.
fn admit_unreported(app: &App, db: &Connection, lease: &ResourceLease, profile: i64, q: &Playback) {
    let _ = app.simkl.tracking.events.admit(
        db, lease, profile, &q.attempt_id, &q.identity.id, q.sequence, &q.event,
    );
}

pub(crate) async fn playback(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(profile): Path<i64>,
    axum::Json(q): axum::Json<Playback>,
) -> ApiResult {
    if !matches!(q.event.as_str(), "start" | "pause" | "stop")
        || q.position_millis > 1_000_000_000_000
        || q.duration_millis > 1_000_000_000_000
        || (q.ended && q.event != "stop")
    {
        return Err("Invalid Simkl playback event".into());
    }
    let app = app.with_lease(lease.clone());
    {
        let db = app
            .db
            .lock()
            .map_err(|_| ApiError::from("Database unavailable"))?;
        app.require_profile(&db, profile)?;
    }
    let unreported = if stand_in(&app, &lease, profile, &q)? {
        Some("stand_in_clip")
    } else if short_open(&app, &lease, profile, &q).await? {
        Some("finished_title")
    } else {
        None
    };
    if let Some(reason) = unreported {
        return Ok(axum::Json(
            json!({"state":"ignored","provider_id":"simkl","reason":reason}),
        ));
    }
    let credential = match store::credential(&app, profile, Capability::Tracking) {
        Ok(credential) => credential,
        Err(error) => {
            let reason = match error.1.as_str() {
                "Simkl is not configured on this server" => "tracking_unconfigured",
                "Link Simkl for this profile" => "tracking_unlinked",
                "Simkl capability is disabled for this profile" => "tracking_disabled",
                _ => return Err(error),
            };
            if crate::addon::tracking::has_eligible_player(
                &app,
                profile,
                &q.identity,
                q.parent_identity.as_ref(),
            ) {
                let _ = identity_value(&q.identity, q.parent_identity.as_ref())?;
                admit_and_enqueue_player(&app, &lease, profile, &q)?;
            }
            return Ok(axum::Json(
                json!({"state":"ignored","provider_id":"simkl","reason":reason}),
            ));
        }
    };
    if q.duration_millis == 0 && (q.event != "start" || q.position_millis != 0 || q.ended) {
        return Ok(axum::Json(
            json!({"state":"unavailable","provider_id":"simkl","reason":"runtime_unavailable"}),
        ));
    }
    let value = identity_value(&q.identity, q.parent_identity.as_ref())?;
    let target = match tracking::target(&app, &value).await {
        Some(target) => target,
        None => {
            if !q.identity.id.starts_with("simkl:")
                && crate::addon::tracking::has_eligible_player(
                    &app,
                    profile,
                    &q.identity,
                    q.parent_identity.as_ref(),
                )
            {
                admit_and_enqueue_player(&app, &lease, profile, &q)?;
            }
            return Ok(axum::Json(
                json!({"state":"unavailable","provider_id":"simkl","reason":"metadata_mapping_unavailable"}),
            ))
        }
    };
    let complete = q.ended || viptv_engine::playback::reached_completion(q.position_millis, q.duration_millis);
    let action = if q.event == "stop" && !complete {
        "pause"
    } else {
        q.event.as_str()
    };
    let key = format!("lifecycle:{profile}:{}:{action}", q.identity.id);
    let Some(_reservation) = automatic::reserve(app.simkl.clone(), key) else {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "Simkl tracking is busy".into(),
        ));
    };
    let fence = {
        let db = app
            .db
            .lock()
            .map_err(|_| ApiError::from("Database unavailable"))?;
        app.require_profile(&db, profile)?;
        app.simkl.tracking.events.admit(
            &db,
            &lease,
            profile,
            &q.attempt_id,
            &q.identity.id,
            q.sequence,
            &q.event,
        )?
    };
    crate::addon::tracking::enqueue_player_event(
        &app,
        profile,
        &q.identity,
        q.parent_identity.as_ref(),
        &q.attempt_id,
        &q.event,
        q.position_millis,
        q.duration_millis,
    );
    let result = tokio::time::timeout(Duration::from_secs(30), async {
        let _permit = app
            .simkl
            .tracking
            .workers
            .acquire()
            .await
            .map_err(|_| unavailable())?;
        let gate = app.simkl.tracking.profile_gate(profile)?;
        let _serial = gate.lock().await;
        let verified=tracking::verify(&app, profile, &target, &credential).await?;
        if action=="stop" && completion::confirmed(&app,profile,&q.identity.id,credential.revision.ok_or_else(unavailable)?)? {
            app.simkl.tracking.events.validate(&fence)?;
            store::validate(&app,profile,&credential)?;
            return Ok(axum::Json(json!({"state":"recorded","provider_id":"simkl","action":null,"completed":true,"deduplicated":true})));
        }
        let progress = if q.ended {
            100.0
        } else if q.duration_millis == 0 {
            0.0
        } else {
            (q.position_millis as f64 / q.duration_millis as f64 * 100.0).min(100.0)
        };
        let mapped = match &target {
            Target::Show(path) => Some(path.clone()),
            Target::Simkl(t) if t.category == "anime" && t.episode.is_some() => {
                tracking::path_a(&app, t.id, t.season, t.episode).await
            }
            Target::Simkl(_) | Target::Imdb(_) => None,
        };
        let anime_number = match (&target, &mapped) {
            (Target::Simkl(t), None) if t.category == "anime" && t.episode.is_some() => {
                let verified = verified.as_ref().ok_or("Simkl episode could not be verified")?;
                Some(tracking::anime_number(&app, profile, t, &credential, verified).await?)
            }
            _ => None,
        };
        let mut body = json!({"progress":progress});
        if let Some(mapped) = &mapped {
            body["show"]=json!({"ids":mapped.ids});
            body["episode"]=json!({"season":mapped.season,"number":mapped.episode});
        } else if let Target::Imdb(t) = &target {
            if t.movie {
                body["movie"] = json!({"ids":{"imdb":t.title}});
            } else {
                body["show"] = json!({"ids":{"imdb":t.title}});
                if let Some((season, number)) = t.season {
                    body["episode"] = json!({"season":season,"number":number});
                }
            }
        } else if let Target::Simkl(t) = &target {
            if t.category == "movie" {
                body["movie"] = json!({"ids":{"simkl":t.id}});
            } else if t.category == "anime" {
                body["anime"]=json!({"ids":{"simkl":t.id}});
                if let Some(number)=anime_number {body["episode"]=json!({"season":1,"number":number});}
            } else {
                body["show"] = json!({"ids":{"simkl":t.id}});
                body["episode"] = json!({"season":t.season,"number":t.episode});
            }
        }
        let token = tokens::access(&app,profile,&credential).await?.ok_or_else(unavailable)?;
        let result = app
            .simkl
            .request_checked(
                &format!("/scrobble/{action}"),
                Some(token.as_str()),
                Some(body),
                || {
                    app.simkl.tracking.events.validate(&fence)?;
                    store::validate(&app, profile, &credential)
                },
            )
            .await?;
        app.simkl.tracking.events.validate(&fence)?;
        store::validate(&app, profile, &credential)?;
        let correct_identity=if let Some(mapped)=&mapped {
            mapped.ids.as_object().is_some_and(|ids| ids.iter().all(|(key,value)| result["show"]["ids"][key]==*value))
                && (result["episode"]["season"].as_u64()==Some(u64::from(mapped.season))&&result["episode"]["number"].as_u64()==Some(u64::from(mapped.episode))
                    || result["episode"]["tvdb_season"].as_u64()==Some(u64::from(mapped.season))&&result["episode"]["tvdb_number"].as_u64()==Some(u64::from(mapped.episode)))
        } else if let Target::Imdb(t) = &target {
            let media_key = if t.movie { "movie" } else { "show" };
            result[media_key]["ids"]["imdb"].as_str() == Some(t.title.as_str())
                && (if t.movie { true } else { t.season.is_none_or(|(season, number)| {
                    result["episode"]["season"].as_u64()==Some(u64::from(season))
                        && result["episode"]["number"].as_u64()==Some(u64::from(number))
                })})
        } else if let Target::Simkl(t) = &target {
            let media_key=if t.category=="movie" {"movie"}else if t.category=="anime"{"anime"} else {"show"};
            crate::simkl::json_id(&result[media_key])==Some(t.id)
                && (if t.category=="anime" {if let Some(number)=anime_number{result["episode"]["season"].as_u64()==Some(1)&&result["episode"]["number"].as_u64()==Some(u64::from(number))}else{result["episode"].is_null()}}else{t.category=="movie" || (result["episode"]["season"].as_u64()==t.season.map(u64::from)
                    && result["episode"]["number"].as_u64()==t.episode.map(u64::from))})
        } else {
            false
        };
        if !correct_identity {return Err(ApiError(StatusCode::BAD_GATEWAY,"Simkl returned a different playback item".into()));}
        let expected = if action == "stop" { "scrobble" } else { action };
        if result["action"].as_str() != Some(expected) {
            return Err(ApiError(
                StatusCode::BAD_GATEWAY,
                "Simkl did not confirm the playback event".into(),
            ));
        }
        if action=="stop" {
            completion::confirm(&app,profile,&q.identity.id,credential.revision.ok_or_else(unavailable)?)?;
        }
        Ok(axum::Json(
            json!({"state":"recorded","provider_id":"simkl","action":action,"completed":action=="stop"}),
        ))
    })
    .await
    .map_err(|_| {
        ApiError(
            StatusCode::GATEWAY_TIMEOUT,
            "Simkl tracking timed out".into(),
        )
    })
    .and_then(|result| result);
    match result {
        Err(error) if error.1 == "Simkl authorization is required" => Ok(axum::Json(
            json!({"state":"unavailable","provider_id":"simkl","reason":"tracking_authorization_required"}),
        )),
        result => result,
    }
}
