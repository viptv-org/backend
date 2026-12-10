use crate::*;
use viptv_engine::{capabilities::Capability, profile::IntegrationConnection};
mod anime_episode;
mod automatic;
mod cache;
mod client;
mod completion;
pub(crate) mod enrichment;
mod event_fence;
mod history;
pub(crate) mod imports;
pub(crate) mod key;
mod lifecycle;
mod metadata;
mod oauth;
pub(crate) mod projection;
mod store;
#[cfg(test)]
mod tests;
mod tokens;
mod tracking;
pub(crate) mod watchlists;

pub(crate) use automatic::schedule_progress;
pub(crate) use client::Service;
pub(crate) use history::progress;
pub(crate) use lifecycle::playback;
pub(crate) use oauth::{authorize, callback, disconnect, status};
pub(crate) use store::{connections, init, retain_unlinked_capabilities};
pub(crate) use tracking::watched;

pub(crate) fn capabilities() -> Vec<Capability> {
    vec![Capability::Tracking, Capability::Authorization]
}

pub(crate) fn json_id(value: &Value) -> Option<u64> {
    let primary = value["ids"]["simkl"].as_u64();
    let alternate = value["ids"]["simkl_id"].as_u64();
    if primary.zip(alternate).is_some_and(|(a, b)| a != b) {
        return None;
    }
    primary.or(alternate).filter(|id| *id > 0)
}

fn unavailable() -> ApiError {
    ApiError(
        StatusCode::SERVICE_UNAVAILABLE,
        "Simkl is not configured on this server".into(),
    )
}

pub(crate) async fn public_document(app: &App, path: &str) -> Result<Arc<Value>, ApiError> {
    tokio::time::timeout(
        Duration::from_secs(4),
        app.simkl.metadata_document(path, || Ok(())),
    )
    .await
    .map_err(|_| ApiError(StatusCode::GATEWAY_TIMEOUT, "Simkl timed out".into()))?
}

fn require_edit(app: &App, lease: &ResourceLease, profile: i64) -> Result<(), ApiError> {
    let db = app
        .db
        .lock()
        .map_err(|_| ApiError::from("Database unavailable"))?;
    app.require_profile(&db, profile)?;
    kids::require_parent(&db, &lease.principal)
}
