use super::*;
use viptv_engine::preferences::{DeviceCapability, RankingContext, SeriesMemory, RememberedSource};
use viptv_engine::stremio::SourceCandidate;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Rank {
    ids: Vec<String>,
    #[serde(default)]
    quality_height: Option<u32>,
    #[serde(default)]
    device_max_height: Option<u32>,
    #[serde(default)]
    device: Option<DeviceCapability>,
    #[serde(default)]
    series_memory: Option<SeriesMemory>,
    #[serde(default)]
    remembered_source: Option<RememberedSource>,
    #[serde(default)]
    cross_title_source: Option<RememberedSource>,
    #[serde(default)]
    provider_affinity: Option<String>,
    #[serde(default)]
    original_language: Option<String>,
}
pub(crate) async fn rank(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(profile): Path<i64>,
    axum::Json(input): axum::Json<Rank>,
) -> ApiResult {
    if input.ids.len() > crate::app_state::MAX_SOURCES_PER_JOB
        || input.ids.iter().any(|id| id.is_empty() || id.len() > 128)
    {
        return Err("Invalid source selection".into());
    }
    let device = input.device.unwrap_or_else(|| DeviceCapability {
        max_height: input.device_max_height,
        ..Default::default()
    });
    let requested_language = input.original_language.as_deref();
    let original_language = requested_language.and_then(super::title_language::normalised);
    if original_language.is_none()
        && requested_language.is_some_and(|value| !viptv_engine::preferences::language_tag(value))
    {
        return Err("Invalid source selection".into());
    }
    let mut ranking_context = RankingContext {
        original_language,
        device,
        series_memory: input.series_memory,
        provider_affinity: input.provider_affinity,
        ..Default::default()
    };
    if ranking_context.validate().is_err() {
        return Err("Invalid source selection".into());
    }
    if input.remembered_source.as_ref().is_some_and(|memory| memory.validate().is_err())
        || input.cross_title_source.as_ref().is_some_and(|memory| memory.validate().is_err()) {
        return Err("Invalid source selection".into());
    }
    let app = app.with_lease(lease.clone());
    let preferences =
        super::preferences::get(State(app.clone()), Extension(lease.clone()), Path(profile))
            .await?
            .0;
    let preferences: viptv_engine::preferences::PreferencesSnapshot =
        serde_json::from_value(preferences)
            .map_err(|_| ApiError::from("Preferences unavailable"))?;
    let (configuration, connections) = configuration::read(&app, &lease, profile)?;
    let eligible = viptv_engine::registry::Registry::builtin()
        .connections_for(
            &configuration,
            &connections,
            viptv_engine::capabilities::Capability::Sources,
        )
        .map_err(|_| ApiError::from("Source configuration unavailable"))?;
    let allowed: std::collections::HashSet<_> = eligible.iter().map(|c| c.id.as_str()).collect();
    for id in &input.ids {
        app.check_resource(&app.identity(), "stream", id)?;
    }
    let wanted: std::collections::HashSet<_> = input.ids.iter().map(String::as_str).collect();
    let mut cards = std::collections::HashMap::new();
    {
        let jobs = app.jobs.lock().unwrap();
        for job in jobs.values() {
            let state = job.state.lock().unwrap();
            for event in &state.events {
                for card in event["streams"].as_array().into_iter().flatten() {
                    if let Some(id) = card["id"].as_str().filter(|id| wanted.contains(*id)) {
                        cards.insert(id.to_string(), card.clone());
                    }
                }
            }
        }
    }
    let db = app
        .db
        .lock()
        .map_err(|_| ApiError::from("Database unavailable"))?;
    app.require_profile(&db, profile)?;
    lease.validate(&db)?;
    let gateway_enabled = lease
        .principal
        .account_id()
        .and_then(|account| crate::gateway::registry::list(&db, account).ok())
        .is_some_and(|gateways| gateways.iter().any(|gateway| gateway.enabled));
    ranking_context.gateway_available = Some(gateway_enabled);
    let grants = app.streams.lock().unwrap();
    let mut candidates = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut titles = std::collections::HashSet::new();
    for id in input.ids {
        if !seen.insert(id.clone()) {
            continue;
        }
        let grant = grants.get(&id).ok_or_else(auth::forbidden)?;
        if grant.created.elapsed() >= crate::app_state::STREAM_GRANT_WINDOW
            || crate::sources::source_configuration(&db, &grant.producer)? != grant.configuration
        {
            return Err(auth::forbidden());
        }
        if grant.producer.starts_with("addon:")
            || grant.producer.starts_with("vsources:")
            || grant.producer.starts_with("m3u:")
        {
            if !allowed.contains(grant.producer.as_str()) {
                return Err(auth::forbidden());
            }
        } else if let Some(provider) = grant.provider_id {
            app.providers.require_owner(&db, provider)?;
        } else {
            return Err(auth::forbidden());
        }
        if let Some(media) = &grant.media_id {
            kids::require_item(&db, &lease.principal, &grant.kind, media)?;
        }
        if ranking_context.runtime_seconds.is_none() {
            if let Some(minutes) = grant
                .metadata_proof
                .as_ref()
                .and_then(|proof| proof.card.metadata.as_ref())
                .and_then(|meta| meta.runtime_minutes)
                .filter(|minutes| *minutes > 0 && *minutes <= 1440)
            {
                ranking_context.runtime_seconds = Some(minutes * 60);
            }
        }
        if ranking_context.original_language.is_none()
            && titles.insert((
                grant.kind.clone(),
                grant.media_id.clone(),
                grant.metadata_proof.is_some(),
            ))
        {
            ranking_context.original_language = super::title_language::known(
                &app,
                &grant.kind,
                grant.media_id.as_deref(),
                grant.metadata_proof.as_ref(),
            );
        }
        let card = cards.get(&id).ok_or_else(auth::forbidden)?;
        let mut candidate = candidate_from_card(id, &grant.producer, card);
        candidate.clean_https = Some(
            grant.url.starts_with("https://")
                && grant.headers.is_empty()
                && !grant.requires_torrent_gateway,
        );
        candidates.push(candidate);
    }
    drop(grants);
    drop(db);
    let ranking =
        viptv_engine::preferences::rank_sources(&mut candidates, &preferences.preferences, &ranking_context);
    let automatic_source_ids = viptv_engine::preferences::automatic_source_ids(&candidates, &ranking_context.device);
    let reuse = viptv_engine::preferences::reusable_source_context(&candidates,
        input.remembered_source.as_ref(), input.cross_title_source.as_ref(),
        &preferences.preferences, &ranking_context).map_err(|_| ApiError::from("Invalid source selection"))?;
    configuration::validate_revision(&app, profile, configuration.scope.revision)?;
    let ranked: Vec<_> = candidates
        .into_iter()
        .filter_map(|candidate| {
            let mut card = cards.remove(&candidate.id)?;
            if let Ok(Some(language))=viptv_engine::preferences::reuse_audio_language(&candidate,input.remembered_source.as_ref().or(input.cross_title_source.as_ref()),&preferences.preferences) {card["reuse_audio_language"]=json!(language);}
            let addon_label = eligible
                .iter()
                .find(|connection| connection.id == candidate.provider_id)
                .map(|connection| connection.name.clone());
            card["view"] = display(&candidate, addon_label.as_deref(), &ranking_context.device);
            Some(card)
        })
        .collect();
    let mut heights = std::collections::BTreeMap::<u32, usize>::new();
    for card in &ranked {
        if let Some(height) = viptv_engine::stremio::source_quality_height(&crate::sources::metadata_evidence(card["source"].as_str().unwrap_or(""), card)) {
            *heights.entry(height).or_default() += 1;
        }
    }
    let filters=heights.into_iter().rev().map(|(height,count)|json!({"height":height,"label":if height==2160{"4K".into()}else{format!("{height}p")},"count":count})).collect::<Vec<_>>();
    let best_match_ids = ranking.best_match_ids;
    let best_match_id = ranking.best_match_id;
    let best_match_fully_matches = ranking.best_match_fully_matches;
    let total = ranked.len();
    let selection_note = if preferences.preferences.source_selection
        == viptv_engine::preferences::SourceSelection::Best
    {
        "Play starts the best match. Change how it’s chosen in Settings › Playback."
    } else {
        "Choose a source to start playback. Change your default in Settings › Playback."
    };
    let streams = ranked
        .into_iter()
        .filter(|card| {
            input.quality_height.is_none_or(|height| {
                viptv_engine::stremio::source_quality_height(&crate::sources::metadata_evidence(card["source"].as_str().unwrap_or(""), card)) == Some(height)
            })
        })
        .collect::<Vec<_>>();
    Ok(axum::Json(
        json!({"streams":streams,"best_match_id":best_match_id,"best_match_ids":best_match_ids,"best_match_fully_matches":best_match_fully_matches,"quality_filters":filters,"total":total,"selection_note":selection_note,
            "source_reuse_supported":true,"source_reuse_ready":reuse.ready,"source_reuse_ids":reuse.ids,"source_reuse_preferred":reuse.preferred,"source_reuse_fully_matches":reuse.fully_matches,"automatic_source_ids":automatic_source_ids}),
    ))
}

