use crate::*;
use std::time::Instant;
mod cache;
mod descriptor;
mod clearlogo;
pub(crate) use cache::Service;
const MAX_AGE: Duration = Duration::from_secs(86400);
const STALE: Duration = Duration::from_secs(7 * 86400);
fn cache_control() -> String {
    format!("public, max-age={}, stale-while-revalidate={}", MAX_AGE.as_secs(), STALE.as_secs())
}
pub(crate) async fn get(
    State(app): State<App>,
    Path((folder, asset)): Path<(String, String)>,
    axum::extract::RawQuery(query): axum::extract::RawQuery,
    headers: axum::http::HeaderMap,
) -> Result<Response, ApiError> {
    let invalid = || ApiError(StatusCode::BAD_REQUEST, "Invalid image reference".into());
    let image = descriptor::Image::parts(&folder, &asset).ok_or_else(invalid)?;
    let image = match query.as_deref() {
        None | Some("") => image,
        Some(query) => image.fitting(width(query).ok_or_else(invalid)?),
    };
    respond(app.images.load(image).await?, &headers, cache_control())
}
fn width(query: &str) -> Option<u32> {
    let mut pairs = url::form_urlencoded::parse(query.as_bytes());
    let (key, value) = pairs.next()?;
    if key != "w" || pairs.next().is_some() || value.is_empty() || value.len() > 4 || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    value.parse().ok().filter(|width| (1..=descriptor::MAX_WIDTH).contains(width))
}
pub(crate) async fn clearlogo(
    State(app): State<App>, Path(id): Path<String>, headers: axum::http::HeaderMap,
) -> Result<Response, ApiError> {
    let image = id.strip_suffix(".png").and_then(descriptor::Image::clearlogo)
        .ok_or_else(|| ApiError(StatusCode::BAD_REQUEST, "Invalid image reference".into()))?;
    respond(app.images.load(image).await?, &headers,
        "public, max-age=86400, s-maxage=604800, stale-while-revalidate=604800".into())
}
pub(crate) async fn live(
    State(app): State<App>, Path(digest): Path<String>, headers: axum::http::HeaderMap,
) -> Result<Response, ApiError> {
    respond(app.images.load_live(&digest).await?, &headers, cache_control())
}
pub(crate) struct Proxied(descriptor::Image);
pub(crate) fn descriptor_for(href: &str) -> Option<Proxied> {
    descriptor::Image::href(href).map(Proxied)
}
pub(crate) async fn bytes(app: &App, image: Proxied) -> Option<(Vec<u8>, String)> {
    let asset = app.images.load(image.0).await.ok()?;
    Some((asset.bytes.to_vec(), asset.content_type.to_owned()))
}
fn respond(asset: cache::Asset, headers: &axum::http::HeaderMap, policy: String) -> Result<Response, ApiError> {
    let mut response = if matches_etag(&headers, &asset.etag) {
        StatusCode::NOT_MODIFIED.into_response()
    } else if asset.missing {
        (
            [(header::X_CONTENT_TYPE_OPTIONS, "nosniff")],
            axum::body::Bytes::new(),
        )
            .into_response()
    } else {
        (
            [
                (header::CONTENT_TYPE, asset.content_type),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            axum::body::Bytes::copy_from_slice(&asset.bytes),
        )
            .into_response()
    };
    if asset.missing && response.status() != StatusCode::NOT_MODIFIED {
        *response.status_mut() = StatusCode::NOT_FOUND;
    }
    let headers = response.headers_mut();
    headers.insert(header::ETAG, asset.etag.parse().unwrap());
    headers.insert(header::CACHE_CONTROL, policy.parse().unwrap());
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        axum::http::HeaderValue::from_static("*"),
    );
    Ok(response)
}
fn matches_etag(headers: &axum::http::HeaderMap, etag: &str) -> bool {
    headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .split(',')
                .map(str::trim)
                .any(|candidate| candidate == "*" || candidate.trim_start_matches("W/") == etag)
        })
}
pub(crate) async fn options() -> Response {
    (
        StatusCode::NO_CONTENT,
        [
            (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
            (header::ACCESS_CONTROL_ALLOW_METHODS, "GET, HEAD, OPTIONS"),
            (
                header::ACCESS_CONTROL_ALLOW_HEADERS,
                "accept, range, content-type, x-viptv-image-delivery, x-viptv-client",
            ),
            (header::ACCESS_CONTROL_MAX_AGE, "86400"),
        ],
    )
        .into_response()
}
fn is_live_image_path(path: &str) -> bool {
    path.contains("/live/")
}
pub(crate) async fn negotiate(State(app): State<App>, request: Request, next: Next) -> Response {
    let mode = request
        .headers()
        .get("x-viptv-image-delivery")
        .and_then(|v| v.to_str().ok())
        .filter(|v| matches!(*v, "direct" | "proxy"))
        .map(str::to_owned);
    let path = request.uri().path().to_owned();
    let proxy_live = mode.as_deref() == Some("proxy") && is_live_image_path(&path);
    let proxy_search_channels = mode.as_deref() == Some("proxy") && path.ends_with("/search");
    let response = next.run(request).await;
    let Some(mode) = mode else {
        return response;
    };
    if !response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("application/json"))
    {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let bytes = match axum::body::to_bytes(body, 16 * 1024 * 1024).await {
        Ok(bytes) => bytes,
        Err(_) => {
            return ApiError(
                StatusCode::BAD_GATEWAY,
                "Image representation unavailable".into(),
            )
            .into_response();
        }
    };
    let mut value: Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(_) => return Response::from_parts(parts, axum::body::Body::from(bytes)),
    };
    rewrite(
        &mut value,
        &mode,
        proxy_live.then_some(&app.images),
        proxy_search_channels.then_some(&app.images),
    );
    let bytes = match serde_json::to_vec(&value) {
        Ok(bytes) => bytes,
        Err(_) => {
            return ApiError(
                StatusCode::BAD_GATEWAY,
                "Image representation unavailable".into(),
            )
            .into_response();
        }
    };
    parts.headers.remove(header::CONTENT_LENGTH);
    parts
        .headers
        .insert(header::VARY, "x-viptv-image-delivery".parse().unwrap());
    Response::from_parts(parts, axum::body::Body::from(bytes))
}
fn rewrite(
    value: &mut Value,
    mode: &str,
    live_images: Option<&Service>,
    search_channels_images: Option<&Service>,
) {
    match value {
        Value::Array(values) => {
            for value in values {
                rewrite(value, mode, live_images, search_channels_images);
            }
        }
        Value::Object(object) => {
            for (key, value) in object {
                if matches!(
                    key.as_str(),
                    "poster" | "landscape" | "logo" | "background" | "thumbnail" | "icon" | "artwork"
                ) {
                    if let Some(raw) = value.as_str() {
                        if let Some(image) = descriptor::Image::href(raw) {
                            *value = Value::String(if mode == "direct" {
                                image.direct()
                            } else {
                                image.proxy()
                            });
                        } else if let Some(proxied) = live_images.and_then(|s| s.register_live_url(raw)) {
                            *value = Value::String(proxied);
                        }
                    }
                } else if key == "channels" && search_channels_images.is_some() {
                    rewrite(value, mode, search_channels_images, None);
                } else {
                    rewrite(value, mode, live_images, search_channels_images);
                }
            }
        }
        _ => {}
    }
}
#[cfg(test)]
mod tests;
