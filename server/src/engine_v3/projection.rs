use crate::*;
use viptv_engine::{identity::EpisodeCoordinates, presentation::Card, stremio};

pub(super) const CARD_PAGE: usize = 24;

pub(super) fn card(item: &Value, provider: &str) -> Option<Card> {
    if !item.is_object() {
        return None;
    }
    let mut normalized = item.clone();
    if normalized["type"].is_null() {
        normalized["type"] = json!("movie");
    }
    if normalized["background"].is_null() {
        normalized["background"] = normalized["thumbnail"].clone();
    }
    if normalized["releaseInfo"].is_null() {
        normalized["releaseInfo"] = normalized["episodeTitle"].clone();
    }
    // Truncating provider identifiers would silently identify another title.
    let mut card = stremio::cards(&json!({"metas":[normalized]}).to_string(), provider)
        .ok()?
        .into_iter()
        .next()?;
    if card.identity.kind == "series" {
        if let (Some(season), Some(episode)) = (item["season"].as_u64(), item["episode"].as_u64()) {
            card.identity.episode = Some(EpisodeCoordinates {
                order: "aired".into(),
                season: Some(u32::try_from(season).ok()?),
                episode: u32::try_from(episode).ok()?,
            });
        }
    }
    if provider == "library" {
        card.progress = item["position"]
            .as_f64()
            .zip(item["duration"].as_f64())
            .filter(|(p, d)| p.is_finite() && d.is_finite() && *d > 0.)
            .map(|(p, d)| (p / d).clamp(0., 1.));
    }
    Some(card)
}

pub(super) fn cards(app: &App, items: Vec<Value>, provider: &str) -> Result<Vec<Card>, ApiError> {
    Ok(indexed_cards(app, &items, provider)?
        .into_iter()
        .map(|(_, card)| card)
        .collect())
}

pub(super) fn indexed_cards(
    app: &App,
    items: &[Value],
    provider: &str,
) -> Result<Vec<(usize, Card)>, ApiError> {
    let db = app
        .db
        .lock()
        .map_err(|_| ApiError::from("Database unavailable"))?;
    app.require_media(&db)?;
    let origin = super::origins::for_provider_db(
        &db,
        app.identity().account_id().ok_or_else(auth::forbidden)?,
        provider,
    )?;
    let restricted = kids::restricted(&db, &app.identity())?;
    if !restricted {
        let mut cards = Vec::new();
        for (index, item) in items.iter().take(CARD_PAGE).enumerate() {
            let Some(mut projected) = card(item, provider) else {
                continue;
            };
            projected.metadata_origin = origin.clone();
            cards.push((index, projected));
        }
        return Ok(cards);
    }
    enum Slot {
        Stored(Card),
        Pending(Value),
    }
    let mut slots = Vec::new();
    for (index, item) in items.iter().take(CARD_PAGE).enumerate() {
        let Some(mut projected) = card(item, provider) else {
            continue;
        };
        projected.metadata_origin = origin.clone();
        if origin.is_none()
            && projected.identity.id.starts_with("simkl:")
            && (provider == "stremio" || provider.starts_with("addon:"))
        {
            continue;
        }
        if let Some(origin) = &origin {
            if let Ok(stored) = kids::scoped::lookup_db(
                &db,
                &app.identity(),
                origin,
                &projected.identity.kind,
                &projected.identity.id,
                Some(&projected),
            ) {
                slots.push((index, Slot::Stored(stored)));
                continue;
            }
            if !kids::titles::canonical(
                &origin.provider_id,
                &projected.identity.kind,
                &projected.identity.id,
            ) {
                continue;
            }
        }
        slots.push((index, Slot::Pending(item.clone())));
    }
    let pending: Vec<Value> = slots
        .iter()
        .filter_map(|(_, slot)| match slot {
            Slot::Pending(item) => Some(item.clone()),
            Slot::Stored(_) => None,
        })
        .collect();
    let mut safe = kids::filter_items(&db, &app.identity(), pending)?
        .into_iter()
        .peekable();
    let mut cards = Vec::new();
    for (index, slot) in slots {
        match slot {
            Slot::Stored(stored) => cards.push((index, stored)),
            Slot::Pending(item) => {
                let Some(item) =
                    safe.next_if(|safe| safe["type"] == item["type"] && safe["id"] == item["id"])
                else {
                    continue;
                };
                if let Some(mut projected) = card(&item, provider) {
                    projected.metadata_origin = origin.clone();
                    cards.push((index, projected));
                }
            }
        }
    }
    Ok(cards)
}

pub(super) fn allowed_cards(app: &App, cards: Vec<Card>) -> Result<Vec<Card>, ApiError> {
    let db = app
        .db
        .lock()
        .map_err(|_| ApiError::from("Database unavailable"))?;
    app.require_media(&db)?;
    let restricted = kids::restricted(&db, &app.identity())?;
    let mut safe = Vec::new();
    for card in cards {
        if !restricted {
            safe.push(card);
            continue;
        }
        if card.metadata_origin.as_ref().is_none_or(|origin| origin.provider_id == "simkl")
            && card.identity.id.starts_with("simkl:")
            && (card.provider_id == "stremio" || card.provider_id.starts_with("addon:"))
        {
            continue;
        }
        if let Some(origin) = &card.metadata_origin {
            if let Ok(stored) = kids::scoped::lookup_db(
                &db,
                &app.identity(),
                origin,
                &card.identity.kind,
                &card.identity.id,
                Some(&card),
            ) {
                safe.push(stored);
                continue;
            }
            if !kids::titles::canonical(&origin.provider_id, &card.identity.kind, &card.identity.id)
            {
                continue;
            }
        }
        if kids::require_item(&db, &app.identity(), &card.identity.kind, &card.identity.id).is_ok()
        {
            safe.push(card);
        }
    }
    Ok(safe)
}
