use super::*;
use crate::engine_v3::live::{
    categories::{self, CategoryRuleInput, UpdateSettings},
    epg_janitor::{self, EpgHealRequest, EpgPinRequest},
    health::{self, HealthCheckRequest},
    lineup::{
        self, CreateCustomCategoryRequest, LineupMatchRequest, PatchCustomCategoryRequest,
        SetCustomCategoryChannelsRequest,
    },
};
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::RawQuery;
use serde::Deserializer;

fn authorize_read(db: &Connection, lease: &ResourceLease) -> Result<i64, ApiError> {
    lease.validate(db)?;
    kids::require_parent(db, &lease.principal)?;
    lease.principal.account_id().ok_or_else(auth::unauthorized)
}

pub(super) fn can_write(lease: &ResourceLease) -> bool {
    let auth::Principal::Account { role, .. } = &lease.principal;
    matches!(role.as_str(), "owner" | "member")
}

pub(super) fn authorize_write(db: &Connection, lease: &ResourceLease) -> Result<i64, ApiError> {
    let account_id = authorize_read(db, lease)?;
    if !can_write(lease) {
        return Err(auth::forbidden());
    }
    Ok(account_id)
}

fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Deserialize::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SettingsPatchBody {
    #[serde(default)]
    mode: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    active_lineup_id: Option<Option<String>>,
    #[serde(default)]
    combine_sources: Option<bool>,
    #[serde(default)]
    auto_epg_heal: Option<bool>,
}

pub(crate) async fn get_settings(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
) -> ApiResult {
    blocking(move || {
        let db = app
            .db
            .lock()
            .map_err(|_| ApiError::from("Database unavailable"))?;
        let account_id = authorize_read(&db, &lease)?;
        let settings = categories::get_settings(&db, account_id)?;
        Ok(axum::Json(json!(settings)))
    })
    .await
}

pub(crate) async fn put_settings(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    body: Result<axum::Json<SettingsPatchBody>, JsonRejection>,
) -> ApiResult {
    let axum::Json(patch) = body.map_err(|_| {
        ApiError(
            StatusCode::BAD_REQUEST,
            "Invalid live settings payload".into(),
        )
    })?;
    blocking(move || {
        let db = app
            .db
            .lock()
            .map_err(|_| ApiError::from("Database unavailable"))?;
        let account_id = authorize_write(&db, &lease)?;
        let previous = categories::get_settings(&db, account_id)?;
        let updated = categories::update_settings(
            &db,
            account_id,
            UpdateSettings {
                mode: patch.mode,
                active_lineup_id: patch.active_lineup_id,
                combine_sources: patch.combine_sources,
                auto_epg_heal: patch.auto_epg_heal,
            },
        )?;
        if updated.mode == "lineup" && updated.active_lineup_id.as_deref() == Some("US_Combined")
            && (previous.mode != updated.mode || previous.active_lineup_id != updated.active_lineup_id)
        {
            app.providers.refresh_repair_candidates();
        }
        Ok(axum::Json(json!(updated)))
    })
    .await
}

fn is_legacy_categories_query(raw_query: Option<&str>) -> bool {
    let Some(q) = raw_query.filter(|q| !q.is_empty()) else {
        return false;
    };
    q.split('&').any(|pair| {
        let key = pair.split('=').next().unwrap_or("");
        matches!(
            key,
            "limit" | "cursor" | "catalog_id" | "search" | "collection" | "category_id"
        )
    })
}

