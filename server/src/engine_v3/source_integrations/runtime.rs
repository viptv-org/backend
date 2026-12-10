use super::*;
use std::sync::Arc;
use viptv_engine::presentation::{Card, DetailSnapshot};
#[path = "runtime_projection.rs"]
mod projection;
pub(crate) type Ready = (String, Value, VsourcesConfiguration, [u8; 32], u64);
pub(crate) async fn start(app: &App, value: &Value) -> (Vec<Ready>, Option<String>) {
    let lease = app.request_lease();
    let auth::Principal::Account {
        profile_id: Some(profile),
        ..
    } = lease.principal
    else {
        return (vec![], None);
    };
    let Ok((configuration, connections)) = configuration::read(app, &lease, profile) else {
        return (vec![], None);
    };
    let Ok(allowed) = viptv_engine::registry::Registry::builtin().connections_for(
        &configuration,
        &connections,
        Capability::Sources,
    ) else {
        return (vec![], None);
    };
    let Some(connection) = allowed.iter().find(|c| c.plugin_id == "vsources") else {
        return (vec![], None);
    };
    let source = connection.id.clone();
    let revision = configuration.scope.revision;
    match ready(app, &lease, profile, &source) {
        Ok((config, proof)) => (vec![(source, value.clone(), config, proof, revision)], None),
        Err(Some(stage)) => {
            tracing::warn!(source = %source, stage, "VIPTV Sources could not run");
            (vec![], Some(source))
        }
        Err(None) => (vec![], None),
    }
}
fn ready(
    app: &App,
    lease: &ResourceLease,
    profile: i64,
    source: &str,
) -> Result<(VsourcesConfiguration, [u8; 32]), Option<&'static str>> {
    let id = source
        .strip_prefix("vsources:")
        .and_then(|id| id.parse::<i64>().ok())
        .ok_or(Some("connection_id"))?;
    let vault = app.secret_vault.as_ref().ok_or(Some("vault_unavailable"))?;
    let db = app.db.lock().map_err(|_| Some("database_unavailable"))?;
    lease.validate(&db).map_err(|_| None)?;
    let envelope = db
        .query_row(
            "SELECT secret FROM engine_source_integrations WHERE id=?1 AND account_id=?2 AND profile_id=?3 AND enabled=1",
            params![id, lease.principal.account_id(), profile],
            |r| r.get::<_, String>(0),
        )
        .map_err(|_| Some("integration_missing"))?;
    let secret = vault
        .open(
            lease.principal.account_id().ok_or(None)?,
            "vsources",
            &format!("{profile}:{id}"),
            &envelope,
        )
        .map_err(|_| Some("vault_open_failed"))?;
    let config = serde_json::from_slice::<VsourcesConfiguration>(secret.expose())
        .map_err(|_| Some("configuration_invalid"))?;
    let proof = crate::sources::source_configuration(&db, source)
        .ok()
        .flatten()
        .ok_or(Some("configuration_proof_missing"))?;
    Ok((config, proof))
}
pub(crate) async fn canonical_card(
    app: &App,
    value: &Value,
    lease: &ResourceLease,
    revision: u64,
    verified: Option<&crate::engine_v3::origins::MetadataProof>,
) -> Option<Card> {
    if let Some(proof) = verified {
        // Admission to this discovery already verified the title. Recheck its
        // authority locally instead of fetching metadata/recommendations again.
        let auth::Principal::Account { profile_id: Some(profile), .. } = lease.principal else { return None; };
        configuration::validate_revision(app, profile, revision).ok()?;
        {
            let db = app.db.lock().ok()?;
            proof.validate(&db, lease).ok()?;
        }
        let expected: Card = serde_json::from_value(value["card"].clone()).ok()?;
        crate::engine_v3::origins::check_expected(Some(&expected), &proof.card).ok()?;
        return Some(proof.card.clone());
    }
    if value.get("metadata_origin").is_some() {
        let expected:Card=serde_json::from_value(value["card"].clone()).ok()?;
        return crate::engine_v3::origins::verified_card(app,&expected).await.ok();
    }
    let Some(kind) = value["type"]
        .as_str()
        .filter(|k| matches!(*k, "movie" | "series"))
    else {
        return None;
    };
    let Some(request_id) = value["id"].as_str() else {
        return None;
    };
    let hint: Option<Card> = serde_json::from_value(value["card"].clone()).ok();
    let title_id = if kind == "series" {
        hint.as_ref()
            .and_then(|c| c.parent_identity.as_ref())
            .map(|p| p.id.as_str())
            .or_else(|| value["series_id"].as_str())
            .unwrap_or(request_id)
    } else {
        request_id
    };
    let explicit = crate::engine_v3::search::source_origin(app, value).ok()?;
    let origin = if let Some((_, _, origin)) = &explicit {
        origin.clone()
    } else {
        {
            let auth::Principal::Account {
                profile_id: Some(profile),
                ..
            } = lease.principal
            else {
                return None;
            };
            configuration::read(app, lease, profile)
                .ok()?
                .0
                .browsing_plugin
        }
    };
    crate::kids::consumers::require(
        app,
        kind,
        request_id,
        if origin == "simkl" {
            "simkl"
        } else {
            "stremio"
        },
        explicit.is_some(),
    )
    .ok()?;
    let addon_revision = app.addons.revision().ok()?;
    let cached = app
        .verified_cards
        .lock()
        .ok()?
        .get(&(
            lease.principal.key(),
            revision,
            origin,
            kind.to_string(),
            request_id.to_string(),
            addon_revision,
        ))
        .cloned();
    if let Some(card) = cached {
        return Some(card);
    }
    let metadata = async {
        for offset in (0..2400).step_by(128) {
            let page = crate::engine_v3::catalog::DetailPage {
                offset,
                limit: Some(128),
                metadata_origin: None,
                card: None,
                provider_id: explicit.as_ref().map(|(provider, _, _)| provider.clone()),
                addon_id: explicit.as_ref().and_then(|(_, addon, _)| *addon),
            };
            let axum::Json(detail) = crate::engine_v3::catalog::detail(
                State(app.clone()),
                Extension(lease.clone()),
                Path((kind.into(), title_id.into())),
                Query(page),
            )
            .await
            .ok()?;
            let detail: DetailSnapshot = serde_json::from_value(detail).ok()?;
            if kind == "movie" && detail.item.identity.id == request_id {
                return Some(detail.item);
            }
            if let Some(card) = detail
                .episodes
                .into_iter()
                .find(|card| card.identity.id == request_id)
            {
                return Some(card);
            }
            if detail.next_cursor.is_none() {
                return None;
            }
        }
        None
    };
    let Ok(Some(card)) = tokio::time::timeout(Duration::from_secs(10), metadata).await else {
        return None;
    };
    if viptv_engine::vsources_runtime::media_ref(&card.identity, card.parent_identity.as_ref(), &[])
        .is_err()
    {
        return None;
    }

    Some(card)
}
pub(crate) fn sdk_metadata(app: &App, card: &viptv_engine::presentation::Card, media: &viptv_engine::vsources_runtime::SdkMediaRef, revision: u64) -> Option<viptv_engine::vsources_runtime::SdkResolvedMedia> {
    let parent = if let Some(identity) = &card.parent_identity {
        let addon_revision = app.addons.revision().ok()?;
        let key = (app.request_lease().principal.key(), revision, card.provider_id.clone(), identity.kind.clone(), identity.id.clone(), addon_revision);
        app.verified_cards.lock().ok()?.get(&key).filter(|parent|parent.metadata_origin==card.metadata_origin).cloned()?
    } else { card.clone() };
    viptv_engine::vsources_runtime::sdk_metadata(&parent, media)
}

