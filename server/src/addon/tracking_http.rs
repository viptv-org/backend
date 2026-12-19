use super::*;
use crate::{
    account_api::{self, Error},
    App, ResourceLease,
};
use axum::{
    extract::{
        rejection::JsonRejection,
        Path, State,
    },
    Extension, Json,
};
use serde::Deserialize;

fn storage(_: rusqlite::Error) -> Error {
    Error::Code("addon_storage_unavailable")
}

fn addon_error(raw: &str) -> Error {
    Error::Code(crate::service_errors::addon(raw).unwrap_or("addon_unavailable"))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ConsentUpdate {
    #[serde(default, alias = "granted", alias = "allow_tracking", alias = "allow_watch_activity", alias = "enabled", alias = "tracking_consent", alias = "allow")]
    consented: Option<bool>,
    #[serde(default, alias = "overlap_opt_in")]
    native_overlap_opt_in: Option<bool>,
    #[serde(default)]
    scope_fingerprint: Option<String>,
}

fn response(
    db: &Connection,
    vault: Option<&crate::secret_store::Vault>,
    account: i64,
    profile: i64,
    addon: i64,
    fixture: bool,
) -> Result<Value, Error> {
    let mut value = http_v2::record(db, vault, account, Some(profile), addon, fixture)?;
    value["profile_id"] = json!(profile);
    value["state"] = value["tracking"]["state"].clone();
    Ok(value)
}

pub(crate) async fn get(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path((profile, addon)): Path<(i64, i64)>,
) -> Result<Json<Value>, Error> {
    let vault = app.secret_vault.clone();
    let fixture = app.addons.fixture_transport();
    let scoped = app.clone().with_lease(lease.clone());
    account_api::read(app, lease, move |db, account| {
        scoped.require_profile(db, profile).map_err(Error::from)?;
        http_v2::own(db, account, addon)?;
        let (_, stored) = http_v2::stored(db, vault.as_deref(), account, addon)?;
        stored.map_err(|raw| addon_error(raw))?;
        response(db, vault.as_deref(), account, profile, addon, fixture)
    })
    .await
    .map(Json)
}

pub(crate) async fn update(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path((profile, addon)): Path<(i64, i64)>,
    body: Result<Json<ConsentUpdate>, JsonRejection>,
) -> Result<Json<Value>, Error> {
    let Json(update) = body.map_err(|_| Error::Code("invalid_addon_configuration"))?;
    let vault = app.secret_vault.clone();
    let fixture = app.addons.fixture_transport();
    let queue = app.addons.tracking_queue.clone();
    let scoped = app.clone().with_lease(lease.clone());
    let value = account_api::run(app, lease, move |db, account| {
        scoped.require_profile(db, profile).map_err(Error::from)?;
        http_v2::own(db, account, addon)?;
        let (_, stored) = http_v2::stored(db, vault.as_deref(), account, addon)?;
        let (url, manifest) = stored.map_err(|raw| addon_error(raw))?;
        let scope = tracking::parse_tracking_scope(&manifest);
        if !scope.is_tracking() {
            return Err(Error::Code("tracking_not_supported"));
        }
        if tracking::profile_is_kids(db, profile).map_err(storage)? {
            return Err(Error::Code("tracking_kids_blocked"));
        }
        if update.consented.is_none() && update.native_overlap_opt_in.is_none() {
            return Err(Error::Code("invalid_addon_configuration"));
        }
        let fingerprint = scope.fingerprint();
        if let Some(expected) = &update.scope_fingerprint {
            if expected != &fingerprint {
                return Err(Error::Code("tracking_scope_changed"));
            }
        }
        let provider = tracking::provider_identity(&manifest, &url);
        let linked = provider == Some("simkl")
            && tracking::simkl_linked(db, account, profile).map_err(storage)?;
        let now = crate::util::now();
        match update.consented {
            Some(true) => {
                let existing = tracking::consent_record(db, profile, addon).map_err(storage)?;
                let existing_opt_in = existing
                    .as_ref()
                    .is_some_and(|record| record.native_overlap_opt_in);
                let opt_in = match update.native_overlap_opt_in {
                    Some(true) => {
                        if !linked {
                            return Err(Error::Code("tracking_overlap_unavailable"));
                        }
                        true
                    }
                    Some(false) => false,
                    None => existing_opt_in,
                };
                tracking::grant_consent(db, profile, addon, &scope, Some(opt_in), now)
                    .map_err(storage)?;
            }
            Some(false) => {
                if update.native_overlap_opt_in == Some(true) {
                    return Err(Error::Code("invalid_addon_configuration"));
                }
                tracking::revoke_consent(db, profile, addon, now).map_err(storage)?;
            }
            None => {
                let opt_in = update.native_overlap_opt_in.unwrap_or(false);
                if opt_in {
                    if !linked {
                        return Err(Error::Code("tracking_overlap_unavailable"));
                    }
                    tracking::grant_consent(db, profile, addon, &scope, Some(true), now)
                        .map_err(storage)?;
                } else {
                    tracking::set_overlap_opt_in(db, profile, addon, false, now)
                        .map_err(storage)?;
                }
            }
        }
        response(db, vault.as_deref(), account, profile, addon, fixture)
    })
    .await?;
    queue.purge_profile_addon(profile, addon);
    Ok(Json(value))
}
