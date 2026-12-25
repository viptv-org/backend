use super::*;
use tower_http::compression::{
    predicate::{Predicate, SizeAbove},
    CompressionLayer, CompressionLevel,
};

pub(crate) fn web_compression() -> CompressionLayer<impl Predicate> {
    CompressionLayer::new()
        .no_deflate()
        .no_zstd()
        .quality(CompressionLevel::Precise(4))
        .compress_when(SizeAbove::default().and(
            |_: StatusCode, _: axum::http::Version, headers: &axum::http::HeaderMap, _: &axum::http::Extensions| {
                headers
                    .get(header::CONTENT_TYPE)
                    .and_then(|value| value.to_str().ok())
                    .is_some_and(compressible_web_type)
            },
        ))
}

/// Fast compression for JSON API payloads > 1 KiB (keeps `/api/health`, SSE, images, and ranges uncompressed).
pub(crate) fn api_compression() -> CompressionLayer<impl Predicate> {
    CompressionLayer::new()
        .no_deflate()
        .no_zstd()
        .quality(CompressionLevel::Fastest)
        .compress_when(SizeAbove::new(1024).and(
            |status: StatusCode, _: axum::http::Version, headers: &axum::http::HeaderMap, _: &axum::http::Extensions| {
                status.is_success()
                    && headers
                        .get(header::CONTENT_TYPE)
                        .and_then(|value| value.to_str().ok())
                        .is_some_and(|ct| {
                            let essence = ct.split(';').next().unwrap_or_default().trim();
                            essence == "application/json"
                        })
            },
        ))
}

fn compressible_web_type(content_type: &str) -> bool {
    let essence = content_type.split(';').next().unwrap_or_default().trim();
    essence.starts_with("text/")
        || matches!(
            essence,
            "application/wasm"
                | "application/javascript"
                | "application/json"
                | "application/manifest+json"
                | "application/xml"
                | "image/svg+xml"
        )
}

pub(crate) async fn web_asset_cache(req: Request, next: Next) -> Response {
    let name = req.uri().path().rsplit('/').next().unwrap_or_default();
    let hashed = content_hashed(name);
    let mut response = next.run(req).await;
    if response.headers().contains_key(header::CONTENT_ENCODING) {
        response
            .headers_mut()
            .append(header::VARY, header::ACCEPT_ENCODING.into());
    }
    let status = response.status();
    let served = status.is_success() || status == StatusCode::NOT_MODIFIED;
    if !served || response.headers().contains_key(header::CACHE_CONTROL) {
        return response;
    }
    let value = if hashed {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, value.parse().unwrap());
    response
}

fn content_hashed(name: &str) -> bool {
    name.rsplit_once('.')
        .is_some_and(|(stem, _)| stem.len() == 20 && stem.bytes().all(|b| b.is_ascii_hexdigit()))
}

pub(crate) async fn private_api_response(mut response: Response) -> Response {
    let private = response
        .headers()
        .get(header::CACHE_CONTROL)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("private"));
    if !private {
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    }
    response
}

