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
pub(crate) mod public_gate;
pub(crate) mod redirect;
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

pub(crate) enum VerifiedImdb {
    Mapped(String),
    Unmappable,
    Unavailable,
}

fn valid_imdb(value: &Value) -> Option<String> {
    let raw = value.as_str()?;
    (raw.len() <= 16
        && raw
            .strip_prefix("tt")
            .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())))
    .then(|| raw.to_owned())
}

fn document_imdb(document: &Value) -> Option<String> {
    for value in [
        &document["ids"]["imdb"],
        &document["ids"]["imdb_id"],
        &document["imdb"],
        &document["cross_ids"]["imdb"],
    ] {
        if let Some(imdb) = valid_imdb(value) {
            return Some(imdb);
        }
    }
    None
}

fn document_simkl_id(document: &Value) -> Option<u64> {
    json_id(document).or_else(|| {
        document["simkl"]
            .as_u64()
            .or_else(|| document["simkl_id"].as_u64())
            .filter(|id| *id > 0)
    })
}

pub(crate) async fn verified_imdb_id(
    db: &Arc<Mutex<Connection>>,
    service: &Service,
    category: &str,
    id: u64,
) -> VerifiedImdb {
    if !service.public_configured() || id == 0 {
        return VerifiedImdb::Unavailable;
    }
    let paths: Vec<String> = match category {
        "movie" => vec![
            format!("/movies/{id}?extended=full"),
            format!("/anime/{id}?extended=full"),
        ],
        "tv" => vec![format!("/tv/{id}?extended=full")],
        "anime" => vec![format!("/anime/{id}?extended=full")],
        _ => return VerifiedImdb::Unavailable,
    };
    let mut saw_valid_document = false;
    let mut saw_invalid_document = false;
    for path in paths {
        let Ok(result) = tokio::time::timeout(
            Duration::from_secs(3),
            service.public_document(&path),
        )
        .await
        else {
            continue;
        };
        let Ok(document) = result else {
            continue;
        };
        if document_simkl_id(&document) != Some(id) {
            saw_invalid_document = true;
            continue;
        }
        saw_valid_document = true;
        if let Some(imdb) = document_imdb(&document) {
            return VerifiedImdb::Mapped(imdb);
        }
    }
    let value = id.to_string();
    if let Ok(target) = service
        .redirect_target(db, "simkl", &value, redirect::RedirectPurpose::General)
        .await
    {
        if target.id == id {
            if let Some(path) = redirect::detail_path(&target.kind, id) {
                if let Ok(Ok(document)) = tokio::time::timeout(
                    Duration::from_secs(3),
                    service.public_document(&path),
                )
                .await
                {
                    if document_simkl_id(&document) == Some(id) {
                        saw_valid_document = true;
                        if let Some(imdb) = document_imdb(&document) {
                            return VerifiedImdb::Mapped(imdb);
                        }
                    } else if document_simkl_id(&document).is_some() {
                        saw_invalid_document = true;
                        redirect::invalidate(db, "simkl", &value);
                        service.forget_document(&path).await;
                    }
                }
            }
        } else {
            redirect::invalidate(db, "simkl", &value);
        }
    }
    if saw_invalid_document {
        VerifiedImdb::Unmappable
    } else if saw_valid_document {
        VerifiedImdb::Unmappable
    } else {
        VerifiedImdb::Unavailable
    }
}

fn unavailable() -> ApiError {
    ApiError(
        StatusCode::SERVICE_UNAVAILABLE,
        "Simkl is not configured on this server".into(),
    )
}

pub(crate) fn authorization_required(error: &ApiError) -> bool {
    error.1 == "Simkl authorization is required" || public_gate::refusal_reason(error).is_some()
}

pub(crate) async fn public_document(app: &App, path: &str) -> Result<Arc<Value>, ApiError> {
    tokio::time::timeout(Duration::from_secs(4), app.simkl.public_document(path))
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