pub(crate) fn authorization(app: &App, job: &Arc<Job>, source: &str, proof: [u8;32], revision: u64) -> Arc<dyn Fn() -> bool + Send + Sync> {
        let id = source
            .strip_prefix("vsources:")
            .and_then(|id| id.parse::<i64>().ok())
            .unwrap_or(0);
        let auth_app = app.clone();
        let auth_source = source.to_owned();
        let lease = app.request_lease();
        let auth::Principal::Account {
            profile_id: Some(profile),
            ..
        } = lease.principal
        else {
            return Arc::new(|| false);
        };
        let auth_job = job.clone();
        let metadata_revision = app.addons.revision().ok();
        Arc::new(move || {
            if auth_job
                .cancelled
                .load(std::sync::atomic::Ordering::Acquire)
                || configuration::validate_revision(&auth_app, profile, revision).is_err()
                || metadata_revision.as_ref().is_none_or(|expected| {
                    auth_app.addons.revision().as_ref().ok() != Some(expected)
                })
            {
                return false;
            }
            let db = auth_app.db.lock().unwrap();
            lease.validate(&db).is_ok()
                && available_db(&db, &lease, id)
                && crate::sources::source_configuration(&db, &auth_source)
                    .is_ok_and(|current| current == Some(proof))
        })
}
pub(crate) fn spawn(
    app: App,
    job: Arc<Job>,
    source: String,
    value: Value,
    config: VsourcesConfiguration,
    proof: [u8; 32],
    revision: u64,
    excluded: Vec<String>,
) {
    tokio::spawn(async move {
        let authorize = authorization(&app, &job, &source, proof, revision);
        let Some(card) = canonical_card(&app, &value, &app.request_lease(), revision, job.metadata_proof.as_ref()).await else {
            tracing::warn!(source = %source, "VIPTV Sources could not resolve the title");
            crate::handlers_media::emit(&app, &job, &source, Err("vsources_title_unresolved".into()));
            return;
        };
        let media = viptv_engine::vsources_runtime::media_ref(
            &card.identity,
            card.parent_identity.as_ref(),
            &[],
        );
        let result = if let Ok(media) = media {
            viptv_engine::vsources_runtime::resolve_progressive_excluding(config,media,excluded,authorize.clone(),app.cloudflare.clone(),|streams|{
            publish_batch(&app, &job, &source, proof, &authorize, streams);

        }).await
        } else {
            Err(viptv_engine::Error::Unresolved)
        };
        match &result {
            Ok(()) | Err(viptv_engine::Error::Forbidden) => {}
            Err(error) => tracing::warn!(source = %source, error = ?error, "VIPTV Sources discovery failed"),
        }
        crate::handlers_media::emit(
            &app,
            &job,
            &source,
            result
                .map(|_| vec![])
                .map_err(|error| match error {
                    viptv_engine::Error::Unresolved => "vsources_title_unresolved".into(),
                    _ => "vsources_unavailable".into(),
                }),
        );
    });
}