pub(crate) async fn json_errors(req: Request, next: Next) -> Response {
    let v2 = req.uri().path().starts_with("/api/");
    let response = next.run(req).await;
    if response.status().is_client_error()
        && !response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|s| s.starts_with("application/json"))
    {
        let status = response.status();
        if v2 {
            let mut response = account_api::Error::Code("invalid_v2_request").into_response();
            *response.status_mut() = status;
            return response;
        }
        return ApiError(
            status,
            status
                .canonical_reason()
                .unwrap_or("Invalid request")
                .into(),
        )
        .into_response();
    }
    response
}
fn cast_lease(app: &App, cast: crate::gateway::playback::CastAccess) -> Result<ResourceLease, ApiError> {
    let db = app.db.lock().unwrap();
    let lease = ResourceLease {
        policy_revision: kids::revision(&db, &cast.lease.principal)?,
        principal: cast.lease.principal,
        session_id: cast.lease.session_id,
    };
    lease.validate(&db)?;
    Ok(lease)
}
fn capture_lease(
    app: &App,
    token: Option<&str>,
    principal: auth::Principal,
) -> Result<ResourceLease, ApiError> {
    let token = token.ok_or_else(auth::unauthorized)?;
    let db = app.db.lock().unwrap();
    let session_id = db.query_row("SELECT id FROM auth_sessions WHERE access_hash=?1 AND account_id=?2 AND id IS ?3 AND access_expires>?4", params![format!("{:x}",Sha256::digest(token.as_bytes())), principal.account_id(), principal.session_id(), util::now()], |r| r.get::<_,String>(0)).optional().map_err(db_error)?;
    let policy_revision = kids::revision(&db, &principal)?;
    let lease = ResourceLease {
        policy_revision,
        principal,
        session_id,
    };
    lease.validate(&db)?;
    Ok(lease)
}
fn moved_lease(app: &App, lease: ResourceLease) -> Result<Option<ResourceLease>, ApiError> {
    let db = app.db.lock().unwrap();
    let policy_revision = kids::revision(&db, &lease.principal)?;
    if policy_revision == lease.policy_revision {
        return Ok(None);
    }
    let lease = ResourceLease { policy_revision, ..lease };
    lease.validate(&db)?;
    Ok(Some(lease))
}
const REPEATED_BODY: usize = 2 * 1024 * 1024;
fn repeatable(req: &Request) -> bool {
    let path = req.uri().path().trim_start_matches("/api").trim_start_matches("/v4");
    match req.method().as_str() {
        "GET" | "HEAD" => true,
        "POST" => path == "/streams",
        "PUT" => matches!(path.trim_matches('/').split('/').collect::<Vec<_>>().as_slice(), ["profiles", _, "library"]),
        _ => false,
    }
}
pub(crate) async fn authorize_resources(
    State(app): State<App>,
    req: Request,
    next: Next,
) -> Response {
    let Some(principal) = req.extensions().get::<auth::Principal>().cloned() else {
        return auth::unauthorized().into_response();
    };
    let cast = req
        .extensions()
        .get::<crate::gateway::playback::CastAccess>()
        .cloned();
    let verified = req
        .extensions()
        .get::<auth::VerifiedAuthContext>()
        .cloned();
    let (lease, restricted_hint) = if let (None, Some(ctx)) = (&cast, verified) {
        if !ctx.profile_complete {
            return ApiError(StatusCode::FORBIDDEN, "Forbidden".into()).into_response();
        }
        (ctx.lease, Some(ctx.restricted))
    } else {
        let credential = req
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .map(str::to_owned)
            .or_else(|| {
                req.headers()
                    .get(header::COOKIE)
                    .and_then(|value| value.to_str().ok())
                    .and_then(|cookies| {
                        cookies
                            .split(';')
                            .filter_map(|value| value.trim().split_once('='))
                            .find(|(name, _)| *name == "viptv_session")
                            .map(|(_, value)| value.to_owned())
                    })
            });
        let worker_app = app.clone();
        let worker_principal = principal.clone();
        match blocking(move || match cast {
            Some(cast) => cast_lease(&worker_app, cast),
            None => capture_lease(&worker_app, credential.as_deref(), worker_principal),
        })
        .await
        {
            Ok(lease) => (lease, None),
            Err(error) => return error.into_response(),
        }
    };
    if lease.policy_revision == 0 || !repeatable(&req) {
        return run_with_lease(app, req, next, principal, lease, restricted_hint).await;
    }
    let (parts, body) = req.into_parts();
    let Ok(body) = axum::body::to_bytes(body, REPEATED_BODY).await else {
        return ApiError(StatusCode::PAYLOAD_TOO_LARGE, "Request too large".into()).into_response();
    };
    let copy = || Request::from_parts(parts.clone(), axum::body::Body::from(body.clone()));
    let response =
        run_with_lease(app.clone(), copy(), next.clone(), principal.clone(), lease.clone(), restricted_hint).await;
    if response.status() != StatusCode::FORBIDDEN {
        return response;
    }
    let worker_app = app.clone();
    match blocking(move || moved_lease(&worker_app, lease)).await {
        Ok(Some(lease)) => run_with_lease(app, copy(), next, principal, lease, None).await,
        _ => response,
    }
}
async fn run_with_lease(
    app: App,
    mut req: Request,
    next: Next,
    principal: auth::Principal,
    lease: ResourceLease,
    restricted_hint: Option<bool>,
) -> Response {
    req.extensions_mut().insert(lease.clone());
    let app = app.with_lease(lease);
    let path = req
        .uri()
        .path()
        .strip_prefix("/api")
        .unwrap_or(req.uri().path())
        .to_owned();
    let segments: Vec<_> = path.trim_matches('/').split('/').collect();
    let media_route = matches!(
        segments.as_slice(),
        ["catalogs", ..] | ["discover", ..] | ["meta", ..]
    );
    if media_route
        && matches!(
            &principal,
            auth::Principal::Account {
                profile_id: None,
                ..
            }
        )
    {
        return ApiError(StatusCode::FORBIDDEN, MSG_PROFILE_REQUIRED.into()).into_response();
    }
    match segments.as_slice() {
        ["profiles", id, "favorites", ..]
        | ["profiles", id, "progress", ..]
        | ["profiles", id, "continue", ..]
        | ["profiles", id, "preferences", ..]
        | ["profiles", id, "revisions"] => {
            let Ok(profile) = id.parse::<i64>() else {
                return ApiError(StatusCode::BAD_REQUEST, "Invalid profile id".into())
                    .into_response();
            };
            if restricted_hint.is_some() {
                match principal.profile_id() {
                    None => {
                        return ApiError(StatusCode::FORBIDDEN, MSG_PROFILE_REQUIRED.into())
                            .into_response();
                    }
                    Some(selected) if selected != profile => {
                        return ApiError(StatusCode::FORBIDDEN, "Forbidden".into()).into_response();
                    }
                    _ => {}
                }
            } else {
                let worker_app = app.clone();
                if let Err(error) = blocking(move || {
                    let db = worker_app.db.lock().map_err(|_| {
                        ApiError(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "Database unavailable".into(),
                        )
                    })?;
                    worker_app.require_profile(&db, profile)
                })
                .await
                {
                    return error.into_response();
                }
            }
        }
        _ => {}
    }
    let method = req.method().clone();
    let policy_path = path;
    match kids::before_with_hint(&app, &mut req, restricted_hint).await {
        Ok(Some(value)) => return axum::Json(value).into_response(),
        Ok(None) => (),
        Err(error) => return error.into_response(),
    }
    let response = next.run(req).await;
    // Immediately invalidate cached read models for this account/profile after any mutating request.
    if app.read_pool.is_pooled()
        && !matches!(
            method,
            axum::http::Method::GET | axum::http::Method::HEAD | axum::http::Method::OPTIONS
        )
        && !matches!(
            policy_path.as_str(),
            "/v4/boot" | "/resume" | "/streams"
        )
        && !policy_path.ends_with("/viewing-action")
        && !policy_path.ends_with("/live/guides")
        && !policy_path.ends_with("/source-ranking")
    {
        app.caches
            .invalidate_scope(principal.account_id(), principal.profile_id());
        if let Some(pid) = principal.profile_id() {
            crate::engine_v3::art::invalidate_clean(pid);
        }
    }
    kids::after_with_hint(&app, &policy_path, response, restricted_hint).await
}