fn display(candidate: &SourceCandidate, addon: Option<&str>, device: &DeviceCapability) -> Value {
    let presentation = candidate.presentation.as_ref();
    let quality = presentation.and_then(|p| p.quality.clone()).or_else(|| {
        candidate.quality_height.map(|height| {
            if height == 2160 {
                "4K".into()
            } else {
                format!("{height}p")
            }
        })
    });
    let format = candidate
        .dynamic_range
        .iter()
        .map(|value| match value.as_str() {
            "dv" => "Dolby Vision",
            "hdr10_plus" => "HDR10+",
            "hdr10" => "HDR10",
            "hdr" => "HDR",
            "hlg" => "HLG",
            _ => "",
        })
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    let audio_label = presentation
        .and_then(|p| p.audio_codecs.first().cloned())
        .or_else(|| {
            candidate.audio_codecs.first().map(|codec| match codec.as_str() {
                "eac3" => "EAC3".into(),
                "ac3" => "AC3".into(),
                "aac" => "AAC".into(),
                "opus" => "Opus".into(),
                "flac" => "FLAC".into(),
                "mp3" => "MP3".into(),
                "dts" => "DTS".into(),
                "truehd" => "TrueHD".into(),
                other => other.to_ascii_uppercase(),
            })
        });
    let container_label = candidate
        .container
        .as_deref()
        .or_else(|| presentation.and_then(|p| p.container.as_deref()))
        .map(|c| c.to_ascii_uppercase());
    let predicted_tier = viptv_engine::preferences::predicted_delivery_tier(candidate, device);
    let warnings = viptv_engine::preferences::candidate_warnings(candidate, device);
    json!({
        "title": candidate.label,
        "body": candidate.detail,
        "quality_label": quality,
        "format_label": format,
        "addon_label": addon,
        "provider_label": presentation.and_then(|p| p.provider_name.as_deref()),
        "predicted_tier": predicted_tier,
        "audio_label": audio_label,
        "container_label": container_label,
        "debrid_cached": candidate.debrid_cached,
        "warnings": warnings,
    })
}

