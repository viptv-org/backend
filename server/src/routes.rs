use super::*;
use axum::http::{HeaderName, HeaderValue, Method};
use tower_http::cors::{AllowOrigin, CorsLayer};

fn packaged_tv_cors() -> CorsLayer {
    CorsLayer::new()
        .allow_origin(AllowOrigin::list([HeaderValue::from_static("null")]))
        .allow_methods([
            Method::GET,
            Method::HEAD,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers([
            header::AUTHORIZATION,
            header::CONTENT_TYPE,
            header::ACCEPT,
            HeaderName::from_static("x-csrf-token"),
            HeaderName::from_static("x-viptv-client"),
            HeaderName::from_static("x-viptv-image-delivery"),
        ])
        .expose_headers([header::DATE, header::RETRY_AFTER])
        .max_age(Duration::from_secs(600))
}

pub fn router(app: App) -> Router {
    router_with_viewers(app, None)
}

pub fn router_with_viewers(app: App, tv_dashboard: Option<std::path::PathBuf>) -> Router {
    let api = Router::new()
        .route("/profiles/:id/viewing-action", post(engine_v3::viewing_action::resolve))
        .route("/profiles/:id/addon-activation", get(engine_v3::viewing_action::addon_states).put(engine_v3::viewing_action::set_addon))
        .route(
            "/profiles/:id/source-integrations",
            get(engine_v3::source_integrations::schemas)
                .put(engine_v3::source_integrations::configure),
        )
        .route(
            "/profiles/:id/source-integrations/:connection",
            delete(engine_v3::source_integrations::remove),
        )
        .route(
            "/profiles/:id/library/membership",
            get(engine_v3::library::membership::get),
        )
        .route(
            "/profiles/:id/library/details",
            get(engine_v3::library::hydration::status),
        )
        .route(
            "/profiles/:id/imports/simkl",
            get(simkl::imports::read).post(simkl::imports::read),
        )
        .route(
            "/profiles/:id/preferences",
            get(engine_v3::preferences::get).put(engine_v3::preferences::update),
        )
        .route(
            "/profiles/:id/source-ranking",
            post(engine_v3::source_ranking::rank),
        )
        .route(
            "/profiles/:id/live/channels",
            get(engine_v3::live::channels),
        )
        .route(
            "/profiles/:id/live/favorites",
            get(engine_v3::live::favorites::get),
        )
        .route(
            "/profiles/:id/live/:channel/favorite",
            axum::routing::put(engine_v3::live::favorites::add)
                .delete(engine_v3::live::favorites::remove),
        )
        .route(
            "/profiles/:id/live/guides",
            post(engine_v3::live::guides),
        )
        .route(
            "/profiles/:id/live/:channel/guide",
            get(engine_v3::live::guide),
        )
        .route(
            "/profiles/:id/live/:channel/sources",
            post(engine_v3::live::sources),
        )
        .route(
            "/crash-reports",
            post(crash_reports::upload)
                .layer(axum::extract::DefaultBodyLimit::max(
                    crash_reports::MAX_REPORT_BYTES,
                ))
                .get(crash_reports::list),
        )
        .route(
            "/crash-reports/:id",
            get(crash_reports::get_one).delete(crash_reports::remove),
        )
        .route("/bootstrap", get(engine_v3::bootstrap))
        .route("/anime/filler", get(engine_v3::anime_filler::episodes))
        .route(
            "/profiles",
            get(engine_v3::profiles::list).post(engine_v3::profiles::create),
        )
        .route(
            "/profiles/:id",
            axum::routing::patch(engine_v3::profiles::update).delete(delete_profile_authenticated),
        )
        .route(
            "/profiles/:id/pin",
            get(kids::profile_pin::status).put(kids::profile_pin::set),
        )
        .route("/parent/search", get(engine_v3::search::parent))
        .route("/parent/search/stream", get(engine_v3::search::parent_stream))
        .route(
            "/profiles/:id/approvals",
            get(kids::titles::list).post(kids::titles::approve),
        )
        .route(
            "/profiles/:id/blocked",
            get(kids::blocked::list).post(kids::blocked::set),
        )
        .route("/parent/status", get(kids::status))
        .route("/parent/unlock", post(kids::unlock))
        .route("/parent/pin", axum::routing::put(kids::set_pin))
        .route(
            "/profiles/:id/integrations",
            get(engine_v3::configuration::get).put(engine_v3::configuration::update),
        )
        .route(
            "/profiles/:id/continue",
            get(engine_v3::continuation::get),
        )
        .route(
            "/profiles/:id/continue/next",
            post(engine_v3::continuation::resolve),
        )
        .route(
            "/profiles/:id/continue/visibility",
            axum::routing::put(engine_v3::continuation::update),
        )
        .route("/profiles/:id/home", get(engine_v3::home))
        .route(
            "/profiles/:id/revisions",
            get(engine_v3::revisions::get),
        )
        .route(
            "/profiles/:id/history",
            get(engine_v3::history::list).delete(engine_v3::history::clear),
        )
        .route(
            "/profiles/:id/library",
            get(engine_v3::library::list).put(engine_v3::library::save),
        )
        .route(
            "/profiles/:id/library/:kind/:item",
            delete(engine_v3::library::remove),
        )
        .route(
            "/account/devices",
            get(engine_v3::account_devices::get).delete(engine_v3::account_devices::remove_all),
        )
        .route(
            "/account/devices/sign-out-others",
            post(engine_v3::account_devices::remove_others),
        )
        .route(
            "/account/devices/:id",
            delete(engine_v3::account_devices::remove).patch(engine_v3::account_devices::rename),
        )
        .route("/discover", get(engine_v3::discover))
        .route("/search", get(engine_v3::search::get))
        .route("/search/stream", get(engine_v3::search::get_stream))
        .route("/calendar", get(engine_v3::calendar::get))
        .route("/discovery-controls", get(engine_v3::discovery_controls))
        .route("/meta/:kind/:id", get(engine_v3::detail))
        .route(
            "/subtitles/:kind/:id",
            get(engine_v3::subtitles::discover),
        )
        .route(
            "/subtitle-content/:id",
            get(engine_v3::subtitles::content),
        )
        .route(
            "/profiles/:id/simkl",
            get(simkl::status).delete(simkl::disconnect),
        )
        .route("/profiles/:id/simkl/authorize", post(simkl::authorize))
        .route("/profiles/:id/simkl/watched", post(simkl::watched))
        .route("/profiles/:id/playback-events", post(simkl::playback))
        .route(
            "/profiles/:id/progress",
            axum::routing::put(simkl::progress),
        )
        .route(
            "/profiles/:id/imports/stremio/preview",
            post(stremio_import::preview),
        )
        .route(
            "/profiles/:id/imports/stremio/:preview_id/review",
            post(stremio_import::review),
        )
        .route(
            "/profiles/:id/imports/stremio/:preview_id/apply",
            post(stremio_import::apply),
        )
        .route(
            "/profiles/:id/imports/stremio/:preview_id",
            delete(stremio_import::cancel),
        )
        .route("/catalogs", get(catalogs))
        .route("/catalogs/revision", get(catalogs_revision))
        .route("/streams", post(provider::discovery_v2::start))
        .route(
            "/addons",
            get(addon::http_v2::list).post(addon::http_v2::create),
        )
        .route("/addons/preview", post(addon::http_v2::preview))
        .route(
            "/profiles/:id/addons/:addon/tracking-consent",
            get(addon::tracking_http::get).put(addon::tracking_http::update),
        )
        .route("/addons/order", axum::routing::put(addon::http_v2::reorder))
        .route(
            "/addons/:id",
            axum::routing::patch(addon::http_v2::update).delete(addon::http_v2::delete),
        )
        .route("/addons/:id/logo", get(addon::http_v2::logo))
        .route(
            "/addons/:id/configure-link",
            post(addon::http_v2::configure_link),
        )
        .route(
            "/iptv/connections",
            get(provider::connections_v2::list).post(provider::connections_v2::create),
        )
        .route(
            "/iptv/connections/:id",
            axum::routing::patch(provider::connections_v2::update)
                .delete(provider::connections_v2::delete),
        )
        .route(
            "/iptv/connections/:id/credentials",
            axum::routing::put(provider::connections_v2::renew),
        )
        .route(
            "/iptv/connections/:id/check",
            post(provider::connections_v2::check),
        )
        .route(
            "/iptv/connections/:id/refresh",
            get(provider::refresh_v2::get)
                .post(provider::refresh_v2::request)
                .delete(provider::refresh_v2::cancel),
        )
        .route(
            "/streams/:id",
            get(provider::discovery_v2::poll).delete(provider::discovery_v2::cancel),
        )
        .route("/iptv/guide/:id", get(provider::discovery_v2::guide))
        .route(
            "/iptv/live/:id/source",
            post(provider::discovery_v2::live_source),
        )
        .route(
            "/profiles/:id/favorites",
            get(favorites_authenticated).put(save_favorite_authenticated),
        )
        .route("/profiles/:id/favorites/page", get(library::favorites_page))
        .route("/profiles/:id/favorites/toggle", post(library::toggle))
        .route(
            "/profiles/:id/favorites/:kind/:item",
            delete(delete_favorite_authenticated),
        )
        .route(
            "/profiles/:id/kids",
            get(kids::get_policy).put(kids::set_policy),
        )
        .route(
            "/profiles/:id/progress/series",
            get(library::series_history),
        )
        .route("/profiles/:id/progress/page", get(library::history_page))
        .route(
            "/profiles/:id/progress/correct",
            axum::routing::put(library::correct),
        )
        .merge(
            Router::new()
                .route("/playback-protocol", get(gateway::playback::support))
                .route(
                    "/torrent-runtime-protocol",
                    get(gateway::playback::runtime_support),
                )
                .route("/playback", post(gateway::playback::start))
                .route(
                    "/playback-decoder-start",
                    post(gateway::playback::decoder_start),
                )
                .route(
                    "/playback/:id/subtitles",
                    post(gateway::playback::attach_subtitle),
                )
                .route("/playback/:id/subtitle-sync", get(gateway::playback::get_subtitle_sync).post(gateway::playback::start_subtitle_sync).put(gateway::playback::subtitle_sync_policy).delete(gateway::playback::stop_subtitle_sync))
                .route(
                    "/playback/:id/segments",
                    get(gateway::playback::skip_segments),
                )
                .route("/segments", post(gateway::playback::segments_by_title))
                .route("/resume", post(engine_v3::resume::lookup))
                .route(
                    "/playback/:id/first-frame",
                    post(gateway::playback::first_frame),
                )
                .route(
                    "/playback/:id/promote",
                    post(gateway::playback::promote),
                )
                .route(
                    "/playback/:id",
                    get(gateway::playback::get).delete(gateway::playback::stop),
                )
                .route("/playback/:id/heartbeat", post(gateway::playback::renew))
                .route(
                    "/playback-failures",
                    post(gateway::playback::failures::report),
                )
                .route(
                    "/playback/:id/progress",
                    get(gateway::playback::progress),
                )
                .route(
                    "/playback-requests/:request_id",
                    axum::routing::delete(gateway::playback::cancel_request),
                ),
        )
        .route(
            "/gateways",
            get(gateway::http::list).post(gateway::http::register),
        )
        .route(
            "/gateways/:id",
            axum::routing::patch(gateway::http::update)
                .put(gateway::http::replace)
                .delete(gateway::http::delete),
        )
        .route("/gateways/:id/check", post(gateway::http::check))
        .route(
            "/gateways/:id/grants",
            get(gateway::http::grants).put(gateway::http::grant),
        )
        .route(
            "/iptv/matches",
            get(provider::v2_http::matches).put(provider::v2_http::override_match),
        )
        .route(
            "/iptv/live-default",
            get(provider::v2_http::live_default).put(provider::v2_http::set_live_default),
        )
        .route(
            "/iptv/live/channels",
            get(provider::v2_http::live_channels),
        )
        .route(
            "/iptv/live/settings",
            get(engine_v3::live::organize_http::get_settings)
                .put(engine_v3::live::organize_http::put_settings),
        )
        .route(
            "/iptv/live/categories",
            get(engine_v3::live::organize_http::get_categories)
                .put(engine_v3::live::organize_http::put_categories),
        )
        .route(
            "/iptv/live/lineups",
            get(engine_v3::live::organize_http::get_lineups),
        )
        .route(
            "/iptv/live/lineups/gaps",
            post(engine_v3::live::gaps::review),
        )
        .route(
            "/iptv/live/lineups/gaps/apply",
            post(engine_v3::live::gaps::apply),
        )
        .route(
            "/iptv/live/lineups/gaps/undo",
            post(engine_v3::live::gaps::undo),
        )
        .route(
            "/iptv/live/lineups/preview",
            post(engine_v3::live::organize_http::preview_lineup),
        )
        .route(
            "/iptv/live/lineups/apply",
            post(engine_v3::live::organize_http::apply_lineup),
        )
        .route(
            "/iptv/live/custom-categories",
            post(engine_v3::live::organize_http::create_custom_category),
        )
        .route(
            "/iptv/live/custom-categories/:id",
            axum::routing::patch(engine_v3::live::organize_http::patch_custom_category)
                .delete(engine_v3::live::organize_http::delete_custom_category),
        )
        .route(
            "/iptv/live/custom-categories/:id/channels",
            axum::routing::put(engine_v3::live::organize_http::put_custom_category_channels),
        )
        .route(
            "/iptv/live/health-check",
            get(engine_v3::live::organize_http::get_health_check)
                .post(engine_v3::live::organize_http::post_health_check)
                .delete(engine_v3::live::organize_http::delete_health_check),
        )
        .route(
            "/iptv/live/epg-heal",
            post(engine_v3::live::organize_http::post_epg_heal),
        )
        .route(
            "/iptv/live/epg-pin",
            axum::routing::put(engine_v3::live::organize_http::put_epg_pin),
        )
        // Tailored API v4 endpoints (compact wire format, ETag/304, Server-Timing, single-RTT screens)
        .route("/v4/profiles/:id/home/rows", get(engine_v3::v4::home_rows))
        .route("/v4/profiles/:id/sync", get(engine_v3::v4::sync))
        .route(
            "/v4/profiles/:id/detail/:kind/:item",
            get(engine_v3::v4::detail),
        )
        .route(
            "/v4/profiles/:id/detail/:kind/:item/recommendations",
            get(engine_v3::v4::detail_recommendations),
        )
        .route("/v4/profiles/:id/browse", get(engine_v3::v4::browse))
        .route(
            "/v4/profiles/:id/library",
            get(engine_v3::v4::library_list).put(engine_v3::v4::library_save_receipt),
        )
        .route(
            "/v4/profiles/:id/library/:kind/:item",
            delete(engine_v3::v4::library_remove_receipt),
        )
        .route("/v4/profiles/:id/history", get(engine_v3::v4::history_list))
        .route(
            "/v4/profiles/:id/playback/:session/state",
            axum::routing::put(engine_v3::v4::playback_state),
        )
        .route(
            "/v4/profiles/:id/settings/summary",
            get(engine_v3::v4::settings_summary),
        )
        .fallback(|| async { ApiError(StatusCode::NOT_FOUND, "API route not found".into()) })
        .route_layer(middleware::from_fn_with_state(
            app.clone(),
            authorize_resources,
        ))
        .route("/v4/boot", post(engine_v3::v4::boot))
        .route("/v4/home-screen", post(engine_v3::home_screen::ask))
        .merge(auth::router())
        .route_layer(middleware::from_fn_with_state(
            app.clone(),
            auth::authenticate,
        ))
        .route_layer(middleware::from_fn(gateway::diagnostics::matched_route))
        .layer(middleware::from_fn(json_errors))
        .layer(middleware::map_response(private_api_response))
        .layer(middleware::from_fn_with_state(app.clone(), images::negotiate))
        .layer(api_compression())
        .layer(middleware::from_fn(gateway::playback::control_deadline))
        .layer(middleware::from_fn(gateway::diagnostics::observe))
        .layer(packaged_tv_cors());
    let app_links = app.android_app.as_deref().map(android_links::AndroidApp::statements);
    let mut r = Router::new()
        .route("/api/images/clearlogo/v1/:id", get(images::clearlogo).options(images::options))
        .route("/api/images/clearlogo/v2/:id", get(images::clearlogo).options(images::options))
        .route("/api/avatars/:version/:file", get(auth::avatar_image))
        .route(
            "/api/cast/artwork/:id/:slot",
            get(gateway::playback::cast::artwork),
        )
        .route(
            "/cast/receiver",
            get(|| async { axum::response::Redirect::permanent(gateway::playback::cast::RECEIVER_PATH) }),
        )
        .route("/cast/receiver/", get(cast_receiver::index))
        .route("/cast/receiver/:asset", get(cast_receiver::asset))
        .route(
            "/api/images/simkl/:folder/*asset",
            get(images::get).options(images::options),
        )
        .route(
            "/api/images/live/:digest",
            get(images::live).options(images::options),
        )
        .nest("/api", api)
        .route(
            "/api/addons/configure/:ticket",
            get(addon::http_v2::configure),
        )
        .route(
            "/api/simkl/callback",
            get(simkl::callback).layer(middleware::map_response(private_api_response)),
        )
        .route(
            "/api/health",
            get(|| async {
                axum::Json(json!({"status":"ok","version":env!("CARGO_PKG_VERSION")}))
            }),
        )
        .layer(axum::extract::DefaultBodyLimit::max(64 * 1024))
        .with_state(app);
    r = r.route(
        "/.well-known/assetlinks.json",
        get(move || {
            let body = app_links.clone();
            async move { android_links::response(body) }
        }),
    );
    r = r
        .route("/privacy", get(privacy_page))
        .route("/terms", get(terms_page));
    if let Some(path) = tv_dashboard {
        let root_index = path.join("index.html");
        let web: Router = Router::new()
            .fallback_service(
                tower_http::services::ServeDir::new(&path)
                    .precompressed_br()
                    .precompressed_gzip(),
            )
            .layer(middleware::from_fn_with_state(
                root_index.clone(),
                spa_fallback,
            ))
            .layer(middleware::from_fn(web_asset_cache))
            .layer(web_compression());
        r = r
            .route(
                "/",
                get(move || dashboard_entry(root_index.clone())).layer(web_compression()),
            )
            .fallback_service(web);
    } else {
        r = r.route(
            "/",
            get(|| async {
                (
                    StatusCode::OK,
                    [(header::CACHE_CONTROL, "no-store")],
                    "VIPTV server",
                )
            }),
        );
    }
    r
}
fn html_page(body: impl IntoResponse) -> Response {
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        body,
    )
        .into_response()
}
async fn privacy_page() -> Response {
    html_page(
        r#"<!DOCTYPE html><html lang="en"><head><meta charset="utf-8"><title>VIPTV Privacy Policy</title><meta name="viewport" content="width=device-width,initial-scale=1"><style>body{font-family:system-ui,sans-serif;max-width:640px;margin:40px auto;padding:0 20px;line-height:1.6;color:#e0e0e0;background:#101112}h1{color:#fff}a{color:#90a0ff}</style></head><body><h1>Privacy Policy</h1><p>VIPTV is a private streaming application. We do not collect, store, or share personal information beyond what is strictly necessary to provide the service.</p><p>Account credentials are stored securely and are never shared with third parties. Playback sessions are ephemeral and not logged.</p><p>For questions, contact vynxcai@gmail.com.</p><p><a href="/">Back to VIPTV</a></p></body></html>"#,
    )
}

async fn terms_page() -> Response {
    html_page(
        r#"<!DOCTYPE html><html lang="en"><head><meta charset="utf-8"><title>VIPTV Terms of Use</title><meta name="viewport" content="width=device-width,initial-scale=1"><style>body{font-family:system-ui,sans-serif;max-width:640px;margin:40px auto;padding:0 20px;line-height:1.6;color:#e0e0e0;background:#101112}h1{color:#fff}a{color:#90a0ff}</style></head><body><h1>Terms of Use</h1><p>VIPTV is provided as-is for personal, non-commercial use. Users are responsible for their own content and streaming sources.</p><p>The service is for authorized users only. Unauthorized access or redistribution is prohibited.</p><p>We reserve the right to modify or discontinue the service at any time.</p><p><a href="/">Back to VIPTV</a></p></body></html>"#,
    )
}

const MAX_INDEX_BYTES: usize = 2 * 1024 * 1024;

fn looks_like_asset(path: &str) -> bool {
    let path = path.split(['?', '#']).next().unwrap_or(path);
    let name = path.rsplit('/').next().unwrap_or(path);
    if name.contains('.') || (name.len() >= 20 && name.bytes().all(|byte| byte.is_ascii_hexdigit()))
    {
        return true;
    }
    path.trim_start_matches('/').split('/').any(|segment| {
        matches!(
            segment,
            "assets" | "composeResources" | "static" | "fonts" | "images" | "media" | "wasm"
        )
    })
}

async fn spa_fallback(State(index): State<PathBuf>, request: Request, next: Next) -> Response {
    let path = request.uri().path().to_owned();
    let asset = looks_like_asset(&path);
    let response = next.run(request).await;
    if response.status() != StatusCode::NOT_FOUND || asset {
        return response;
    }
    // The root may serve one app (the KMP web bundle) and the TV client under
    // `/tv/`. Unmatched `/tv/*` browser paths belong to the latter, so use its
    // index when it exists; everything else keeps the root index.
    let tv_index = index.parent().map(|root| root.join("tv").join("index.html"));
    let fallback = match (&tv_index, path.starts_with("/tv/")) {
        (Some(tv), true) if tokio::fs::metadata(tv).await.is_ok() => tv.as_path(),
        _ => index.as_path(),
    };
    match tokio::fs::read(fallback).await {
        Ok(bytes) if !bytes.is_empty() && bytes.len() <= MAX_INDEX_BYTES => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
            bytes,
        )
            .into_response(),
        Ok(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            [(header::CACHE_CONTROL, "no-store")],
            "Viewing app entry is empty or exceeds 2 MiB",
        )
            .into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            [(header::CACHE_CONTROL, "no-store")],
            "Viewing app entry unavailable",
        )
            .into_response(),
    }
}

