use super::super::scoped_library::{self, Key};
use super::*;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Visibility {
    identity: MediaIdentity,
    parent_identity: Option<MediaIdentity>,
    hidden: bool,
    metadata_origin: Option<viptv_engine::origin::MetadataOrigin>,
    card: Option<Card>,
}
fn unavailable() -> ApiError {
    ApiError(
        StatusCode::NOT_FOUND,
        "Continuation item is unavailable".into(),
    )
}

pub(crate) async fn update(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(profile): Path<i64>,
    axum::Json(mut input): axum::Json<Visibility>,
) -> ApiResult {
    crate::simkl::key::identity(&mut input.identity);
    if let Some(parent) = input.parent_identity.as_mut() {
        crate::simkl::key::identity(parent);
    }
    if let Some(card) = input.card.as_mut() {
        crate::simkl::key::card(card);
    }
    validate(&input.identity, input.parent_identity.as_ref())?;
    let app = app.with_lease(lease.clone());
    let mut db = app
        .db
        .lock()
        .map_err(|_| ApiError::from("Database unavailable"))?;
    app.require_profile(&db, profile)?;
    lease.validate(&db)?;
    let configuration_revision = configuration_revision(&db, profile)?;
    let tx = db.transaction().map_err(db_error)?;
    let (mut identity, mut keys) = titles(&tx, &app, &lease, profile, &input)?;
    for key in scoped_library::queued_seasons_db(&tx, profile, &identity)? {
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    crate::simkl::key::identity(&mut identity);
    set_db(&tx, profile, &keys, input.hidden)?;
    let revision =
        configuration_revision.saturating_add(super::super::history::revision(&tx, profile)?);
    tx.commit().map_err(db_error)?;
    Ok(axum::Json(
        serde_json::to_value(QueueVisibilityReceipt {
            scope: super::super::scope(&lease, profile, configuration_revision),
            revision,
            identity,
            hidden: input.hidden,
        })
        .map_err(|_| ApiError::from("Visibility unavailable"))?,
    ))
}

pub(super) fn set_db(db: &Connection, profile: i64, keys: &[Key], hidden: bool) -> Result<(), ApiError> {
    for key in keys {
        match (key.0.as_str(), hidden) {
            ("legacy" | "shared", true) => crate::continuation::hide(db, profile, &key.1, &key.2),
            ("legacy" | "shared", false) => crate::continuation::show(db, profile, &key.1, &key.2),
            _ => scoped_library::set_hidden_db(db, profile, key, hidden),
        }
        .map_err(db_error)?;
    }
    Ok(())
}

fn titles(
    db: &Connection,
    app: &App,
    lease: &ResourceLease,
    profile: i64,
    input: &Visibility,
) -> Result<(MediaIdentity, Vec<Key>), ApiError> {
    if input.metadata_origin.is_some() || input.card.is_some() {
        let card = input
            .card
            .as_ref()
            .ok_or("Stored continuation card is required")?;
        let origin = input
            .metadata_origin
            .as_ref()
            .ok_or("Metadata origin is required")?;
        if card.metadata_origin.as_ref() != Some(origin)
            || card.identity != input.identity
            || card.parent_identity != input.parent_identity
        {
            return Err("Continuation selector does not match the stored title".into());
        }
        if let Some((key, identity)) = scoped_library::queued_card_db(db, app, profile, card)? {
            let mut keys = vec![key];
            keys.extend(
                scoped_library::shared_title(&identity.kind, &identity.id)
                    .filter(|title| keys[0].0 == "shared" && *title != keys[0]),
            );
            return Ok((identity, keys));
        }
        if scoped_library::raw_key(card)?.0 != "shared" && !scoped_library::anime_season_episode(card) {
            return Err(unavailable());
        }
    }
    let title = crate::continuation::title_id(&json!({
        "id": input.identity.id,
        "type": input.identity.kind,
        "series_id": input.parent_identity.as_ref().map(|parent| &parent.id),
    }));
    let played = scoped_library::queued_identity_db(
        db,
        app,
        profile,
        &input.identity.kind,
        &title,
        input.hidden,
    )?;
    let allowed = kids::require_item(
        db,
        &lease.principal,
        &input.identity.kind,
        &input.identity.id,
    );
    let saved = match allowed {
        Ok(()) => progress_title(db, profile, input, &title)?,
        Err(error) if played.is_none() => return Err(error),
        Err(_) => None,
    };
    let mut keys = Vec::new();
    let mut identity = None;
    if let Some(saved) = saved {
        kids::require_item(db, &lease.principal, &saved.kind, &saved.id)?;
        keys.push(Key("legacy".into(), saved.kind.clone(), saved.id.clone()));
        identity = Some(saved);
    }
    if let Some((key, played)) = played {
        keys.push(key);
        identity.get_or_insert(played);
    }
    Ok((identity.ok_or_else(unavailable)?, keys))
}

fn progress_title(
    db: &Connection,
    profile: i64,
    input: &Visibility,
    title: &str,
) -> Result<Option<MediaIdentity>, ApiError> {
    let kind = &input.identity.kind;
    let stored = |id: &str, whole: bool| {
        db.query_row("SELECT title_id,context FROM progress WHERE profile_id=?1 AND type=?2 AND (id=?3 OR (?4=1 AND title_id=?3)) ORDER BY (id=?3) DESC,updated_at DESC,rowid DESC LIMIT 1",params![profile,kind,id,whole],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).optional().map_err(db_error)
    };
    let mut found = None;
    for id in crate::simkl::key::aliases(kind, &input.identity.id) {
        found = stored(&id, input.identity.episode.is_none())?;
        if found.is_some() {
            break;
        }
    }
    let (id, parent) = if let Some((title, raw)) = found {
        let parent = stored_parent(&raw);
        if input.parent_identity.as_ref().is_some_and(|p| {
            p.id != title
                || parent
                    .as_ref()
                    .is_some_and(|known| known.id != p.id || known.kind != p.kind)
        }) {
            return Err("Continuation parent does not match saved history".into());
        }
        let id = if title.is_empty() { input.identity.id.clone() } else { title };
        (id, parent)
    } else if let Some((series, prepared)) = prepared(db, profile, &input.identity)? {
        if input
            .parent_identity
            .as_ref()
            .is_some_and(|p| p.id != series)
        {
            return Err("Continuation parent does not match prepared target".into());
        }
        let parent = serde_json::from_value::<MediaIdentity>(
            prepared["item"]["engine_parent_identity"].clone(),
        )
        .ok();
        (series, parent)
    } else if let Some((_, raw)) = stored(title, true)? {
        (title.to_owned(), stored_parent(&raw))
    } else {
        return Ok(None);
    };
    let mut identity = parent.unwrap_or_else(|| MediaIdentity {
        id: id.clone(),
        kind: kind.clone(),
        ids: vec![],
        episode: None,
        edition: None,
    });
    identity.id = id;
    crate::simkl::key::identity(&mut identity);
    Ok(Some(identity))
}

fn stored_parent(context: &str) -> Option<MediaIdentity> {
    let context: Value = serde_json::from_str(context).ok()?;
    serde_json::from_value(context["engine_parent_identity"].clone()).ok()
}

fn prepared(
    db: &Connection,
    profile: i64,
    identity: &MediaIdentity,
) -> Result<Option<(String, Value)>, ApiError> {
    let mut query=db.prepare("SELECT series_id,result FROM continuation_cache WHERE profile_id=?1 AND updated_at>?2 ORDER BY updated_at DESC LIMIT 200").map_err(db_error)?;
    let rows = query
        .query_map(params![profile, util::now() - 3600], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .map_err(db_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(db_error)?;
    Ok(rows.into_iter().find_map(|(series, raw)| {
        let value = serde_json::from_str::<Value>(&raw).ok()?;
        (value["status"] == "next"
            && value["item"]["id"].as_str() == Some(&identity.id)
            && value["item"]["type"].as_str() == Some(&identity.kind))
        .then_some((series, value))
    }))
}
