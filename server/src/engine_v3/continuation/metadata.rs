use super::*;

pub(super) async fn series_document(
    app: &App,
    lease: &ResourceLease,
    profile: i64,
    request: &NextEpisodeRequest,
    fresh: bool,
    timeout: Duration,
) -> Result<(Card, Vec<EpisodeAvailability>), ApiError> {
    let show = request
        .parent_identity
        .as_ref()
        .ok_or_else(|| ApiError::from("An explicit parent identity is required"))?;
    let deadline = tokio::time::Instant::now() + timeout;
    let found = async {
        match document(app, lease, profile, request, None, None, fresh).await {
            Err(error) => season_document(app, lease, profile, request, show, fresh).await.ok_or(error),
            found => found,
        }
    };
    tokio::time::timeout_at(deadline, found)
        .await
        .map_err(|_| ApiError::from("Metadata unavailable"))?
}

/// Only a season's page answers for another id: the one of its show.
pub(super) fn answers(parent: &Card, asked: &MediaIdentity) -> bool {
    use crate::engine_v3::anime_show::anime_season;
    parent.identity.id == asked.id || anime_season(&parent.identity.id) && !anime_season(&asked.id)
}

/// The cards stay the season's; only the asked episode keeps the id it was asked with.
async fn season_document(
    app: &App,
    lease: &ResourceLease,
    profile: i64,
    request: &NextEpisodeRequest,
    show: &MediaIdentity,
    fresh: bool,
) -> Option<(Card, Vec<EpisodeAvailability>)> {
    use crate::engine_v3::anime_show::{anime_season, seasons_of};
    if show.kind != "series" || request.identity.episode.is_none() || anime_season(&show.id) {
        return None;
    }
    for id in seasons_of(app, &show.id).ok()? {
        let explicit = id.starts_with("simkl:").then(|| ("simkl".to_owned(), None, "simkl".to_owned()));
        let season = MediaIdentity {
            id,
            kind: "series".into(),
            ids: Vec::new(),
            episode: None,
            edition: None,
        };
        let input = NextEpisodeRequest {
            identity: request.identity.clone(),
            parent_identity: Some(season),
        };
        let Ok((parent, mut episodes)) = document(app, lease, profile, &input, explicit.as_ref(), None, fresh).await else {
            continue;
        };
        let asked = episodes.iter_mut().find(|entry| entry.card.identity.episode == request.identity.episode);
        if let Some(asked) = asked {
            asked.card.identity.id = request.identity.id.clone();
            return Some((parent, episodes));
        }
    }
    None
}