async fn dashboard_entry(path: PathBuf) -> Response {
    match tokio::fs::read(path).await {
        Ok(bytes) if !bytes.is_empty() && bytes.len() <= MAX_INDEX_BYTES => html_page(bytes),
        Ok(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            [(header::CACHE_CONTROL, "no-store")],
            "Dashboard entry is empty or exceeds 2 MiB",
        )
            .into_response(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (
            StatusCode::NOT_FOUND,
            [(header::CACHE_CONTROL, "no-store")],
            "Dashboard entry not found",
        )
            .into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            [(header::CACHE_CONTROL, "no-store")],
            "Dashboard entry unavailable",
        )
            .into_response(),
    }
}

pub fn validate_tv_dist(dist: &std::path::Path) -> Result<(), String> {
    if !dist.is_dir() {
        return Err(format!("{} is not a directory", dist.display()));
    }
    let index = dist.join("index.html");
    let html = std::fs::read(&index).map_err(|error| format!("{}: {error}", index.display()))?;
    if html.is_empty() {
        return Err(format!("{} is empty", index.display()));
    }
    if html.len() > MAX_INDEX_BYTES {
        return Err(format!("{} exceeds {MAX_INDEX_BYTES} bytes", index.display()));
    }
    for reference in referenced_assets(&String::from_utf8_lossy(&html)) {
        let Some(relative) = local_asset_path(&reference) else {
            continue;
        };
        let asset = dist.join(&relative);
        let metadata = std::fs::metadata(&asset)
            .map_err(|error| format!("{}: {error}", asset.display()))?;
        if !metadata.is_file() {
            return Err(format!("{} is not a file", asset.display()));
        }
        if metadata.len() == 0 {
            return Err(format!("{} is empty", asset.display()));
        }
    }
    Ok(())
}