#[cfg(test)]
mod v2_error_tests {
    use crate::{auth_integration_tests::fixture, router, test_support::request};
    use axum::{
        body::{to_bytes, Body},
        http::{Request, StatusCode},
    };
    use serde_json::{json, Value};
    use tower::ServiceExt;

    #[tokio::test]
    async fn v2_framework_rejections_have_safe_codes_without_changing_legacy_or_auth() {
        let app = fixture();
        for (method, path) in [
            ("DELETE", "/api/addons/private-sentinel"),
            ("DELETE", "/api/iptv/connections/private-sentinel"),
            ("GET", "/api/iptv/connections/private-sentinel/refresh"),
            (
                "PUT",
                "/api/iptv/connections/private-sentinel/credentials",
            ),
            ("GET", "/api/streams/%FF"),
            ("GET", "/api/playback/%FF"),
            ("GET", "/api/iptv/guide/%FF"),
            ("POST", "/api/gateways/%FF/check"),
        ] {
            let (status, body) = request(&app, "member-token-1", method, path, json!({})).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {body}");
            assert!(!body.to_string().contains("private-sentinel"));
        }
        let (status, error) = request(
            &app,
            "invalid-token",
            "DELETE",
            "/api/addons/private-sentinel",
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{error}");
        assert_ne!(error["error_code"], "invalid_v2_request");
        let (_, legacy) = request(
            &app,
            "member-token-1",
            "GET",
            "/api/meta/%FF/item",
            Value::Null,
        )
        .await;
        assert_ne!(legacy["error_code"], "invalid_v2_request");
        app.db
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO kids_profiles(profile_id,enabled) VALUES(1,1)",
                [],
            )
            .unwrap();
        let (status, error) = request(
            &app,
            "member-token-1",
            "GET",
            "/api/iptv/live/channels",
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(error["error_code"], "parent_required");
    }

    #[tokio::test]
    async fn v2_query_and_json_rejections_keep_route_specific_safe_codes() {
        let app = fixture();
        for (path, expected) in [
            (
                "/api/addons?limit=private-sentinel",
                "invalid_catalog_query",
            ),
            (
                "/api/iptv/connections?limit=private-sentinel",
                "invalid_catalog_query",
            ),
            (
                "/api/iptv/live/channels?limit=private-sentinel",
                "invalid_catalog_query",
            ),
            (
                "/api/iptv/matches?limit=private-sentinel",
                "invalid_matches_query",
            ),
            (
                "/api/streams/job?after=private-sentinel",
                "invalid_discovery_cursor",
            ),
        ] {
            let (status, body) = request(&app, "member-token-1", "GET", path, Value::Null).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
            assert_eq!(body["error_code"], expected);
            assert!(!body.to_string().contains("private-sentinel"));
        }
        for (path, expected) in [
            ("/api/addons", "invalid_addon_endpoint"),
            ("/api/iptv/connections", "invalid_provider_configuration"),
            ("/api/gateways", "invalid_gateway_configuration"),
            ("/api/playback", "invalid_playback_request"),
            ("/api/streams", "invalid_discovery_request"),
        ] {
            let response = router(app.clone())
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(path)
                        .header("authorization", "Bearer member-token-1")
                        .header("content-type", "application/json")
                        .body(Body::from("{private-sentinel"))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["error_code"], expected);
            assert!(!body.to_string().contains("private-sentinel"));
        }
    }
}
