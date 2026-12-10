use super::*;
use viptv_engine::presentation::Card;

pub(super) fn allowed(app: &App, mut cards: Vec<Card>) -> Result<Vec<Card>, ApiError> {
    let db = app
        .db
        .lock()
        .map_err(|_| ApiError::from("Database unavailable"))?;
    app.require_media(&db)?;
    for card in &mut cards {
        card.metadata_origin = Some(viptv_engine::origin::MetadataOrigin {
            provider_id: "simkl".into(),
            connection_id: None,
            incarnation: None,
        });
    }
    if !kids::restricted(&db, &app.identity())? {
        return Ok(cards);
    }
    // Metadata acquired by this new adapter is not an approved kids-policy observation.
    // The existing policy remains authoritative, including after an in-flight profile change.
    Ok(cards
        .into_iter()
        .filter(|card| {
            kids::require_item(&db, &app.identity(), &card.identity.kind, &card.identity.id).is_ok()
        })
        .collect())
}

pub(super) async fn title(
    app: &App,
    profile: i64,
    credential: &store::Credential,
    category: &str,
    id: u64,
) -> Result<Card, ApiError> {
    Ok(title_in(app, profile, credential, category, id).await?.0)
}

pub(super) async fn title_in(
    app: &App,
    profile: i64,
    credential: &store::Credential,
    category: &str,
    id: u64,
) -> Result<(Card, &'static str), ApiError> {
    let category = crate::simkl::key::category(category);
    projection::category(category.as_ref())
        .ok_or_else(|| ApiError::from("Invalid Simkl category"))?;
    let category = match category.as_ref() {
        "movie" => "movie",
        "tv" => "tv",
        _ => "anime",
    };
    if id == 0 {
        return Err("Invalid Simkl title".into());
    }
    let path = |category: &str| {
        format!(
            "/{}/{id}?extended=full",
            if category == "movie" {
                "movies"
            } else {
                category
            }
        )
    };
    let (value, served) = match cache::metadata(app, profile, credential, &path(category)).await {
        Ok(value) => (value, category),
        Err(primary) if category == "movie" => {
            match cache::metadata(app, profile, credential, &path("anime")).await {
                Ok(value) => (value, "anime"),
                Err(_) => return Err(primary),
            }
        }
        Err(other) => return Err(other),
    };
    if json_id(&value) != Some(id) {
        return Err(ApiError(
            StatusCode::BAD_GATEWAY,
            "Simkl returned a different title".into(),
        ));
    }
    let card = projection::card(&value, served)
        .map_err(|_| ApiError(StatusCode::BAD_GATEWAY, "Simkl title was invalid".into()))?;
    if category == "movie" && card.identity.kind != "movie" {
        return Err(ApiError(
            StatusCode::BAD_GATEWAY,
            "Simkl title was invalid".into(),
        ));
    }
    store::validate(app, profile, credential)?;
    Ok((card, served))
}

pub(super) async fn episodes(
    app: &App,
    profile: i64,
    credential: &store::Credential,
    id: u64,
    parent: &Card,
) -> Result<Vec<Card>, ApiError> {
    let category = if parent.identity.id.starts_with("simkl:anime:") {
        "anime"
    } else {
        "tv"
    };
    let value = cache::metadata(
        app,
        profile,
        credential,
        &format!("/{category}/episodes/{id}"),
    )
    .await?;
    projection::episodes(&value, parent).map_err(|_| {
        ApiError(
            StatusCode::BAD_GATEWAY,
            "Simkl episode identity was invalid".into(),
        )
    })
}