fn referenced_assets(html: &str) -> Vec<String> {
    let mut references = Vec::new();
    let mut rest = html;
    while let Some(open) = rest.find('<') {
        let tag_start = open + 1;
        let Some(close) = rest[tag_start..].find('>') else {
            break;
        };
        let tag = &rest[tag_start..tag_start + close];
        rest = &rest[tag_start + close + 1..];
        let name = tag
            .split(|c: char| c.is_whitespace() || c == '/')
            .next()
            .unwrap_or_default();
        if name.eq_ignore_ascii_case("script") {
            references.extend(attribute(tag, "src"));
        } else if name.eq_ignore_ascii_case("link") {
            let rel = attribute(tag, "rel").unwrap_or_default().to_ascii_lowercase();
            if matches!(rel.as_str(), "stylesheet" | "modulepreload" | "preload") {
                references.extend(attribute(tag, "href"));
            }
        }
    }
    references
}

fn attribute(tag: &str, name: &str) -> Option<String> {
    let mut rest = tag;
    while let Some(position) = rest.find(name) {
        let end = position + name.len();
        let before = rest[..position].chars().next_back();
        let after = rest[end..].chars().next();
        let bounded = before.is_none_or(|c| !attribute_name_char(c))
            && after.is_none_or(|c| !attribute_name_char(c));
        if bounded {
            let tail = rest[end..].trim_start();
            if let Some(tail) = tail.strip_prefix('=') {
                let tail = tail.trim_start();
                let quote = tail.chars().next().filter(|c| *c == '"' || *c == '\'');
                let value = match quote {
                    Some(quote) => tail[1..].split(quote).next().unwrap_or_default(),
                    None => tail
                        .split(|c: char| c.is_whitespace() || c == '>')
                        .next()
                        .unwrap_or_default(),
                };
                return Some(value.to_string());
            }
        }
        rest = &rest[end..];
    }
    None
}