pub(crate) async fn get_categories(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    RawQuery(raw_query): RawQuery,
    legacy_query: Result<Query<crate::provider::v2_http::CatalogQuery>, QueryRejection>,
) -> Response {
    if is_legacy_categories_query(raw_query.as_deref()) {
        return crate::provider::v2_http::live_categories(
            State(app),
            Extension(lease),
            legacy_query,
        )
        .await
        .into_response();
    }

    let live_cache = app.live_cache.lock().await.clone();
    let result = blocking(move || {
        let db = app
            .db
            .lock()
            .map_err(|_| ApiError::from("Database unavailable"))?;
        let account_id = authorize_read(&db, &lease)?;
        let (has_any_source, items) = categories::list_categories(&db, &live_cache, account_id)?;
        if !has_any_source && items.is_empty() {
            return Ok(axum::Json(json!({
                "catalog_id": null,
                "generation": null,
                "items": [],
                "next_cursor": null,
                "previous_cursor": null,
            })));
        }
        Ok(axum::Json(json!({ "items": items })))
    })
    .await;
    result.into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PutCategoriesBody {
    rules: Vec<CategoryRuleInput>,
}

pub(crate) async fn put_categories(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    body: Result<axum::Json<PutCategoriesBody>, JsonRejection>,
) -> ApiResult {
    let axum::Json(payload) = body.map_err(|_| {
        ApiError(
            StatusCode::BAD_REQUEST,
            "Invalid category rules payload".into(),
        )
    })?;
    let live_cache = app.live_cache.lock().await.clone();
    blocking(move || {
        let mut db = app
            .db
            .lock()
            .map_err(|_| ApiError::from("Database unavailable"))?;
        let account_id = authorize_write(&db, &lease)?;
        categories::upsert_rules(&mut db, account_id, &payload.rules)?;
        let (_, items) = categories::list_categories(&db, &live_cache, account_id)?;
        Ok(axum::Json(json!({ "items": items })))
    })
    .await
}

pub(crate) async fn get_lineups(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
) -> ApiResult {
    blocking(move || {
        let db = app
            .db
            .lock()
            .map_err(|_| ApiError::from("Database unavailable"))?;
        let account_id = authorize_read(&db, &lease)?;
        let gap_review = gaps::available(&db, &app, &lease, account_id)?;
        let response = lineup::list_lineups(&db, account_id, gap_review)?;
        Ok(axum::Json(json!(response)))
    })
    .await
}

pub(crate) async fn preview_lineup(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    body: Result<axum::Json<LineupMatchRequest>, JsonRejection>,
) -> ApiResult {
    let axum::Json(req) = body.map_err(|_| {
        ApiError(
            StatusCode::BAD_REQUEST,
            "Invalid lineup preview payload".into(),
        )
    })?;
    let live_cache = app.live_cache.lock().await.clone();
    blocking(move || {
        let db = app
            .db
            .lock()
            .map_err(|_| ApiError::from("Database unavailable"))?;
        let account_id = authorize_read(&db, &lease)?;
        let response = lineup::preview_lineup(&db, &live_cache, account_id, &req)?;
        Ok(axum::Json(json!(response)))
    })
    .await
}

pub(crate) async fn apply_lineup(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    body: Result<axum::Json<LineupMatchRequest>, JsonRejection>,
) -> ApiResult {
    let axum::Json(req) = body.map_err(|_| {
        ApiError(
            StatusCode::BAD_REQUEST,
            "Invalid lineup apply payload".into(),
        )
    })?;
    let live_cache = app.live_cache.lock().await.clone();
    blocking(move || {
        let mut db = app
            .db
            .lock()
            .map_err(|_| ApiError::from("Database unavailable"))?;
        let account_id = authorize_write(&db, &lease)?;
        let response = lineup::apply_lineup(&mut db, &live_cache, account_id, &req)?;
        if req.lineup_id == "US_Combined" {
            app.providers.refresh_repair_candidates();
        }
        Ok(axum::Json(json!(response)))
    })
    .await
}

pub(crate) async fn create_custom_category(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    body: Result<axum::Json<CreateCustomCategoryRequest>, JsonRejection>,
) -> ApiResult {
    let axum::Json(req) = body.map_err(|_| {
        ApiError(
            StatusCode::BAD_REQUEST,
            "Invalid custom category payload".into(),
        )
    })?;
    blocking(move || {
        let db = app
            .db
            .lock()
            .map_err(|_| ApiError::from("Database unavailable"))?;
        let account_id = authorize_write(&db, &lease)?;
        let created = lineup::create_custom_category(&db, account_id, req)?;
        Ok(axum::Json(json!(created)))
    })
    .await
}

pub(crate) async fn patch_custom_category(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(id): Path<i64>,
    body: Result<axum::Json<PatchCustomCategoryRequest>, JsonRejection>,
) -> ApiResult {
    let axum::Json(req) = body.map_err(|_| {
        ApiError(
            StatusCode::BAD_REQUEST,
            "Invalid custom category update payload".into(),
        )
    })?;
    blocking(move || {
        let mut db = app
            .db
            .lock()
            .map_err(|_| ApiError::from("Database unavailable"))?;
        let account_id = authorize_write(&db, &lease)?;
        let updated = lineup::update_custom_category(&mut db, account_id, id, req)?;
        Ok(axum::Json(json!(updated)))
    })
    .await
}

pub(crate) async fn delete_custom_category(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(id): Path<i64>,
) -> ApiResult {
    blocking(move || {
        let mut db = app
            .db
            .lock()
            .map_err(|_| ApiError::from("Database unavailable"))?;
        let account_id = authorize_write(&db, &lease)?;
        lineup::delete_custom_category(&mut db, account_id, id)?;
        Ok(axum::Json(json!({ "ok": true })))
    })
    .await
}

pub(crate) async fn put_custom_category_channels(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(id): Path<i64>,
    body: Result<axum::Json<SetCustomCategoryChannelsRequest>, JsonRejection>,
) -> ApiResult {
    let axum::Json(req) = body.map_err(|_| {
        ApiError(
            StatusCode::BAD_REQUEST,
            "Invalid custom category channels payload".into(),
        )
    })?;
    let live_cache = app.live_cache.lock().await.clone();
    blocking(move || {
        let mut db = app
            .db
            .lock()
            .map_err(|_| ApiError::from("Database unavailable"))?;
        let account_id = authorize_write(&db, &lease)?;
        let updated = lineup::set_custom_category_channels(&mut db, &live_cache, account_id, id, req)?;
        Ok(axum::Json(updated))
    })
    .await
}

pub(crate) async fn get_health_check(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
) -> ApiResult {
    blocking(move || {
        let db = app
            .db
            .lock()
            .map_err(|_| ApiError::from("Database unavailable"))?;
        let account_id = authorize_read(&db, &lease)?;
        let status = app.live_health_jobs.status(account_id);
        Ok(axum::Json(json!(status)))
    })
    .await
}

fn parse_optional_json<T: serde::de::DeserializeOwned + Default>(
    bytes: &[u8],
    error_message: &str,
) -> Result<T, ApiError> {
    let trimmed = bytes.trim_ascii();
    if trimmed.is_empty() || trimmed == b"null" {
        return Ok(T::default());
    }
    serde_json::from_slice(trimmed).map_err(|_| ApiError(StatusCode::BAD_REQUEST, error_message.into()))
}

pub(crate) async fn post_health_check(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    body: axum::body::Bytes,
) -> ApiResult {
    let req: HealthCheckRequest = parse_optional_json(&body, "Invalid health check payload")?;
    let account_id = {
        let app_clone = app.clone();
        let lease_clone = lease.clone();
        blocking(move || {
            let db = app_clone
                .db
                .lock()
                .map_err(|_| ApiError::from("Database unavailable"))?;
            authorize_write(&db, &lease_clone)
        })
        .await?
    };
    let status = health::start_check(app, account_id, req).await?;
    Ok(axum::Json(json!(status)))
}

pub(crate) async fn delete_health_check(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
) -> ApiResult {
    blocking(move || {
        let db = app
            .db
            .lock()
            .map_err(|_| ApiError::from("Database unavailable"))?;
        let account_id = authorize_write(&db, &lease)?;
        let status = app.live_health_jobs.cancel(account_id);
        Ok(axum::Json(json!(status)))
    })
    .await
}

pub(crate) async fn post_epg_heal(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    body: axum::body::Bytes,
) -> ApiResult {
    let req: EpgHealRequest = parse_optional_json(&body, "Invalid EPG heal payload")?;
    blocking(move || {
        let profile = lease.principal.profile_id().ok_or_else(auth::forbidden)?;
        let app = app.with_lease(lease.clone());
        let (config, connections) = super::scope(&app, &lease, profile)?;
        let mut db = app
            .db
            .lock()
            .map_err(|_| ApiError::from("Database unavailable"))?;
        let account_id = if req.apply {
            authorize_write(&db, &lease)?
        } else {
            authorize_read(&db, &lease)?
        };
        super::super::configuration::validate_revision_locked(&app, &db, profile, config.scope.revision)?;
        let report = epg_janitor::scan_and_heal(&mut db, account_id, &connections, req.apply)?;
        Ok(axum::Json(json!(report)))
    })
    .await
}

pub(crate) async fn put_epg_pin(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    body: Result<axum::Json<EpgPinRequest>, JsonRejection>,
) -> ApiResult {
    let axum::Json(req) = body.map_err(|_| {
        ApiError(
            StatusCode::BAD_REQUEST,
            "Invalid EPG pin payload".into(),
        )
    })?;
    blocking(move || {
        let db = app
            .db
            .lock()
            .map_err(|_| ApiError::from("Database unavailable"))?;
        let account_id = authorize_write(&db, &lease)?;
        let result = epg_janitor::set_pin(&db, account_id, &req.channel_id, req.epg_id.as_deref())?;
        app.live_guide_fetches.invalidate(account_id, req.channel_id.trim());
        Ok(axum::Json(result))
    })
    .await
}