fn transport_key<'a>(url: &str, audio_index: Option<u32>, headers: impl IntoIterator<Item = (&'a String, &'a String)>) -> (String, Option<u32>, Vec<(String, String)>) {
    let mut headers = headers.into_iter().map(|(key, value)| (key.to_ascii_lowercase(), value.clone())).collect::<Vec<_>>();
    headers.sort_unstable();
    (url.to_owned(), audio_index, headers)
}

pub(crate) fn publish_batch(app: &App, job: &Arc<Job>, source: &str, proof: [u8;32], authorize: &Arc<dyn Fn() -> bool + Send + Sync>, streams: Vec<viptv_engine::vsources_runtime::SdkStream>) {
    if !authorize() { return; }
    let mut ttls = std::collections::HashMap::new();
    for stream in &streams {
        let key = transport_key(stream.url.as_str(), stream.meta.audio_selection.as_ref().map(|audio| audio.audio_index), &stream.meta.request_headers);
        ttls.entry(key).and_modify(|ttl: &mut std::time::Duration| *ttl = (*ttl).min(stream.ttl)).or_insert(stream.ttl);
    }
    let limit = job.reserve_sources(streams.len());
    let raw = streams.iter().take(limit).map(projection::sdk_source).collect::<Vec<_>>();
    let (cards, error) = app.register_with_configuration(source, raw, &job.kind, Some(proof));
    if !authorize() { return; }
    let mut entries = app.streams.lock().unwrap();
    for card in &cards {
        if let Some(entry) = card["id"].as_str().and_then(|id| entries.get_mut(id)) {
            entry.profile_revision = job.configuration_revision;
            entry.metadata_proof = job.metadata_proof.clone();
            entry.exact_vod = job.exact_vod.clone();
            entry.media_id = job.media_id.clone();
            let key = transport_key(&entry.url, entry.required_audio_index, &entry.headers);
            if let Some(ttl) = ttls.get(&key) { entry.expire_upstream_after(*ttl); }
        }
    }
    drop(entries);
    let mut state = job.state.lock().unwrap();
    let seq = state.events.len() + 1;
    state.events.push(json!({"seq":seq,"source":source,"streams":cards,"error_code":error.map(|_|"source_format_unsupported")}));
    drop(state);
    job.notify.notify_waiters();
}