fn attribute_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == ':'
}

fn local_asset_path(reference: &str) -> Option<PathBuf> {
    let reference = reference.trim();
    if reference.is_empty()
        || reference.starts_with('#')
        || reference.starts_with("//")
        || reference.contains("://")
        || reference.starts_with("data:")
        || reference.starts_with("blob:")
        || reference.starts_with("mailto:")
    {
        return None;
    }
    let path = reference
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .trim_start_matches('/');
    let path = std::path::Path::new(path);
    if path.as_os_str().is_empty()
        || path
            .components()
            .any(|component| !matches!(component, std::path::Component::Normal(_)))
    {
        return None;
    }
    Some(path.to_path_buf())
}

#[cfg(test)]
mod tv_web_mount_tests {
    use super::*;
    use tower::ServiceExt;
    async fn web_request(app:&Router,path:&str)->Response {
        app.clone().oneshot(axum::http::Request::builder().uri(path).body(axum::body::Body::empty()).unwrap()).await.unwrap()
    }
    #[tokio::test]
    async fn optional_tv_mount_preserves_root_dashboard_api_and_deep_links() {
        let root=tempfile::tempdir().unwrap();let tv=tempfile::tempdir().unwrap();let dashboard=tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("index.html"),"KMP root").unwrap();
        let app=router_with_viewers(crate::auth_integration_tests::fixture(),Some(root.path().into()));
        for (path,expected) in [("/","KMP root"),("/device","KMP root")] {
            let response=app.clone().oneshot(axum::http::Request::builder().uri(path).body(axum::body::Body::empty()).unwrap()).await.unwrap();
            assert_eq!(response.status(),StatusCode::OK,"{path}");
            let bytes=axum::body::to_bytes(response.into_body(),1024).await.unwrap();assert_eq!(&bytes[..],expected.as_bytes(),"{path}");
        }
        let response=app.oneshot(axum::http::Request::builder().uri("/api/health").body(axum::body::Body::empty()).unwrap()).await.unwrap();assert_eq!(response.status(),StatusCode::OK);
    }
    #[tokio::test]
    async fn tv_mount_answers_client_routes_with_the_shell_and_assets_with_themselves() {
        const SHELL:&str="<!doctype html><div id=\"viptv-ui-layer\"></div>";
        let web=tempfile::tempdir().unwrap();
        std::fs::create_dir(web.path().join("composeResources")).unwrap();
        std::fs::write(web.path().join("index.html"),SHELL).unwrap();
        std::fs::write(web.path().join("composeApp.js"),"startApp()").unwrap();
        std::fs::write(web.path().join("819d242a46ca39e513ca.wasm"),"wasm").unwrap();
        std::fs::write(web.path().join("composeResources/avatar.png"),"png").unwrap();
        let app=router_with_viewers(crate::auth_integration_tests::fixture(),Some(web.path().into()));
        for path in ["/","/device","/device?code=12345678","/tv/show/123","/tv/show/123?season=2","/device/"] {
            let response=web_request(&app,path).await;
            assert_eq!(response.status(),StatusCode::OK,"{path}");
            assert!(response.headers()[header::CONTENT_TYPE].to_str().unwrap().starts_with("text/html"),"{path}");
            let bytes=axum::body::to_bytes(response.into_body(),4096).await.unwrap();
            assert_eq!(&bytes[..],SHELL.as_bytes(),"{path}");
        }
        for (path,content_type,body) in [
            ("/composeApp.js","text/javascript","startApp()"),
            ("/819d242a46ca39e513ca.wasm","application/wasm","wasm"),
            ("/composeResources/avatar.png","image/png","png"),
        ] {
            let response=web_request(&app,path).await;
            assert_eq!(response.status(),StatusCode::OK,"{path}");
            assert_eq!(response.headers()[header::CONTENT_TYPE],content_type,"{path}");
            let bytes=axum::body::to_bytes(response.into_body(),4096).await.unwrap();
            assert_eq!(&bytes[..],body.as_bytes(),"{path}");
        }
    }
    #[tokio::test]
    async fn tv_mount_revalidates_shell_files_and_immutably_caches_hashed_assets() {
        let web=tempfile::tempdir().unwrap();
        for name in ["index.html","composeApp.js","composeApp.js.map","819d242a46ca39e513ca.wasm","819d242a46ca39e513c.js"] {
            std::fs::write(web.path().join(name),name).unwrap();
        }
        let app=router_with_viewers(crate::auth_integration_tests::fixture(),Some(web.path().into()));
        for (path,cache) in [
            ("/","no-store"),
            ("/composeApp.js","no-cache"),
            ("/composeApp.js.map","no-cache"),
            ("/device","no-cache"),
            ("/819d242a46ca39e513c.js","no-cache"),
            ("/819d242a46ca39e513ca.wasm","public, max-age=31536000, immutable"),
        ] {
            let response=app.clone().oneshot(axum::http::Request::builder().uri(path).body(axum::body::Body::empty()).unwrap()).await.unwrap();
            assert_eq!(response.status(),StatusCode::OK,"{path}");
            assert_eq!(response.headers()[header::CACHE_CONTROL],cache,"{path}");
        }
    }
    #[tokio::test]
    async fn tv_mount_answers_missing_assets_with_404_and_extension_less_routes_with_the_shell() {
        const SHELL:&str="<!doctype html><div id=\"viptv-ui-layer\"></div>";
        let web=tempfile::tempdir().unwrap();
        std::fs::write(web.path().join("index.html"),SHELL).unwrap();
        std::fs::write(web.path().join("composeApp.js"),"startApp()").unwrap();
        let app=router_with_viewers(crate::auth_integration_tests::fixture(),Some(web.path().into()));
        for path in ["/tv/assets/main-ABC123.js","/composeApp.js.map","/assets/app.css","/819d242a46ca39e513ca","/composeResources/missing.png"] {
            let response=web_request(&app,path).await;
            assert_eq!(response.status(),StatusCode::NOT_FOUND,"{path}");
            assert_ne!(response.headers().get(header::CONTENT_TYPE).and_then(|value|value.to_str().ok()),Some("text/html; charset=utf-8"),"{path}");
        }
        for path in ["/device","/device?code=12345678","/tv/show/123"] {
            let response=web_request(&app,path).await;
            assert_eq!(response.status(),StatusCode::OK,"{path}");
            let bytes=axum::body::to_bytes(response.into_body(),4096).await.unwrap();
            assert_eq!(&bytes[..],SHELL.as_bytes(),"{path}");
        }
    }
    #[tokio::test]
    async fn tv_mount_serves_assets_with_their_content_types() {
        let web=tempfile::tempdir().unwrap();
        std::fs::write(web.path().join("index.html"),"shell").unwrap();
        for (name,body) in [("app.css","body{}"),("app.mjs","export {}"),("app.js.map","{}"),("font.woff2","font"),("data.json","{}")] {
            std::fs::write(web.path().join(name),body).unwrap();
        }
        let app=router_with_viewers(crate::auth_integration_tests::fixture(),Some(web.path().into()));
        for (path,content_type) in [("/app.css","text/css"),("/app.mjs","application/javascript"),("/app.js.map","text/plain"),("/font.woff2","font/woff2"),("/data.json","application/json")] {
            let response=web_request(&app,path).await;
            assert_eq!(response.status(),StatusCode::OK,"{path}");
            assert_eq!(response.headers()[header::CONTENT_TYPE],content_type,"{path}");
        }
    }
    async fn encoded_request(app:&Router,path:&str,headers:&[(&str,&str)])->Response {
        let mut request=axum::http::Request::builder().uri(path);
        for (name,value) in headers { request=request.header(*name,*value); }
        app.clone().oneshot(request.body(axum::body::Body::empty()).unwrap()).await.unwrap()
    }
    fn decode(encoding:Option<&str>,bytes:&[u8])->Vec<u8> {
        use std::io::Read;
        let mut out=Vec::new();
        match encoding {
            Some("br")=>{brotli::Decompressor::new(bytes,4096).read_to_end(&mut out).unwrap();}
            Some("gzip")=>{flate2::read::GzDecoder::new(bytes).read_to_end(&mut out).unwrap();}
            None=>out.extend_from_slice(bytes),
            Some(other)=>panic!("unexpected encoding {other}"),
        }
        out
    }
    fn web_bundle()->(tempfile::TempDir,Vec<(&'static str,&'static str,&'static str,Vec<u8>)>) {
        let web=tempfile::tempdir().unwrap();
        let shell=format!("<!doctype html><div id=\"viptv-ui-layer\"></div>{}","<script></script>".repeat(200)).into_bytes();
        let js="function startApp(){return 1}\n".repeat(400).into_bytes();
        let wasm=[b"\0asm\x01\0\0\0".as_slice(),&[7u8;8192]].concat();
        let css="body{margin:0}\n".repeat(300).into_bytes();
        let svg=format!("<svg xmlns=\"http://www.w3.org/2000/svg\">{}</svg>","<rect/>".repeat(300)).into_bytes();
        let json="{\"name\":\"VIPTV\"}".repeat(200).into_bytes();
        for (name,body) in [("index.html",&shell),("composeApp.js",&js),("819d242a46ca39e513ca.wasm",&wasm),("app.css",&css),("logo.svg",&svg),("manifest.json",&json)] {
            std::fs::write(web.path().join(name),body).unwrap();
        }
        let assets=vec![
            ("/","text/html; charset=utf-8","no-store",shell.clone()),
            ("/device","text/html; charset=utf-8","no-cache",shell),
            ("/composeApp.js","text/javascript","no-cache",js),
            ("/819d242a46ca39e513ca.wasm","application/wasm","public, max-age=31536000, immutable",wasm),
            ("/app.css","text/css","no-cache",css),
            ("/logo.svg","image/svg+xml","no-cache",svg),
            ("/manifest.json","application/json","no-cache",json),
        ];
        (web,assets)
    }
    #[tokio::test]
    async fn tv_mount_compresses_web_assets_for_clients_that_accept_it() {
        let (web,assets)=web_bundle();
        let app=router_with_viewers(crate::auth_integration_tests::fixture(),Some(web.path().into()));
        for (accept,expected) in [("br, gzip","br"),("gzip","gzip"),("gzip;q=1.0, br;q=0.5","gzip")] {
            for (path,content_type,cache,body) in &assets {
                let response=encoded_request(&app,path,&[("accept-encoding",accept)]).await;
                assert_eq!(response.status(),StatusCode::OK,"{path} {accept}");
                let headers=response.headers().clone();
                assert_eq!(headers[header::CONTENT_ENCODING],*expected,"{path} {accept}");
                assert!(headers.get_all(header::VARY).iter().any(|v|v.to_str().unwrap().to_ascii_lowercase().contains("accept-encoding")),"{path} {accept}");
                assert_eq!(headers[header::CONTENT_TYPE],*content_type,"{path} {accept}");
                assert_eq!(headers[header::CACHE_CONTROL],*cache,"{path} {accept}");
                let bytes=axum::body::to_bytes(response.into_body(),1<<20).await.unwrap();
                assert!(bytes.len()<body.len()/2,"{path} {accept}: {} of {}",bytes.len(),body.len());
                assert_eq!(&decode(Some(expected),&bytes),body,"{path} {accept}");
            }
        }
    }
    #[tokio::test]
    async fn tv_mount_serves_identity_bytes_without_accept_encoding() {
        let (web,assets)=web_bundle();
        let app=router_with_viewers(crate::auth_integration_tests::fixture(),Some(web.path().into()));
        for headers in [&[][..],&[("accept-encoding","identity")][..]] {
            for (path,content_type,cache,body) in &assets {
                let response=encoded_request(&app,path,headers).await;
                assert_eq!(response.status(),StatusCode::OK,"{path}");
                assert!(response.headers().get(header::CONTENT_ENCODING).is_none(),"{path}");
                assert_eq!(response.headers()[header::CONTENT_TYPE],*content_type,"{path}");
                assert_eq!(response.headers()[header::CACHE_CONTROL],*cache,"{path}");
                let bytes=axum::body::to_bytes(response.into_body(),1<<20).await.unwrap();
                assert_eq!(&bytes[..],&body[..],"{path}");
            }
        }
    }
    #[tokio::test]
    async fn tv_mount_prefers_precompressed_siblings() {
        let (web,assets)=web_bundle();
        let wasm=&assets.iter().find(|asset|asset.0.ends_with(".wasm")).unwrap().3;
        let mut packed=Vec::new();
        brotli::BrotliCompress(&mut &wasm[..],&mut packed,&brotli::enc::BrotliEncoderParams{quality:11,..Default::default()}).unwrap();
        std::fs::write(web.path().join("819d242a46ca39e513ca.wasm.br"),&packed).unwrap();
        let app=router_with_viewers(crate::auth_integration_tests::fixture(),Some(web.path().into()));
        let response=encoded_request(&app,"/819d242a46ca39e513ca.wasm",&[("accept-encoding","br, gzip")]).await;
        assert_eq!(response.status(),StatusCode::OK);
        assert_eq!(response.headers()[header::CONTENT_ENCODING],"br");
        assert_eq!(response.headers()[header::CONTENT_TYPE],"application/wasm");
        assert_eq!(response.headers()[header::CACHE_CONTROL],"public, max-age=31536000, immutable");
        assert!(response.headers().get_all(header::VARY).iter().any(|v|v.to_str().unwrap().to_ascii_lowercase().contains("accept-encoding")));
        let bytes=axum::body::to_bytes(response.into_body(),1<<20).await.unwrap();
        assert_eq!(&bytes[..],&packed[..]);
    }
    #[tokio::test]
    async fn tv_mount_leaves_ranges_binary_media_and_api_uncompressed() {
        let (web,_)=web_bundle();
        std::fs::write(web.path().join("poster.png"),[9u8;4096]).unwrap();
        std::fs::write(web.path().join("font.woff2"),[9u8;4096]).unwrap();
        std::fs::write(web.path().join("clip.mp4"),[9u8;4096]).unwrap();
        let app=router_with_viewers(crate::auth_integration_tests::fixture(),Some(web.path().into()));
        let accept=("accept-encoding","br, gzip");
        let response=encoded_request(&app,"/819d242a46ca39e513ca.wasm",&[accept,("range","bytes=0-7")]).await;
        assert_eq!(response.status(),StatusCode::PARTIAL_CONTENT);
        assert!(response.headers().get(header::CONTENT_ENCODING).is_none());
        let bytes=axum::body::to_bytes(response.into_body(),1024).await.unwrap();
        assert_eq!(&bytes[..],b"\0asm\x01\0\0\0");
        for path in ["/poster.png","/font.woff2","/clip.mp4","/api/health","/api/images/clearlogo/v1/1","/privacy"] {
            let response=encoded_request(&app,path,&[accept]).await;
            assert!(response.headers().get(header::CONTENT_ENCODING).is_none(),"{path}");
        }
    }
    #[tokio::test]
    async fn tv_mount_does_not_serve_a_zero_byte_entry_as_the_shell() {
        let web=tempfile::tempdir().unwrap();
        std::fs::write(web.path().join("index.html"),"").unwrap();
        let app=router_with_viewers(crate::auth_integration_tests::fixture(),Some(web.path().into()));
        for path in ["/","/device"] {
            let response=web_request(&app,path).await;
            assert_eq!(response.status(),StatusCode::INTERNAL_SERVER_ERROR,"{path}");
        }
    }
    #[test]
    fn tv_dist_validation_requires_a_non_empty_entry_and_its_referenced_assets() {
        const SHELL:&str="<!doctype html><html><head><link rel=\"stylesheet\" href=\"assets/app.css\"><script src=\"composeApp.js\"></script><link rel=\"modulepreload\" href=\"app.wasm\"><link rel=\"icon\" href=\"missing.ico\"><script src=\"https://cdn.example/app.js\"></script><link href=\"data:text/css,\"><script src=\"../outside.js\"></script></head><body></body></html>";
        let web=tempfile::tempdir().unwrap();
        std::fs::create_dir(web.path().join("assets")).unwrap();
        std::fs::write(web.path().join("assets/app.css"),"body{}").unwrap();
        std::fs::write(web.path().join("app.wasm"),"wasm").unwrap();
        std::fs::write(web.path().join("index.html"),SHELL).unwrap();
        assert!(validate_tv_dist(web.path()).unwrap_err().contains("composeApp.js"));
        std::fs::write(web.path().join("composeApp.js"),"").unwrap();
        assert!(validate_tv_dist(web.path()).unwrap_err().contains("composeApp.js"));
        std::fs::write(web.path().join("composeApp.js"),"startApp()").unwrap();
        validate_tv_dist(web.path()).unwrap();
        std::fs::remove_file(web.path().join("assets/app.css")).unwrap();
        assert!(validate_tv_dist(web.path()).unwrap_err().contains("app.css"));
        std::fs::write(web.path().join("assets/app.css"),"").unwrap();
        assert!(validate_tv_dist(web.path()).unwrap_err().contains("app.css"));
        std::fs::write(web.path().join("assets/app.css"),"body{}").unwrap();
        std::fs::remove_file(web.path().join("app.wasm")).unwrap();
        assert!(validate_tv_dist(web.path()).unwrap_err().contains("app.wasm"));
        std::fs::write(web.path().join("app.wasm"),"wasm").unwrap();
        validate_tv_dist(web.path()).unwrap();
        std::fs::remove_file(web.path().join("index.html")).unwrap();
        assert!(validate_tv_dist(web.path()).unwrap_err().contains("index.html"));
        std::fs::write(web.path().join("index.html"),"").unwrap();
        assert!(validate_tv_dist(web.path()).unwrap_err().contains("is empty"));
    }
}