pub(super) async fn document(
    app: &App,
    lease: &ResourceLease,
    profile: i64,
    request: &NextEpisodeRequest,
    explicit: Option<&(String, Option<i64>, String)>,
    metadata_origin: Option<&viptv_engine::origin::MetadataOrigin>,
    fresh: bool,
) -> Result<(Card, Vec<EpisodeAvailability>), ApiError> {
    let parent = request
        .parent_identity
        .as_ref()
        .ok_or_else(|| ApiError::from("An explicit parent identity is required"))?;
    if parent.id.starts_with("iptv:")
        || metadata_origin.is_some_and(|origin| origin.provider_id == "iptv")
    {
        return super::super::iptv_catalog::continuation_document(
            app,
            lease,
            profile,
            &parent.id,
            metadata_origin,
        )
        .await;
    }
    let (host, origin, revision) = if let Some((provider, addon, _)) = explicit {
        super::super::search::metadata_scope(app.clone(), lease, profile, provider, *addon)?
    } else {
        let (host, revision) = configuration::apply(
            app.clone(),
            lease,
            profile,
            viptv_engine::capabilities::Capability::Metadata,
        )?;
        (host, "stremio".to_owned(), revision)
    };
    let query_kind = if parent.kind.is_empty() {
        "series"
    } else {
        parent.kind.as_str()
    };
    let anime_season = crate::engine_v3::anime_show::anime_season(&parent.id);
    if fresh {
        let _ = host.addons.forget_meta(query_kind, &parent.id).await;
        if let Some(show) = parent.ids.iter().find(|id| anime_season && id.namespace == "imdb") {
            let _ = host.addons.forget_meta("series", &show.value).await;
        }
    }
    let (raw, issuer, resolved_kind) = match host.addons.meta_with_origin(query_kind, &parent.id).await {
        Ok((raw, issuer)) => (raw, issuer, query_kind),
        Err(_) if query_kind != "series" => {
            let (raw, issuer) = host.addons.meta_with_origin("series", &parent.id).await?;
            (raw, issuer, "series")
        }
        Err(error) => return Err(error.into()),
    };
    configuration::validate_revision(app, profile, revision)?;
    let origin = if origin == "stremio" {
        format!("addon:{issuer}")
    } else {
        origin
    };
    let meta = if raw["meta"].is_object() {
        &raw["meta"]
    } else {
        &raw
    };
    if meta["id"].as_str() != Some(&parent.id) {
        return Err("Metadata returned a different parent".into());
    }
    let shown = if anime_season {
        super::super::anime_show::tvdb_document(app, lease, profile, meta).await
    } else {
        None
    };
    let served = meta;
    let meta = shown.as_ref().unwrap_or(served);
    let mut detail = viptv_engine::stremio::detail_page(
        &json!({"meta":meta}).to_string(),
        &origin,
        resolved_kind,
        &parent.id,
        0,
        1,
    )
    .map_err(|_| ApiError::from("Parent metadata unavailable"))?;
    if shown.is_some() {
        super::super::provider_identity::merge(&mut detail.item.identity, served);
    }
    let mut cards = viptv_engine::stremio::episode_cards(meta, &origin, &detail.item)
        .map_err(|_| ApiError::from("Episode metadata unavailable"))?;
    let scope = match metadata_origin {
        Some(origin) => Some(origin.clone()),
        None => {
            let db = app
                .db
                .lock()
                .map_err(|_| ApiError::from("Database unavailable"))?;
            let served = super::super::origins::for_provider_db(
                &db,
                lease.principal.account_id().ok_or_else(auth::forbidden)?,
                &origin,
            )?;
            drop(db);
            served
        }
    };
    if let Some(scope) = &scope {
        detail.item.metadata_origin = Some(scope.clone());
        for card in &mut cards {
            card.metadata_origin = Some(scope.clone());
        }
    }
    if metadata_origin.is_some() {
        let mut db = app
            .db
            .lock()
            .map_err(|_| ApiError::from("Database unavailable"))?;
        let tx = db.transaction().map_err(db_error)?;
        lease.validate(&tx)?;
        if !fresh || kids::restricted(&tx, &lease.principal)? {
            kids::scoped::observe_document(
                &tx,
                lease.principal.account_id().ok_or_else(auth::forbidden)?,
                &detail.item,
                &cards,
                meta,
            )?;
        }
        let allowed = kids::scoped::require_card_db(&tx, &lease.principal, &detail.item);
        tx.commit().map_err(db_error)?;
        allowed?;
    }
    let rows = meta["videos"]
        .as_array()
        .ok_or_else(|| ApiError::from("Episode document unavailable"))?;
    let mut identities = std::collections::HashMap::new();
    for row in rows {
        if let Some(id) = row["id"].as_str() {
            let coordinates = (row["season"].clone(), row["episode"].clone());
            if identities
                .insert(id, coordinates.clone())
                .is_some_and(|previous| previous != coordinates)
            {
                return Err("Episode metadata is ambiguous".into());
            }
        }
    }
    let by_id = rows
        .iter()
        .filter_map(|row| Some((row["id"].as_str()?, row)))
        .collect::<std::collections::HashMap<_, _>>();
    let entries = cards
        .into_iter()
        .filter_map(|card| {
            let row = by_id.get(card.identity.id.as_str())?;
            let released_at_millis = clock(&row["released"]).or_else(|| clock(&row["date"]));
            let released_at_date = super::release_date(&row["released"])
                .or_else(|| super::release_date(&row["date"]));
            let mut card = card;
            card.released_at_date = released_at_date.clone();
            Some(EpisodeAvailability {
                card,
                released_at_millis,
                released_at_date,
                aired: row["aired"].as_bool(),
            })
        })
        .collect();
    Ok((detail.item, entries))
}