pub(super) fn candidate_from_card(id: String, producer: &str, card: &Value) -> SourceCandidate {
        let evidence = crate::sources::metadata_evidence(producer, card);
        let mut candidate = SourceCandidate {
            presentation: viptv_engine::stremio::SourcePresentation::from_stream(&evidence),
            id,
            provider_id: producer.to_owned(),
            label: card["name"].as_str().unwrap_or("Stream").into(),
            detail: viptv_engine::stremio::source_detail(card),
            quality_height: viptv_engine::stremio::source_quality_height(&evidence),
            audio_languages: card["audio_languages"]
                .as_array()
                .map(|languages| {
                    languages
                        .iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default(),
            subbed: card["subbed"].as_bool().unwrap_or(false),
            subtitle_languages: card["subtitle_languages"].as_array().map(|languages| {
                languages.iter().filter_map(|value| value.as_str().map(str::to_owned)).collect()
            }).unwrap_or_default(),
            delivery: card["delivery"]
                .as_str()
                .filter(|delivery| viptv_engine::stremio::DELIVERIES.contains(delivery))
                .map(str::to_owned),
            ..Default::default()
        }
        .with_release_facts(viptv_engine::stremio::source_release_facts(&evidence));
        candidate.binge_group = card["source_binge_group"].as_str().map(str::to_owned);
    candidate
}
