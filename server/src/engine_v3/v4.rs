use super::*;
use axum::http::{HeaderMap, HeaderValue};
use viptv_engine::{
    continuation::{ContinuationPage, ContinuationStatus},
    origin::MetadataOrigin,
    presentation::{Card, HomeRow},
};

// ---------------------------------------------------------------------------
// Wire Compaction Helpers (Hoisted `origins` Table + Zero `card.view` Bloat)
// ---------------------------------------------------------------------------

#[derive(Default)]
pub(crate) struct OriginTable {
    entries: Vec<MetadataOrigin>,
    index: HashMap<String, usize>,
}

impl OriginTable {
    pub(crate) fn intern(&mut self, origin: &MetadataOrigin) -> usize {
        let key = format!(
            "{}\0{}\0{}",
            origin.provider_id,
            origin.connection_id.as_deref().unwrap_or(""),
            origin.incarnation.as_deref().unwrap_or("")
        );
        if let Some(&idx) = self.index.get(&key) {
            return idx;
        }
        let idx = self.entries.len();
        self.entries.push(origin.clone());
        self.index.insert(key, idx);
        idx
    }

    pub(crate) fn into_json(self) -> Value {
        Value::Array(
            self.entries
                .into_iter()
                .map(|o| {
                    json!({
                        "provider_id": o.provider_id,
                        "connection_id": o.connection_id,
                        "incarnation": o.incarnation,
                    })
                })
                .collect(),
        )
    }
}

#[derive(Clone, Copy)]
pub(crate) struct CardProjection {
    pub(crate) include_teaser: bool,
    pub(crate) include_landscape: bool,
    pub(crate) include_logo: bool,
    pub(crate) include_detail_meta: bool,
    pub(crate) omit_parent_identity: bool,
}

impl CardProjection {
    pub(crate) fn for_home_row(row_id: &str, client: &str) -> Self {
        let tv_like = matches!(client, "tv" | "web");
        let landscape_row = row_id == "continue";
        Self {
            include_teaser: tv_like,
            include_landscape: landscape_row || tv_like,
            include_logo: landscape_row || tv_like,
            include_detail_meta: false,
            omit_parent_identity: false,
        }
    }

    pub(crate) fn hero() -> Self {
        Self {
            include_teaser: true,
            include_landscape: true,
            include_logo: true,
            include_detail_meta: false,
            omit_parent_identity: false,
        }
    }

    pub(crate) fn grid() -> Self {
        Self {
            include_teaser: false,
            include_landscape: false,
            include_logo: false,
            include_detail_meta: false,
            omit_parent_identity: false,
        }
    }

    pub(crate) fn detail_item() -> Self {
        Self {
            include_teaser: false,
            include_landscape: true,
            include_logo: true,
            include_detail_meta: true,
            omit_parent_identity: false,
        }
    }

    pub(crate) fn episode() -> Self {
        Self {
            include_teaser: false,
            include_landscape: true,
            include_logo: false,
            include_detail_meta: true,
            omit_parent_identity: true,
        }
    }
}

fn truncate_teaser(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_owned();
    }
    let mut out: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
    if let Some(pos) = out.rfind(' ') {
        if pos > max_chars / 2 {
            out.truncate(pos);
        }
    }
    out.push('…');
    out
}

fn compact_identity(id: &viptv_engine::identity::MediaIdentity) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert("id".into(), json!(id.id));
    obj.insert("kind".into(), json!(id.kind));
    if !id.ids.is_empty() {
        obj.insert(
            "ids".into(),
            Value::Array(
                id.ids
                    .iter()
                    .map(|ext| json!({"namespace": ext.namespace, "value": ext.value}))
                    .collect(),
            ),
        );
    }
    if let Some(ep) = &id.episode {
        let mut e = serde_json::Map::new();
        e.insert("order".into(), json!(ep.order));
        if let Some(s) = ep.season {
            e.insert("season".into(), json!(s));
        }
        e.insert("episode".into(), json!(ep.episode));
        obj.insert("episode".into(), Value::Object(e));
    }
    if let Some(ed) = &id.edition {
        if !ed.is_empty() {
            obj.insert("edition".into(), json!(ed));
        }
    }
    Value::Object(obj)
}

pub(crate) fn compact_card(
    card: &Card,
    origins: &mut OriginTable,
    proj: CardProjection,
    preview_action: Option<&str>,
    resume_position_millis: Option<u64>,
    next_episode: Option<&Value>,
) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert("identity".into(), compact_identity(&card.identity));
    obj.insert("provider_id".into(), json!(card.provider_id));
    obj.insert("title".into(), json!(card.title));

    if let Some(sub) = card.subtitle.as_deref().filter(|s| !s.is_empty()) {
        obj.insert("subtitle".into(), json!(sub));
    }
    if proj.include_detail_meta {
        if let Some(desc) = card.description.as_deref().filter(|s| !s.is_empty()) {
            obj.insert("description".into(), json!(desc));
        }
    } else if proj.include_teaser {
        if let Some(desc) = card.description.as_deref().filter(|s| !s.is_empty()) {
            obj.insert("description".into(), json!(truncate_teaser(desc, 220)));
        }
    }
    if let Some(poster) = card.poster.as_deref().filter(|s| !s.is_empty()) {
        obj.insert("poster".into(), json!(poster));
    }
    if proj.include_landscape {
        if let Some(land) = card.landscape.as_deref().filter(|s| !s.is_empty()) {
            obj.insert("landscape".into(), json!(land));
            if !proj.omit_parent_identity {
                if let Some(background) = art::show_background(card).filter(|b| b != land) {
                    obj.insert("background".into(), json!(background));
                }
            }
        }
    }
    if proj.include_logo {
        if let Some(logo) = card.logo.as_deref().filter(|s| !s.is_empty()) {
            obj.insert("logo".into(), json!(logo));
        }
    }
    if let Some(progress) = card.progress.filter(|p| *p > 0.0) {
        obj.insert("progress".into(), json!(progress));
    }
    if !card.badges.is_empty() {
        obj.insert("badges".into(), json!(card.badges));
    }
    if !proj.omit_parent_identity {
        if let Some(parent) = &card.parent_identity {
            obj.insert("parent_identity".into(), compact_identity(parent));
        }
    }
    if let Some(cat) = card.category.as_deref().filter(|s| !s.is_empty()) {
        obj.insert("category".into(), json!(cat));
    }
    if let Some(meta) = &card.metadata {
        let mut m = serde_json::Map::new();
        if let Some(y) = meta.year {
            m.insert("year".into(), json!(y));
        }
        if let Some(rt) = meta.runtime_minutes {
            m.insert("runtime_minutes".into(), json!(rt));
        }
        if !meta.genres.is_empty() {
            let cap = if proj.include_detail_meta { 16 } else { 3 };
            let genres: Vec<&String> = meta.genres.iter().take(cap).collect();
            m.insert("genres".into(), json!(genres));
        }
        if let Some(r) = meta.rating {
            m.insert("rating".into(), json!(r));
        }
        if let Some(cert) = meta.certification.as_deref().filter(|s| !s.is_empty()) {
            m.insert("certification".into(), json!(cert));
        }
        if proj.include_detail_meta {
            if let Some(votes) = meta.rating_votes {
                m.insert("rating_votes".into(), json!(votes));
            }
            if !meta.alternate_titles.is_empty() {
                m.insert("alternate_titles".into(), json!(meta.alternate_titles));
            }
            if !meta.cast.is_empty() {
                m.insert("cast".into(), json!(meta.cast));
            }
        }
        if !m.is_empty() {
            obj.insert("metadata".into(), Value::Object(m));
        }
    }
    if let Some(added) = card.added_at_millis {
        obj.insert("added_at_millis".into(), json!(added));
    }
    if let Some(rel) = card.released_at_millis {
        obj.insert("released_at_millis".into(), json!(rel));
    }
    if let Some(rel_date) = card.released_at_date.as_deref().filter(|s| !s.is_empty()) {
        obj.insert("released_at_date".into(), json!(rel_date));
    }
    if let Some(origin) = &card.metadata_origin {
        let idx = origins.intern(origin);
        obj.insert("o".into(), json!(idx));
    }
    if card.direct_play {
        obj.insert("direct_play".into(), json!(true));
    }
    if let Some(action) = preview_action {
        obj.insert("action".into(), json!(action));
    }
    if let Some(pos) = resume_position_millis.filter(|p| *p > 0) {
        obj.insert("resume_ms".into(), json!(pos));
    }
    if let Some(next_ep) = next_episode.filter(|v| !v.is_null()) {
        obj.insert("next_episode".into(), next_ep.clone());
    }
    Value::Object(obj)
}

/// Compact a raw serialized `Card` JSON value (from endpoints that already produce JSON arrays).
fn compact_card_value(
    value: &Value,
    origins: &mut OriginTable,
    proj: CardProjection,
) -> Value {
    if let Ok(card) = serde_json::from_value::<Card>(value.clone()) {
        compact_card(&card, origins, proj, None, None, None)
    } else {
        let mut cloned = value.clone();
        if let Some(obj) = cloned.as_object_mut() {
            obj.remove("view");
        }
        cloned
    }
}

fn compact_row(
    home: &home::PresentedHome,
    index: usize,
    continuation: Option<&ContinuationPage>,
    origins: &mut OriginTable,
    client: &str,
    card_limit: usize,
) -> Value {
    let row = &home.snapshot.rows[index];
    let previews = home.previews.get(index);
    let proj = CardProjection::for_home_row(&row.id, client);
    let is_continue = row.id == "continue";
    let cards: Vec<Value> = row
        .cards
        .iter()
        .take(card_limit)
        .enumerate()
        .map(|(idx, card)| {
            let preview = previews.and_then(|p| p.get(idx));
            let action = preview
                .and_then(|p| p["action"].as_str())
                .filter(|a| *a == "play");
            let resume_ms = preview.and_then(|p| p["resume_position_millis"].as_u64());
            let next_ep = if is_continue {
                continuation
                    .and_then(|c| c.entries.get(idx))
                    .and_then(|entry| entry.next_episode.as_ref())
                    .and_then(|n| serde_json::to_value(n).ok())
            } else {
                None
            };
            // On continue rows, prefer verified parent background from preview if card.landscape is empty.
            let mut card_ref = card.clone();
            let preview_background = preview.and_then(|p| p["background"].as_str());
            if proj.include_landscape && card_ref.landscape.is_none() {
                card_ref.landscape = preview_background.map(str::to_owned);
            }
            let mut compact = compact_card(
                &card_ref,
                origins,
                proj,
                action,
                resume_ms,
                next_ep.as_ref(),
            );
            if proj.include_landscape && card_ref.identity.episode.is_some() {
                if let Some(background) = preview_background
                    .filter(|b| !b.is_empty() && card_ref.landscape.as_deref() != Some(*b))
                {
                    compact["background"] = json!(background);
                }
            }
            compact
        })
        .collect();
    let mut obj = serde_json::Map::new();
    obj.insert("id".into(), json!(row.id));
    obj.insert("title".into(), json!(row.title));
    obj.insert("provider_id".into(), json!(row.provider_id));
    obj.insert("state".into(), json!(row.state));
    obj.insert("cards".into(), Value::Array(cards));
    if let Some(cursor) = home.next_cursor(index, card_limit) {
        obj.insert("next_cursor".into(), json!(cursor));
    }
    if let Some(msg) = row.message.as_deref() {
        obj.insert("message".into(), json!(msg));
    }
    if let Some(browse) = &row.browse {
        if let Ok(v) = serde_json::to_value(browse) {
            obj.insert("browse".into(), v);
        }
    }
    Value::Object(obj)
}

fn weak_etag(seed: &str) -> String {
    let digest = Sha256::digest(seed.as_bytes());
    format!("W/\"{:x}\"", digest)
}

fn asked_title(page: &catalog::DetailPage) -> String {
    weak_etag(&format!(
        "{:?}:{:?}:{:?}:{:?}",
        page.provider_id, page.addon_id, page.metadata_origin, page.card
    ))
}

fn matches_etag(headers: &HeaderMap, etag: &str) -> bool {
    headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|raw| {
            raw.split(',')
                .map(str::trim)
                .any(|tag| tag == "*" || tag == etag || tag.trim_start_matches("W/") == etag.trim_start_matches("W/"))
        })
}

fn json_with_headers(
    value: Value,
    etag: Option<String>,
    timing: String,
    extra_cookies: Vec<HeaderValue>,
) -> Response {
    let mut response = axum::Json(value).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-cache"),
    );
    if let Some(tag) = etag {
        if let Ok(hv) = HeaderValue::from_str(&tag) {
            headers.insert(header::ETAG, hv);
        }
    }
    if let Ok(hv) = HeaderValue::from_str(&timing) {
        headers.insert(
            axum::http::header::HeaderName::from_static("server-timing"),
            hv,
        );
    }
    for cookie in extra_cookies {
        headers.append(header::SET_COOKIE, cookie);
    }
    response
}

fn not_modified(etag: &str, timing: String) -> Response {
    let mut response = StatusCode::NOT_MODIFIED.into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-cache"),
    );
    if let Ok(hv) = HeaderValue::from_str(etag) {
        headers.insert(header::ETAG, hv);
    }
    if let Ok(hv) = HeaderValue::from_str(&timing) {
        headers.insert(
            axum::http::header::HeaderName::from_static("server-timing"),
            hv,
        );
    }
    response
}

fn compact_controls_json(raw: &Value) -> Value {
    let mut out = raw.clone();
    fn shrink_controls(arr: &mut Value) {
        let Some(controls) = arr.as_array_mut() else {
            return;
        };
        for ctrl in controls {
            if let Some(obj) = ctrl.as_object_mut() {
                if obj.get("minimum").is_some_and(Value::is_null) {
                    obj.remove("minimum");
                }
                if obj.get("maximum").is_some_and(Value::is_null) {
                    obj.remove("maximum");
                }
                if obj.get("maximum_selections").is_some_and(Value::is_null) {
                    obj.remove("maximum_selections");
                }
                if let Some(choices) = obj.get_mut("choices").and_then(Value::as_array_mut) {
                    for choice in choices.iter_mut() {
                        let same = choice
                            .get("value")
                            .and_then(Value::as_str)
                            .zip(choice.get("label").and_then(Value::as_str))
                            .is_some_and(|(v, l)| v == l);
                        if same {
                            if let Some(v) = choice.get("value").cloned() {
                                *choice = v;
                            }
                        }
                    }
                }
            }
        }
    }
    if let Some(c) = out.get_mut("controls") {
        shrink_controls(c);
    }
    if let Some(cats) = out.get_mut("catalogs").and_then(Value::as_array_mut) {
        for cat in cats {
            if let Some(c) = cat.get_mut("controls") {
                shrink_controls(c);
            }
        }
    }
    out
}

async fn load_cached_controls(
    app: &App,
    lease: &ResourceLease,
    profile: i64,
    kind: Option<String>,
) -> Result<(Arc<Value>, String), ApiError> {
    let scoped = app.clone().with_lease(lease.clone());
    let rev_json = revisions::snapshot_fast(&scoped, profile).await?;
    let account_id = lease.principal.account_id().unwrap_or(0);
    let config_rev = rev_json["configuration"]
        .as_str()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let addon_hash = {
        let digest = Sha256::digest(rev_json["addons"].as_str().unwrap_or("").as_bytes());
        u64::from_le_bytes(digest[..8].try_into().unwrap_or([0; 8]))
    };
    let policy_rev = rev_json["policy"]
        .as_str()
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);
    let kind_key = kind.clone().unwrap_or_default();
    let cache_key = (
        account_id,
        profile,
        config_rev,
        addon_hash,
        policy_rev,
        kind_key.clone(),
        String::new(),
    );
    let etag = format!(
        "{:x}",
        Sha256::digest(
            format!("ctrl:{account_id}:{profile}:{config_rev}:{addon_hash}:{policy_rev}:{kind_key}")
                .as_bytes()
        )
    );
    if let Some(hit) = app.caches.get_controls(&cache_key) {
        return Ok((hit, etag));
    }
    let raw = controls::get(
        State(app.clone()),
        Extension(lease.clone()),
        Query(controls::ControlsQuery { kind }),
    )
    .await?
    .0;
    let compact = Arc::new(compact_controls_json(&raw));
    app.caches.put_controls(cache_key, compact.clone());
    Ok((compact, etag))
}

fn discovery_summary_from_controls(ctrl: &Value, controls_etag: impl Into<String>) -> Value {
    let media_types = ctrl["media_types"].clone();
    let available = |capability: &str| {
        ctrl[capability]["availability"].as_str() == Some("Available")
    };
    let calendar_available = available("calendar");
    let discovery_available = available("discovery");
    let search_available = available("search");
    let mut home_genres: Vec<String> = Vec::new();
    if let Some(controls_arr) = ctrl["controls"].as_array() {
        for c in controls_arr {
            if c["id"].as_str() == Some("genre") {
                if let Some(choices) = c["choices"].as_array() {
                    for choice in choices.iter().take(16) {
                        if let Some(s) = choice.as_str() {
                            home_genres.push(s.to_owned());
                        } else if let Some(s) = choice["value"].as_str() {
                            home_genres.push(s.to_owned());
                        }
                    }
                }
            }
        }
    }
    json!({
        "media_types": media_types,
        "calendar_available": calendar_available,
        "discovery_available": discovery_available,
        "search_available": search_available,
        "home_genres": home_genres,
        "movie_controls_etag": controls_etag.into(),
    })
}

async fn build_discovery_summary(
    app: &App,
    lease: &ResourceLease,
    profile: i64,
) -> Result<Value, ApiError> {
    let (ctrl, controls_etag) = load_cached_controls(app, lease, profile, Some("movie".into())).await?;
    Ok(discovery_summary_from_controls(&ctrl, controls_etag))
}

fn membership_to_saved_ids(membership: &Value) -> Vec<String> {
    membership["identities"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let kind = item["kind"].as_str()?;
            let id = item["id"].as_str()?;
            Some(format!("{kind}:{id}"))
        })
        .collect()
}

fn filter_non_empty_rows<'a>(rows: &'a [HomeRow]) -> Vec<(usize, &'a HomeRow)> {
    rows.iter()
        .enumerate()
        .filter(|(_, row)| {
            matches!(row.id.as_str(), "continue" | "favorites") || !row.cards.is_empty()
        })
        .collect()
}

// ---------------------------------------------------------------------------
// 1. POST /api/v4/boot — Single-RTT Cold Start (Inline Refresh + Home Shell)
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
pub(crate) struct BootRequest {
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    known_revisions: Option<HashMap<String, String>>,
    #[serde(default)]
    client: Option<String>,
    #[serde(default)]
    initial_rows: Option<usize>,
    #[serde(default)]
    cards_per_row: Option<usize>,
}

pub(crate) async fn boot(
    State(app): State<App>,
    headers: HeaderMap,
    body: Option<axum::Json<BootRequest>>,
) -> Result<Response, ApiError> {
    let started = Instant::now();
    let req = body.map(|b| b.0).unwrap_or_default();
    let client = req.client.as_deref().unwrap_or("tv").to_owned();
    let initial_rows = req.initial_rows.unwrap_or(4).clamp(1, 20);
    let cards_per_row = req.cards_per_row.unwrap_or(12).clamp(4, 30);

    // Step 1: Authenticate using existing access token/cookie OR rotate refresh token inline.
    let auth_start = Instant::now();
    let mut refreshed_tokens: Option<Value> = None;
    let mut extra_cookies: Vec<HeaderValue> = Vec::new();

    let bearer_tok = auth::bearer(&headers).map(str::to_owned);
    let cookie_tok = auth::cookie(&headers, "viptv_session").map(str::to_owned);
    let active_tok = bearer_tok.clone().or(cookie_tok.clone());
    let from_cookie = bearer_tok.is_none() && cookie_tok.is_some();

    let mut session = if let Some(tok) = active_tok {
        let token_hash = auth::hash(&tok);
        let cached_sess = if app.read_pool.is_pooled() {
            app.caches
                .get_session(&token_hash)
                .filter(|s| !(from_cookie && s.kind != "browser"))
        } else {
            None
        };
        if let Some(hit) = cached_sess {
            Some(hit)
        } else {
            let pool = app.read_pool.clone();
            let th = token_hash.clone();
            let loaded = pool
                .read(move |db| {
                    let s = crate::db_pool::lookup_session_and_lease(db, &th)?;
                    if let Some(ref s) = s {
                        if from_cookie && s.kind != "browser" {
                            return Ok(None);
                        }
                    }
                    Ok(s)
                })
                .await?;
            if let Some(used) = loaded.clone().filter(|s| s.unused_successor.is_some()) {
                let app = app.clone();
                crate::blocking(move || auth::successor_used(&app, &used)).await?;
            }
            if let (true, Some(ref s)) = (app.read_pool.is_pooled(), &loaded) {
                app.caches.put_session(token_hash, s.clone());
            }
            loaded
        }
    } else {
        None
    };

    if session.is_none() {
        let has_native_refresh = req.refresh_token.as_deref().is_some_and(|t| !t.is_empty());
        let has_browser_refresh = auth::cookie(&headers, "viptv_refresh").is_some();
        if has_native_refresh || has_browser_refresh {
            let device = has_native_refresh;
            let allowed = if device { auth::device_origin(&headers) } else { auth::origin(&headers) };
            if let Err(error) = allowed {
                return Ok(auth::auth_error(error));
            }
            let supplied = if device { req.refresh_token.as_deref() } else { auth::cookie(&headers, "viptv_refresh") };
            if let Err(refusal) = auth::limit_renewals(&app, "/v4/boot", supplied.unwrap_or_default()).await {
                return Ok(refusal);
            }
            let rt = req.refresh_token.clone();
            let h_clone = headers.clone();
            let db_arc = app.db.clone();
            let (rotated, cookies_pair, new_session) = tokio::task::spawn_blocking(move || {
                let mut db = db_arc
                    .lock()
                    .map_err(|_| ApiError::from("Database unavailable"))?;
                let (out, cookies_pair) = auth::refresh_for_boot(&mut db, &h_clone, device, rt.as_deref())?;
                let new_access = if device {
                    out["access_token"].as_str().map(str::to_owned)
                } else {
                    cookies_pair.as_ref().map(|(a, _)| a.clone())
                }
                .ok_or_else(auth::unauthorized)?;
                let sess = crate::db_pool::lookup_session_and_lease(&db, &auth::hash(&new_access))?
                    .ok_or_else(auth::unauthorized)?;
                Ok::<_, ApiError>((out, cookies_pair, sess))
            })
            .await
            .map_err(|_| ApiError::from("Auth worker failed"))??;
            if let Some((a, r)) = cookies_pair {
                extra_cookies = auth::session_cookies(&a, &r).into();
            }
            refreshed_tokens = Some(rotated);
            session = Some(new_session);
        }
    }

    let Some(session) = session else {
        return Err(auth::unauthorized());
    };
    auth::record_session_request(
        app.clone(),
        session.session_id.clone(),
        crate::gateway::diagnostics::client(&headers),
    )
    .await;
    if !session.profile_presentation_complete {
        return Err(ApiError(StatusCode::FORBIDDEN, "Forbidden".into()));
    }
    let lease = ResourceLease {
        policy_revision: session.policy_revision,
        principal: session.principal.clone(),
        session_id: Some(session.session_id.clone()),
    };
    let auth_ms = auth_start.elapsed().as_secs_f64() * 1000.0;

    let profile_id = lease.principal.profile_id();
    let scoped = app.clone().with_lease(lease.clone());

    let work_start = Instant::now();
    let revisions_val = match profile_id {
        Some(p) => Some(revisions::snapshot_fast(&scoped, p).await?),
        None => None,
    };

    let known = req.known_revisions.as_ref();
    let rev_changed = |key: &str| -> bool {
        let Some(current) = revisions_val.as_ref().and_then(|r| r[key].as_str()) else {
            return true;
        };
        known
            .and_then(|m| m.get(key))
            .map(String::as_str)
            != Some(current)
    };

    let need_home = profile_id.is_some()
        && (rev_changed("library")
            || rev_changed("configuration")
            || rev_changed("addons")
            || rev_changed("policy")
            || rev_changed("preferences")
            || rev_changed("home"));
    let need_prefs = profile_id.is_some() && rev_changed("preferences");
    let need_profiles = rev_changed("profiles");
    let need_saved = profile_id.is_some() && rev_changed("library");
    let need_discovery = profile_id.is_some()
        && (rev_changed("configuration") || rev_changed("addons") || rev_changed("policy"));
    if let (false, Some(profile)) = (need_home, profile_id) {
        continuation::releases::schedule(&app, &lease, profile);
    }

    // Coalesce concurrent identical v4 boot requests via revision-keyed singleflight snapshot cache!
    if app.read_pool.is_pooled() && refreshed_tokens.is_none() {
        if let (Some(pid), Some(rev)) = (profile_id, revisions_val.as_ref()) {
            let account_id = lease.principal.account_id().unwrap_or(0);
            let mode = if !need_home && !need_prefs && !need_profiles && !need_saved && !need_discovery {
                "delta0"
            } else if need_home && need_prefs && need_profiles && need_saved && need_discovery {
                "full"
            } else {
                ""
            };
            if !mode.is_empty() {
                let sid = lease.session_id.as_deref().unwrap_or("");
                let cache_key = format!(
                    "v4boot:{mode}:a{account_id}:p{pid}:s{sid}:{client}:{initial_rows}:{cards_per_row}:{}:{}:{}:{}:{}:{}",
                    rev["library"], rev["configuration"], rev["addons"], rev["policy"], rev["preferences"], rev["profiles"]
                );
                if let Some(hit) = app.caches.get_snapshot(&cache_key) {
                    let total_ms = started.elapsed().as_secs_f64() * 1000.0;
                    let timing = format!("auth;dur={auth_ms:.1}, cache;dur=0.1, total;dur={total_ms:.1}");
                    return Ok(json_with_headers((*hit).clone(), None, timing, extra_cookies));
                }
                let app_c = app.clone();
                let lease_c = lease.clone();
                let scoped_c = scoped.clone();
                let rev_c = revisions_val.clone();
                let client_c = client.clone();
                let computed = app
                    .caches
                    .get_or_compute_snapshot(cache_key, move || async move {
                        assemble_v4_boot_payload(
                            app_c,
                            lease_c,
                            scoped_c,
                            Some(pid),
                            rev_c,
                            client_c,
                            initial_rows,
                            cards_per_row,
                            need_home,
                            need_prefs,
                            need_profiles,
                            need_saved,
                            need_discovery,
                            None,
                        )
                        .await
                    })
                    .await?;
                let work_ms = work_start.elapsed().as_secs_f64() * 1000.0;
                let total_ms = started.elapsed().as_secs_f64() * 1000.0;
                let timing = format!("auth;dur={auth_ms:.1}, work;dur={work_ms:.1}, total;dur={total_ms:.1}");
                return Ok(json_with_headers((*computed).clone(), None, timing, extra_cookies));
            }
        }
    }

    let payload = assemble_v4_boot_payload(
        app,
        lease,
        scoped,
        profile_id,
        revisions_val,
        client,
        initial_rows,
        cards_per_row,
        need_home,
        need_prefs,
        need_profiles,
        need_saved,
        need_discovery,
        refreshed_tokens,
    )
    .await?;

    let work_ms = work_start.elapsed().as_secs_f64() * 1000.0;
    let total_ms = started.elapsed().as_secs_f64() * 1000.0;
    let timing = format!("auth;dur={auth_ms:.1}, work;dur={work_ms:.1}, total;dur={total_ms:.1}");
    Ok(json_with_headers(payload, None, timing, extra_cookies))
}

#[allow(clippy::too_many_arguments)]
async fn assemble_v4_boot_payload(
    app: App,
    lease: ResourceLease,
    scoped: App,
    profile_id: Option<i64>,
    revisions_val: Option<Value>,
    client: String,
    initial_rows: usize,
    cards_per_row: usize,
    need_home: bool,
    need_prefs: bool,
    need_profiles: bool,
    need_saved: bool,
    need_discovery: bool,
    refreshed_tokens: Option<Value>,
) -> Result<Value, ApiError> {
    // Identity + account_capabilities in one fast read
    let identity_fut = {
        let app = app.clone();
        let principal = lease.principal.clone();
        async move {
            let response = auth::info(
                State(app.clone()),
                OriginalUri("/api/auth/me".parse().expect("valid auth/me uri")),
                Extension(principal.clone()),
            )
            .await?;
            let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                .await
                .map_err(|_| ApiError::from("Identity unavailable"))?;
            let mut val = serde_json::from_slice::<Value>(&bytes)
                .map_err(|_| ApiError::from("Identity unavailable"))?;
            let pool = app.read_pool.clone();
            let (caps, server_id) = pool
                .read(move |db| Ok((auth::account_capabilities(db, &principal), auth::server_id(db)?)))
                .await?;
            val["account_capabilities"] = caps;
            Ok::<_, ApiError>((val, server_id))
        }
    };

    // Compute continuation ONCE (limit 13 so we know `continue_has_more` without a 2nd request!)
    let continuation = if need_home {
        if let Some(profile) = profile_id {
            let a = scoped.clone();
            let l = lease.clone();
            Some(blocking(move || continuation::snapshot(&a, &l, profile, 0, 13)).await?)
        } else {
            None
        }
    } else {
        None
    };

    let continue_has_more = continuation
        .as_ref()
        .map(|c| c.entries.len() > 12 || c.next_cursor.is_some());

    // Trim continuation to 12 for Home row assembly
    let home_continuation = continuation.clone().map(|mut c| {
        if c.entries.len() > 12 {
            c.entries.truncate(12);
        }
        c
    });

    let home_fut = async {
        if let (true, Some(profile)) = (need_home, profile_id) {
            Ok(Some(
                home::load_with_continuation(app.clone(), lease.clone(), profile, home_continuation)
                    .await?,
            ))
        } else {
            Ok::<_, ApiError>(None)
        }
    };

    let membership_fut = async {
        if let (true, Some(profile)) = (need_saved, profile_id) {
            let a = scoped.clone();
            let l = lease.clone();
            Ok(Some(
                blocking(move || library::membership::snapshot(&a, &l, profile)).await?,
            ))
        } else {
            Ok::<_, ApiError>(None)
        }
    };

    let prefs_fut = async {
        if let (true, Some(profile)) = (need_prefs, profile_id) {
            Ok(Some(
                preferences::get(State(app.clone()), Extension(lease.clone()), Path(profile))
                    .await?
                    .0,
            ))
        } else {
            Ok::<_, ApiError>(None)
        }
    };

    let profiles_fut = async {
        if need_profiles {
            Ok(Some(
                profiles::list(State(app.clone()), Extension(lease.clone()))
                    .await?
                    .0,
            ))
        } else {
            Ok::<_, ApiError>(None)
        }
    };

    let nav_fut = {
        let a = app.clone();
        let l = lease.clone();
        blocking(move || bootstrap_facts::navigation(&a, &l, profile_id))
    };

    let discovery_fut = async {
        if let (true, Some(profile)) = (need_discovery, profile_id) {
            Ok(Some(build_discovery_summary(&app, &lease, profile).await?))
        } else {
            Ok::<_, ApiError>(None)
        }
    };

    let (identity, presented_home, membership, prefs, profile_mgmt, navigation, discovery_summary) =
        tokio::join!(
            identity_fut,
            home_fut,
            membership_fut,
            prefs_fut,
            profiles_fut,
            nav_fut,
            discovery_fut,
        );

    let (identity, server_id) = identity?;
    let presented_home = presented_home?;
    let membership = membership?;
    let prefs = prefs?;
    let profile_mgmt = profile_mgmt?;
    let navigation = navigation?;
    let discovery_summary = discovery_summary?;

    let mut origins = OriginTable::default();

    let home_shell = presented_home.as_ref().map(|h| {
        let featured: Vec<Value> = h
            .snapshot
            .featured
            .iter()
            .take(5)
            .map(|card| compact_card(card, &mut origins, CardProjection::hero(), None, None, None))
            .collect();
        let non_empty = filter_non_empty_rows(&h.snapshot.rows);
        // Include continue + favorites + first `initial_rows` addon rows above the fold.
        let mut shell_rows = Vec::new();
        let mut manifest = Vec::new();
        let mut addon_seen = 0usize;
        for (orig_idx, row) in non_empty {
            let is_core = matches!(row.id.as_str(), "continue" | "favorites");
            if is_core || addon_seen < initial_rows {
                if !is_core {
                    addon_seen += 1;
                }
                let row_limit = if row.id == "favorites" {
                    24.min(cards_per_row.max(12))
                } else {
                    cards_per_row
                };
                shell_rows.push(compact_row(
                    h,
                    orig_idx,
                    continuation.as_ref(),
                    &mut origins,
                    &client,
                    row_limit,
                ));
            } else {
                manifest.push(json!({
                    "id": row.id,
                    "title": row.title,
                    "provider_id": row.provider_id,
                    "browse": row.browse,
                }));
            }
        }
        let next_row_offset = if manifest.is_empty() {
            Value::Null
        } else {
            json!(shell_rows.len())
        };
        json!({
            "scope": h.snapshot.scope,
            "revision": h.snapshot.revision,
            "complete": h.snapshot.complete,
            "featured": featured,
            "rows": shell_rows,
            "row_manifest": manifest,
            "next_row_offset": next_row_offset,
        })
    });

    let mut integrations: Vec<_> = builtins()
        .into_iter()
        .filter(|p| {
            p.locations.contains(&ExecutionMode::Server)
                && matches!(p.id.as_str(), "stremio" | "xtream")
        })
        .collect();
    if app.simkl.configured() && app.secret_vault.is_some() {
        if let Some(simkl) = builtins().into_iter().find(|p| p.id == "simkl") {
            integrations.push(simkl);
        }
    }
    let import = profile_id
        .and_then(|profile| {
            crate::simkl::imports::schedule(&scoped, &lease, profile)
        })
        .map(|s| s.json());

    let saved_ids = membership.as_ref().map(membership_to_saved_ids);

    let mut payload = json!({
        "contract_version": 4,
        "server_id": server_id,
        "identity": identity,
        "revisions": revisions_val,
        "navigation": navigation,
        "integrations": integrations,
        "library_import": import,
        "playback_capabilities": { "required_audio_index": true },
        "preferred_source_discovery_supported": cfg!(feature = "vsources-runtime"),
        "clearlogo_image_supported": true,
        "cast": crate::gateway::playback::cast::bootstrap(),
        "origins": origins.into_json(),
    });
    if let Some(tokens) = refreshed_tokens {
        payload["tokens"] = tokens;
    }
    if let Some(pm) = profile_mgmt {
        payload["profile_management"] = pm;
    }
    if let Some(p) = prefs {
        payload["preferences"] = p;
    }
    if let Some(ds) = discovery_summary {
        payload["discovery_summary"] = ds;
    }
    if let Some(ids) = saved_ids {
        payload["saved_ids"] = json!(ids);
    }
    if let Some(has_more) = continue_has_more {
        payload["continue_has_more"] = json!(has_more);
    }
    if let Some(hs) = home_shell {
        payload["home_shell"] = hs;
    }

    Ok(payload)
}

// ---------------------------------------------------------------------------
// 2. GET /api/v4/profiles/:id/home/rows — Lazy Below-the-Fold Rows + ETag
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
pub(crate) struct HomeRowsQuery {
    #[serde(default)]
    offset: usize,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    cards_per_row: Option<usize>,
    #[serde(default)]
    client: Option<String>,
}

pub(crate) async fn home_rows(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(profile): Path<i64>,
    headers: HeaderMap,
    Query(q): Query<HomeRowsQuery>,
) -> Result<Response, ApiError> {
    let started = Instant::now();
    let scoped = app.clone().with_lease(lease.clone());
    let rev = revisions::snapshot_fast(&scoped, profile).await?;
    let limit = q.limit.unwrap_or(8).clamp(1, 20);
    let cards_per_row = q.cards_per_row.unwrap_or(12).clamp(4, 30);
    let client = q.client.as_deref().unwrap_or("tv").to_owned();
    let etag = weak_etag(&format!(
        "v4rows:{profile}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{client}",
        rev["home"],
        rev["library"],
        rev["configuration"],
        rev["addons"],
        rev["policy"],
        rev["preferences"],
        q.offset,
        limit,
        cards_per_row
    ));
    if matches_etag(&headers, &etag) {
        let total = started.elapsed().as_secs_f64() * 1000.0;
        return Ok(not_modified(&etag, format!("total;dur={total:.1}")));
    }

    let account_id = lease.principal.account_id().unwrap_or(0);
    let cache_key = format!("v4rows:a{account_id}:p{profile}:{etag}");
    let offset = q.offset;
    let rev_clone = rev.clone();
    let app_build = app.clone();
    let build = move || async move {
        let continuation = blocking({
            let a = scoped.clone();
            let l = lease.clone();
            move || continuation::snapshot(&a, &l, profile, 0, 12)
        })
        .await?;
        let presented =
            home::load_with_continuation(app_build, lease, profile, Some(continuation.clone())).await?;
        let non_empty = filter_non_empty_rows(&presented.snapshot.rows);
        let total_rows = non_empty.len();
        let mut origins = OriginTable::default();
        let rows: Vec<Value> = non_empty
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|(orig_idx, _)| {
                compact_row(
                    &presented,
                    orig_idx,
                    Some(&continuation),
                    &mut origins,
                    &client,
                    cards_per_row,
                )
            })
            .collect();
        let next_offset = if offset + rows.len() < total_rows {
            json!(offset + rows.len())
        } else {
            Value::Null
        };
        Ok(json!({
            "rows": rows,
            "origins": origins.into_json(),
            "next_offset": next_offset,
            "total_rows": total_rows,
            "complete": presented.snapshot.complete,
            "revisions": rev_clone,
        }))
    };
    let payload = if app.read_pool.is_pooled() {
        (*app.caches.get_or_compute_snapshot(cache_key, build).await?).clone()
    } else {
        build().await?
    };
    let total_ms = started.elapsed().as_secs_f64() * 1000.0;
    Ok(json_with_headers(
        payload,
        Some(etag),
        format!("total;dur={total_ms:.1}"),
        vec![],
    ))
}

// ---------------------------------------------------------------------------
// 3. GET /api/v4/profiles/:id/sync — Targeted Delta Sync (204 when unchanged)
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
pub(crate) struct SyncQuery {
    #[serde(default)]
    library: Option<String>,
    #[serde(default)]
    configuration: Option<String>,
    #[serde(default)]
    addons: Option<String>,
    #[serde(default)]
    policy: Option<String>,
    #[serde(default)]
    preferences: Option<String>,
    #[serde(default)]
    profiles: Option<String>,
    #[serde(default)]
    home: Option<String>,
    #[serde(default)]
    client: Option<String>,
}

pub(crate) async fn sync(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(profile): Path<i64>,
    Query(q): Query<SyncQuery>,
) -> Result<Response, ApiError> {
    let started = Instant::now();
    let scoped = app.clone().with_lease(lease.clone());
    let rev = revisions::snapshot_fast(&scoped, profile).await?;

    let diff = |param: &Option<String>, key: &str| -> bool {
        param.as_deref() != rev[key].as_str()
    };

    let lib_changed = diff(&q.library, "library");
    let cfg_changed = diff(&q.configuration, "configuration");
    let addons_changed = diff(&q.addons, "addons");
    let policy_changed = diff(&q.policy, "policy");
    let prefs_changed = diff(&q.preferences, "preferences");
    let profiles_changed = diff(&q.profiles, "profiles");
    let home_changed = diff(&q.home, "home");

    if !lib_changed
        && !cfg_changed
        && !addons_changed
        && !policy_changed
        && !prefs_changed
        && !profiles_changed
        && !home_changed
    {
        let total_ms = started.elapsed().as_secs_f64() * 1000.0;
        let mut resp = StatusCode::NO_CONTENT.into_response();
        if let Ok(hv) = HeaderValue::from_str(&format!("total;dur={total_ms:.1}")) {
            resp.headers_mut().insert(
                axum::http::header::HeaderName::from_static("server-timing"),
                hv,
            );
        }
        return Ok(resp);
    }

    let client = q.client.as_deref().unwrap_or("tv");
    let mut origins = OriginTable::default();
    let mut out = serde_json::Map::new();
    out.insert("revisions".into(), rev);

    let shell_changed = cfg_changed || addons_changed || policy_changed || home_changed;
    if lib_changed && !shell_changed {
        // Fast library-only delta: return updated continue row, favorites row, and saved_ids WITHOUT reloading addons!
        let (cont, favs, membership) = blocking({
            let a = scoped.clone();
            let l = lease.clone();
            move || -> Result<_, ApiError> {
                let c = continuation::snapshot(&a, &l, profile, 0, 13)?;
                let favs = a
                    .read_pool
                    .with(|db| scoped_library::home_favorites_db(db, &a, profile))??;
                let mem = library::membership::snapshot(&a, &l, profile)?;
                Ok((c, favs, mem))
            }
        })
        .await?;
        let has_more = cont.entries.len() > 12 || cont.next_cursor.is_some();
        let continue_cards: Vec<Value> = cont
            .entries
            .iter()
            .take(12)
            .map(|entry| {
                let pos = viewing_action::resume_position(entry);
                let next_ep = entry
                    .next_episode
                    .as_ref()
                    .and_then(|n| serde_json::to_value(n).ok());
                compact_card(
                    &entry.card,
                    &mut origins,
                    CardProjection::for_home_row("continue", client),
                    matches!(entry.status, ContinuationStatus::Resume | ContinuationStatus::Next)
                        .then_some("play"),
                    pos,
                    next_ep.as_ref(),
                )
            })
            .collect();
        let fav_cards: Vec<Value> = favs
            .iter()
            .take(24)
            .map(|c| {
                compact_card(
                    c,
                    &mut origins,
                    CardProjection::for_home_row("favorites", client),
                    None,
                    None,
                    None,
                )
            })
            .collect();
        out.insert("continue_cards".into(), Value::Array(continue_cards));
        out.insert("continue_has_more".into(), json!(has_more));
        out.insert("favorites_cards".into(), Value::Array(fav_cards));
        out.insert("saved_ids".into(), json!(membership_to_saved_ids(&membership)));
    } else if shell_changed {
        // Full home shell + discovery summary changed
        let cont = blocking({
            let a = scoped.clone();
            let l = lease.clone();
            move || continuation::snapshot(&a, &l, profile, 0, 13)
        })
        .await?;
        let has_more = cont.entries.len() > 12 || cont.next_cursor.is_some();
        let mut trimmed = cont.clone();
        trimmed.entries.truncate(12);
        let (presented, discovery_summary, membership) = tokio::join!(
            home::load_with_continuation(app.clone(), lease.clone(), profile, Some(trimmed)),
            build_discovery_summary(&app, &lease, profile),
            blocking({
                let a = scoped.clone();
                let l = lease.clone();
                move || library::membership::snapshot(&a, &l, profile)
            })
        );
        let presented = presented?;
        let discovery_summary = discovery_summary?;
        let membership = membership?;
        let featured: Vec<Value> = presented
            .snapshot
            .featured
            .iter()
            .take(5)
            .map(|c| compact_card(c, &mut origins, CardProjection::hero(), None, None, None))
            .collect();
        let non_empty = filter_non_empty_rows(&presented.snapshot.rows);
        let rows: Vec<Value> = non_empty
            .iter()
            .take(6)
            .map(|(idx, _)| {
                compact_row(
                    &presented,
                    *idx,
                    Some(&cont),
                    &mut origins,
                    client,
                    12,
                )
            })
            .collect();
        let next_row_offset = if rows.len() < non_empty.len() {
            json!(rows.len())
        } else {
            Value::Null
        };
        out.insert(
            "home_shell".into(),
            json!({
                "scope": presented.snapshot.scope,
                "revision": presented.snapshot.revision,
                "complete": presented.snapshot.complete,
                "featured": featured,
                "rows": rows,
                "next_row_offset": next_row_offset,
            }),
        );
        out.insert("continue_has_more".into(), json!(has_more));
        out.insert("discovery_summary".into(), discovery_summary);
        out.insert("saved_ids".into(), json!(membership_to_saved_ids(&membership)));
    }

    if prefs_changed {
        let p = preferences::get(State(app.clone()), Extension(lease.clone()), Path(profile))
            .await?
            .0;
        out.insert("preferences".into(), p);
    }
    if profiles_changed {
        let pm = profiles::list(State(app.clone()), Extension(lease.clone()))
            .await?
            .0;
        out.insert("profile_management".into(), pm);
    }
    out.insert("origins".into(), origins.into_json());
    let total_ms = started.elapsed().as_secs_f64() * 1000.0;
    Ok(json_with_headers(
        Value::Object(out),
        None,
        format!("total;dur={total_ms:.1}"),
        vec![],
    ))
}

// ---------------------------------------------------------------------------
// 4. GET /api/v4/profiles/:id/detail/:kind/:item + /recommendations
// ---------------------------------------------------------------------------

pub(crate) async fn detail(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path((profile, kind, id)): Path<(i64, String, String)>,
    headers: HeaderMap,
    Query(mut page): Query<catalog::DetailPage>,
) -> Result<Response, ApiError> {
    let started = Instant::now();
    if lease.principal.profile_id() != Some(profile) {
        return Err(auth::forbidden());
    }
    if page.limit.is_none() {
        page.limit = Some(48);
    }

    let scoped = app.clone().with_lease(lease.clone());
    let rev = revisions::snapshot_fast(&scoped, profile).await?;
    let account_id = lease.principal.account_id().unwrap_or(0);
    let cache_key = format!(
        "v4detail:a{account_id}:p{profile}:{kind}:{id}:{}:{}:{:?}:{}:{}:{}:{}",
        asked_title(&page), page.offset, page.limit, rev["library"], rev["configuration"], rev["addons"], rev["policy"]
    );
    let build = move || async move {
        let initial_open = page.offset == 0;
        // Fast detail WITHOUT blocking on Simkl (3s) or genre fallback (2s) recommendations!
        let mut raw =
            catalog::resolve_v4(app.clone(), lease.clone(), kind.clone(), id.clone(), page.clone(), false)
                .await?
                .0;

        // Server-side target resume/next season resolution: if initial open (offset=0) and
        // series has a focus_season whose offset != 0, load that season's episodes in the SAME RTT!
        let mut target_season_offset: Option<usize> = None;
        let mut resolved_action: Option<Value> = None;
        if let Ok(item_card) = serde_json::from_value::<Card>(raw["item"].clone()) {
            if initial_open {
                if let Ok(action_res) = viewing_action::resolve(
                    State(app.clone()),
                    Extension(lease.clone()),
                    Path(profile),
                    axum::Json(serde_json::from_value(json!({ "card": item_card })).map_err(|_| ApiError::from("Invalid card"))?),
                )
                .await
                {
                    let act = action_res.0;
                    if kind == "series" {
                        if let Some(target_season) = act["target_card"]["identity"]["episode"]["season"]
                            .as_u64()
                            .or_else(|| raw["focus_season"].as_u64())
                        {
                            if let Some(seasons) = raw["seasons"].as_array() {
                                if let Some(sec) = seasons
                                    .iter()
                                    .find(|s| s["season"].as_u64() == Some(target_season))
                                {
                                    let off = sec["offset"].as_u64().unwrap_or(0) as usize;
                                    if off > 0 {
                                        target_season_offset = Some(off);
                                    }
                                }
                            }
                        }
                    }
                    resolved_action = Some(act);
                }
            }
        }

        if let Some(off) = target_season_offset {
            let mut season_page = page;
            season_page.offset = off;
            season_page.limit = Some(96);
            if let Ok(season_raw) =
                catalog::resolve_v4(app.clone(), lease.clone(), kind.clone(), id.clone(), season_page, false)
                    .await
            {
                raw["episodes"] = season_raw.0["episodes"].clone();
                raw["next_cursor"] = season_raw.0["next_cursor"].clone();
                raw["episode_offset"] = json!(off);
            }
        }

        let scoped_b = app.clone().with_lease(lease.clone());
        let (watched, membership) = blocking({
            let a = scoped_b.clone();
            let l = lease.clone();
            move || -> Result<_, ApiError> {
                let w = watched::Watched::for_profile(&a, profile);
                let m = library::membership::snapshot(&a, &l, profile)?;
                Ok((w, m))
            }
        })
        .await?;
        watched.mark_values(&mut raw["item"]);
        watched.mark_values(&mut raw["episodes"]);

        let saved_set: HashSet<String> = membership_to_saved_ids(&membership).into_iter().collect();
        let canonical_key = format!(
            "{}:{}",
            raw["item"]["identity"]["kind"].as_str().unwrap_or(&kind),
            raw["item"]["identity"]["id"].as_str().unwrap_or(&id)
        );
        let saved = saved_set.contains(&canonical_key);

        // Build compact DetailItem + slim episodes (no repeated parent_identity or metadata_origin!)
        let mut origins = OriginTable::default();
        let item = compact_card_value(&raw["item"], &mut origins, CardProjection::detail_item());
        let episodes: Vec<Value> = raw["episodes"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|ep| compact_card_value(ep, &mut origins, CardProjection::episode()))
            .collect();
        let inline_recs: Vec<Value> = raw["recommendations"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|r| compact_card_value(r, &mut origins, CardProjection::grid()))
            .collect();

        // Only look up anime filler if the series actually looks like anime (genres/category contains anime)
        let is_anime = kind == "series"
            && (raw["item"]["category"].as_str() == Some("anime")
                || raw["item"]["metadata"]["genres"]
                    .as_array()
                    .is_some_and(|g| {
                        g.iter()
                            .filter_map(Value::as_str)
                            .any(|s| s.eq_ignore_ascii_case("anime") || s.eq_ignore_ascii_case("animation"))
                    }));

        let mut out = json!({
            "item": item,
            "saved": saved,
            "seasons": raw["seasons"],
            "episodes": episodes,
            "next_cursor": raw["next_cursor"],
            "episode_offset": raw.get("episode_offset").cloned().unwrap_or_else(|| json!(0)),
            "recommendations": inline_recs,
            "recommendations_deferred": raw["recommendations"].as_array().is_none_or(Vec::is_empty),
            "is_anime": is_anime,
            "origins": origins.into_json(),
        });
        if let Some(act) = resolved_action {
            out["viewing_action"] = act;
        }
        if !raw["focus_season"].is_null() {
            out["focus_season"] = raw["focus_season"].clone();
        }
        if !raw["focus_episode"].is_null() {
            out["focus_episode"] = raw["focus_episode"].clone();
        }
        if let Some(failures) = raw.get("failures").filter(|f| f.as_array().is_some_and(|a| !a.is_empty())) {
            out["failures"] = failures.clone();
        }
        Ok(out)
    };
    let out = if scoped.read_pool.is_pooled() {
        (*scoped
            .caches
            .get_or_compute_snapshot(cache_key, build)
            .await?)
            .clone()
    } else {
        build().await?
    };

    let etag = weak_etag(&format!("v4detail:{profile}:{out}"));
    let total_ms = started.elapsed().as_secs_f64() * 1000.0;
    if matches_etag(&headers, &etag) {
        return Ok(not_modified(&etag, format!("total;dur={total_ms:.1}")));
    }
    Ok(json_with_headers(
        out,
        Some(etag),
        format!("total;dur={total_ms:.1}"),
        vec![],
    ))
}

pub(crate) async fn detail_recommendations(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path((profile, kind, id)): Path<(i64, String, String)>,
    headers: HeaderMap,
    Query(page): Query<catalog::DetailPage>,
) -> Result<Response, ApiError> {
    let started = Instant::now();
    if lease.principal.profile_id() != Some(profile) {
        return Err(auth::forbidden());
    }
    let scoped = app.clone().with_lease(lease.clone());
    let rev = revisions::snapshot_fast(&scoped, profile).await?;
    let account_id = lease.principal.account_id().unwrap_or(0);
    let cache_key = format!(
        "v4recs:a{account_id}:p{profile}:{kind}:{id}:{}:{}:{}:{}",
        asked_title(&page), rev["configuration"], rev["addons"], rev["policy"]
    );
    let pooled = app.read_pool.is_pooled();
    let kept = if pooled { app.caches.get_snapshot(&cache_key) } else { None };
    let payload = match kept {
        Some(payload) => payload,
        None => {
            let mut rec_page = page;
            rec_page.limit = Some(1);
            let raw = catalog::resolve_v4(app.clone(), lease, kind, id, rec_page, true).await?.0;
            let mut origins = OriginTable::default();
            let cards: Vec<Value> = raw["recommendations"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|r| compact_card_value(r, &mut origins, CardProjection::grid()))
                .collect();
            let complete = !cards.is_empty();
            let payload = Arc::new(json!({
                "cards": cards,
                "origins": origins.into_json(),
            }));
            if pooled && complete {
                app.caches.put_snapshot(cache_key, payload.clone());
            }
            payload
        }
    };
    let etag = weak_etag(&format!("v4recs:{profile}:{}:{payload}", rev["policy"]));
    let total_ms = started.elapsed().as_secs_f64() * 1000.0;
    if matches_etag(&headers, &etag) {
        return Ok(not_modified(&etag, format!("total;dur={total_ms:.1}")));
    }
    Ok(json_with_headers(
        (*payload).clone(),
        Some(etag),
        format!("total;dur={total_ms:.1}"),
        vec![],
    ))
}

// ---------------------------------------------------------------------------
// 5. GET /api/v4/profiles/:id/browse — Unified Controls + Cards in 1 RTT
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub(crate) struct BrowseQuery {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    catalog: Option<String>,
    #[serde(default)]
    addon_id: Option<i64>,
    #[serde(default)]
    skip: usize,
    #[serde(default)]
    genre: Option<String>,
    #[serde(default)]
    extras: Option<String>,
    #[serde(default)]
    values: Option<String>,
    #[serde(default)]
    controls_etag: Option<String>,
    #[serde(default)]
    client: Option<String>,
}

pub(crate) async fn browse(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(profile): Path<i64>,
    Query(q): Query<BrowseQuery>,
) -> Result<Response, ApiError> {
    let started = Instant::now();
    if lease.principal.profile_id() != Some(profile) {
        return Err(auth::forbidden());
    }
    let scoped = app.clone().with_lease(lease.clone());
    let rev = revisions::snapshot_fast(&scoped, profile).await?;
    let (controls_val, controls_etag) =
        load_cached_controls(&app, &lease, profile, Some(q.kind.clone())).await?;
    let include_controls = q.controls_etag.as_deref() != Some(controls_etag.as_str());

    let account_id = lease.principal.account_id().unwrap_or(0);
    let cache_key = format!(
        "v4browse:a{account_id}:p{profile}:{}:{:?}:{:?}:{}:{:?}:{:?}:{:?}:{include_controls}:{:?}:{}:{}:{}:{}",
        q.kind,
        q.catalog,
        q.addon_id,
        q.skip,
        q.genre,
        q.extras,
        q.values,
        q.client,
        rev["library"],
        rev["configuration"],
        rev["addons"],
        rev["policy"]
    );
    let build = move || async move {
        // Pick default first catalog if caller didn't specify one yet
        let (catalog_id, addon_id) = if q.catalog.is_some() || q.addon_id.is_some() {
            (q.catalog.clone(), q.addon_id)
        } else if let Some(first) = controls_val["catalogs"]
            .as_array()
            .and_then(|arr| arr.first())
        {
            (
                first["id"].as_str().map(str::to_owned),
                first["addon_id"].as_i64(),
            )
        } else {
            (None, None)
        };

        let discover_q = crate::handlers_catalog::Discover {
            kind: q.kind.clone(),
            catalog: catalog_id.clone(),
            addon_id,
            skip: q.skip,
            search: None,
            genre: q.genre.clone(),
            extras: q.extras.clone(),
            values: q.values.clone(),
        };

        let mut raw_page = if catalog_id.is_none()
            && addon_id.is_none()
            && controls_val["catalogs"]
                .as_array()
                .is_none_or(Vec::is_empty)
        {
            json!({ "cards": [], "next_cursor": null, "complete": true })
        } else {
            catalog::discover_cards(State(app.clone()), Extension(lease.clone()), Query(discover_q))
                .await?
                .0
        };
        let scoped_b = app.clone().with_lease(lease.clone());
        let watched = blocking(move || Ok(watched::Watched::for_profile(&scoped_b, profile))).await?;
        watched.mark_values(&mut raw_page["cards"]);

        let tv_like = matches!(q.client.as_deref(), Some("tv"));
        let proj = if tv_like {
            CardProjection {
                include_teaser: true,
                include_landscape: false,
                include_logo: false,
                include_detail_meta: false,
                omit_parent_identity: false,
            }
        } else {
            CardProjection::grid()
        };

        let mut origins = OriginTable::default();
        let cards: Vec<Value> = raw_page["cards"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|c| compact_card_value(c, &mut origins, proj))
            .collect();

        let mut out = json!({
            "cards": cards,
            "next_cursor": raw_page["next_cursor"],
            "complete": raw_page["complete"],
            "controls_etag": controls_etag,
            "selected_catalog": catalog_id,
            "selected_addon_id": addon_id,
            "origins": origins.into_json(),
        });
        if include_controls {
            out["controls"] = (*controls_val).clone();
        }
        if let Some(f) = raw_page.get("failures").filter(|v| v.as_array().is_some_and(|a| !a.is_empty())) {
            out["failures"] = f.clone();
        }
        Ok(out)
    };
    let out = if scoped.read_pool.is_pooled() {
        (*scoped
            .caches
            .get_or_compute_snapshot(cache_key, build)
            .await?)
            .clone()
    } else {
        build().await?
    };
    let total_ms = started.elapsed().as_secs_f64() * 1000.0;
    Ok(json_with_headers(
        out,
        None,
        format!("total;dur={total_ms:.1}"),
        vec![],
    ))
}

// ---------------------------------------------------------------------------
// 6. GET / PUT / DELETE /api/v4/profiles/:id/library — Slim + Mutation Receipts
// ---------------------------------------------------------------------------

pub(crate) async fn library_list(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(profile): Path<i64>,
    headers: HeaderMap,
    Query(mut page): Query<library::Page>,
) -> Result<Response, ApiError> {
    let started = Instant::now();
    // Default to `last_watched` on call #1 so tv-web never double-fetches!
    if page.sort.is_empty() {
        page.sort = "last_watched".into();
    }
    let scoped = app.clone().with_lease(lease.clone());
    let rev = revisions::snapshot_fast(&scoped, profile).await?;
    let etag = weak_etag(&format!(
        "v4lib:{profile}:{}:{}:{}:{}:{}:{:?}:{:?}:{}:{}",
        rev["library"],
        rev["configuration"],
        rev["policy"],
        page.sort,
        page.show,
        page.genre,
        page.source,
        page.offset,
        page.limit
    ));
    if matches_etag(&headers, &etag) {
        let total = started.elapsed().as_secs_f64() * 1000.0;
        return Ok(not_modified(&etag, format!("total;dur={total:.1}")));
    }
    let account_id = lease.principal.account_id().unwrap_or(0);
    let cache_key = format!("v4lib:a{account_id}:p{profile}:{etag}");
    let build = move || async move {
        let mut raw =
            library::list(State(app), Extension(lease), Path(profile), Query(page))
                .await?
                .0;
        let mut origins = OriginTable::default();
        let cards: Vec<Value> = raw["cards"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|c| compact_card_value(c, &mut origins, CardProjection::grid()))
            .collect();
        if let Some(obj) = raw.as_object_mut() {
            obj.insert("cards".into(), Value::Array(cards));
            obj.insert("origins".into(), origins.into_json());
            // Strip dead fields unused by both `app` and `tv-web`!
            obj.remove("statistics");
            obj.remove("sources");
        }
        Ok(raw)
    };
    let raw = if scoped.read_pool.is_pooled() {
        (*scoped
            .caches
            .get_or_compute_snapshot(cache_key, build)
            .await?)
            .clone()
    } else {
        build().await?
    };
    let total_ms = started.elapsed().as_secs_f64() * 1000.0;
    Ok(json_with_headers(
        raw,
        Some(etag),
        format!("total;dur={total_ms:.1}"),
        vec![],
    ))
}

pub(crate) async fn library_save_receipt(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(profile): Path<i64>,
    body: axum::Json<library::Save>,
) -> Result<Response, ApiError> {
    let started = Instant::now();
    let receipt =
        library::save(State(app.clone()), Extension(lease.clone()), Path(profile), body)
            .await?
            .0;
    let scoped = app.with_lease(lease);
    let rev = blocking(move || revisions::snapshot_fresh(&scoped, profile)).await?;
    let total_ms = started.elapsed().as_secs_f64() * 1000.0;
    Ok(json_with_headers(
        json!({
            "saved": true,
            "receipt": receipt,
            "revisions": rev,
        }),
        None,
        format!("total;dur={total_ms:.1}"),
        vec![],
    ))
}

pub(crate) async fn library_remove_receipt(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path((profile, kind, item)): Path<(i64, String, String)>,
    q: Query<library::Removal>,
) -> Result<Response, ApiError> {
    let started = Instant::now();
    let receipt = library::remove(
        State(app.clone()),
        Extension(lease.clone()),
        Path((profile, kind, item)),
        q,
    )
    .await?
    .0;
    let scoped = app.with_lease(lease);
    let rev = blocking(move || revisions::snapshot_fresh(&scoped, profile)).await?;
    let total_ms = started.elapsed().as_secs_f64() * 1000.0;
    Ok(json_with_headers(
        json!({
            "saved": false,
            "receipt": receipt,
            "revisions": rev,
        }),
        None,
        format!("total;dur={total_ms:.1}"),
        vec![],
    ))
}

// ---------------------------------------------------------------------------
// 7. GET /api/v4/profiles/:id/history — Slim History Rows (~5.5x Smaller)
// ---------------------------------------------------------------------------

pub(crate) async fn history_list(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(profile): Path<i64>,
    headers: HeaderMap,
    Query(page): Query<history::Page>,
) -> Result<Response, ApiError> {
    let started = Instant::now();
    let scoped = app.clone().with_lease(lease.clone());
    let rev = revisions::snapshot_fast(&scoped, profile).await?;
    let etag = weak_etag(&format!(
        "v4histnamed:{profile}:{}:{}:{}:{}",
        rev["library"], rev["policy"], page.offset, page.limit
    ));
    if matches_etag(&headers, &etag) {
        let total = started.elapsed().as_secs_f64() * 1000.0;
        return Ok(not_modified(&etag, format!("total;dur={total:.1}")));
    }
    let account_id = lease.principal.account_id().unwrap_or(0);
    let cache_key = format!("v4hist:a{account_id}:p{profile}:{etag}");
    let page_limit = page.limit as usize;
    let build = move || async move {
        let raw = history::list(State(app), Extension(lease), Path(profile), Query(page))
            .await?
            .0;
        let mut origins = OriginTable::default();
        let source_items = raw
            .as_array()
            .or_else(|| raw["entries"].as_array())
            .into_iter()
            .flatten();
        let entries: Vec<Value> = source_items
            .map(|entry| {
                let card = compact_card_value(
                    &entry["card"],
                    &mut origins,
                    CardProjection {
                        include_teaser: false,
                        include_landscape: true,
                        include_logo: false,
                        include_detail_meta: false,
                        omit_parent_identity: false,
                    },
                );
                json!({
                    "card": card,
                    "updated_at_millis": entry["updated_at_millis"],
                    "completed_at_millis": entry["completed_at_millis"],
                    "position": entry["position"],
                    "duration": entry["duration"],
                    "watched": entry["watched"],
                    "resume_active": entry["resume_active"],
                    "completion_only": entry["completion_only"],
                    "watch_date_known": entry["watch_date_known"],
                    "episode_title": entry["episode_title"],
                })
            })
            .collect();
        let complete = entries.len() < page_limit;
        Ok(json!({
            "entries": entries,
            "complete": complete,
            "origins": origins.into_json(),
        }))
    };
    let payload = if scoped.read_pool.is_pooled() {
        (*scoped
            .caches
            .get_or_compute_snapshot(cache_key, build)
            .await?)
            .clone()
    } else {
        build().await?
    };
    let total_ms = started.elapsed().as_secs_f64() * 1000.0;
    Ok(json_with_headers(
        payload,
        Some(etag),
        format!("total;dur={total_ms:.1}"),
        vec![],
    ))
}

// ---------------------------------------------------------------------------
// 8. PUT /api/v4/profiles/:id/playback/:session/state — Combined Heartbeat + Progress
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub(crate) struct PlaybackStateRequest {
    #[serde(default)]
    progress: Option<Value>,
    #[serde(default)]
    event: Option<Value>,
    #[serde(default)]
    renew_lease: bool,
}

pub(crate) async fn playback_state(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path((profile, session)): Path<(i64, String)>,
    axum::Json(body): axum::Json<PlaybackStateRequest>,
) -> Result<Response, ApiError> {
    let started = Instant::now();
    if lease.principal.profile_id() != Some(profile) {
        return Err(auth::forbidden());
    }
    let mut out = serde_json::Map::new();
    if let Some(progress_val) = body.progress {
        let progress_req = serde_json::from_value(progress_val)
            .map_err(|_| ApiError::from("Invalid progress payload"))?;
        let _ = crate::simkl::progress(
            State(app.clone()),
            Extension(lease.clone()),
            None,
            Path(profile),
            axum::Json(progress_req),
        )
        .await?;
        out.insert("progress_saved".into(), json!(true));
    }
    let mut is_stop = false;
    if let Some(event_val) = body.event {
        is_stop = event_val["event"].as_str() == Some("stop");
        let event_req = serde_json::from_value(event_val)
            .map_err(|_| ApiError::from("Invalid playback event payload"))?;
        let _ = crate::simkl::playback(
            State(app.clone()),
            Extension(lease.clone()),
            Path(profile),
            axum::Json(event_req),
        )
        .await?;
        out.insert("event_recorded".into(), json!(true));
    }
    if body.renew_lease && !session.is_empty() && session != "direct" {
        if let Ok(req) = axum::http::Request::builder()
            .method("POST")
            .uri(format!("/api/playback/{session}/heartbeat"))
            .body(axum::body::Body::empty())
        {
            if let Ok(renewed) = crate::gateway::playback::renew(
                State(app.clone()),
                Extension(lease.clone()),
                Path(session),
                req,
            )
            .await
            {
                out.insert("lease".into(), renewed.0);
            }
        }
    }
    if is_stop {
        let scoped = app.with_lease(lease);
        let rev = blocking(move || revisions::snapshot_fresh(&scoped, profile)).await?;
        out.insert("revisions".into(), rev);
    }
    let total_ms = started.elapsed().as_secs_f64() * 1000.0;
    Ok(json_with_headers(
        Value::Object(out),
        None,
        format!("total;dur={total_ms:.1}"),
        vec![],
    ))
}

// ---------------------------------------------------------------------------
// 9. GET /api/v4/profiles/:id/settings/summary — 1-RTT Settings Overview
// ---------------------------------------------------------------------------

pub(crate) async fn settings_summary(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(profile): Path<i64>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let started = Instant::now();
    if lease.principal.profile_id() != Some(profile) {
        return Err(auth::forbidden());
    }
    let scoped = app.clone().with_lease(lease.clone());
    let rev = revisions::snapshot_fast(&scoped, profile).await?;
    let etag = weak_etag(&format!(
        "v4settings:{profile}:{}:{}:{}:{}",
        rev["preferences"], rev["profiles"], rev["policy"], rev["addons"]
    ));
    if matches_etag(&headers, &etag) {
        let total = started.elapsed().as_secs_f64() * 1000.0;
        return Ok(not_modified(&etag, format!("total;dur={total:.1}")));
    }

    let account_id = lease.principal.account_id().unwrap_or(0);
    let cache_key = format!("v4settings:a{account_id}:p{profile}:{etag}");
    let rev_clone = rev.clone();
    let build = move || async move {
        let (prefs, profs, caps, parent) = tokio::join!(
            preferences::get(State(app.clone()), Extension(lease.clone()), Path(profile)),
            profiles::list(State(app.clone()), Extension(lease.clone())),
            app.read_pool.read({
                let principal = lease.principal.clone();
                move |db| Ok(auth::account_capabilities(db, &principal))
            }),
            kids::status(State(app.clone()), Extension(lease.clone())),
        );
        let prefs = prefs?.0;
        let profs = profs?.0;
        let caps = caps?;
        let parent = parent.map(|j| j.0).unwrap_or_else(|_| json!({}));
        Ok(json!({
            "preferences": prefs,
            "profile_management": profs,
            "account_capabilities": caps,
            "parent_status": parent,
            "revisions": rev_clone,
        }))
    };
    let payload = if scoped.read_pool.is_pooled() {
        (*scoped
            .caches
            .get_or_compute_snapshot(cache_key, build)
            .await?)
            .clone()
    } else {
        build().await?
    };
    let total_ms = started.elapsed().as_secs_f64() * 1000.0;
    Ok(json_with_headers(
        payload,
        Some(etag),
        format!("total;dur={total_ms:.1}"),
        vec![],
    ))
}

#[cfg(test)]
mod tests {
    use crate::{
        auth_integration_tests::fixture,
        router,
        test_support::{request, sync_path},
    };
    use axum::{
        body::{to_bytes, Body},
        http::{header, Request, StatusCode},
    };
    use rusqlite::OptionalExtension;
    use serde_json::{json, Value};
    use tower::ServiceExt;

    async fn req_with_headers(
        app: &crate::App,
        method: &str,
        path: &str,
        extra: &[(&str, &str)],
        body: Value,
    ) -> (StatusCode, axum::http::HeaderMap, Value) {
        let mut builder = Request::builder().method(method).uri(path);
        for (k, v) in extra {
            builder = builder.header(*k, *v);
        }
        let body = if body.is_null() {
            Body::empty()
        } else {
            builder = builder.header("content-type", "application/json");
            Body::from(body.to_string())
        };
        let response = router(app.clone())
            .oneshot(builder.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
            .await
            .unwrap();
        let json_val = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap_or(Value::Null)
        };
        (status, headers, json_val)
    }

    #[tokio::test]
    async fn details_come_from_the_addon_the_title_is_opened_from() {
        use axum::{extract::Path, routing::get, Json, Router};
        let film = |addon: &str| json!({"id":"tt0000101","type":"movie","name":format!("Film of {addon}")});
        let listed = get(move |Path((addon, _, _)): Path<(String, String, String)>| async move { Json(json!({"metas":[film(&addon)]})) });
        let opened = get(move |Path((addon, _, _)): Path<(String, String, String)>| async move { Json(json!({"meta":film(&addon)})) });
        let routes = Router::new().route("/:addon/catalog/:kind/:id", listed).route("/:addon/meta/:kind/:id", opened);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let addons = crate::test_support::spawn(async move { axum::serve(listener, routes).await.unwrap() });
        let dir = tempfile::tempdir().unwrap();
        let db = rusqlite::Connection::open(dir.path().join("viptv.sqlite")).unwrap();
        let mut app = crate::auth_integration_tests::seeded(crate::test_support::app_with_db(db));
        app.addons.allow_test_loopback = true;
        assert!(app.read_pool.is_pooled());
        for id in [4, 6] {
            let manifest = json!({"id":format!("films-{id}"),"name":"Films","resources":["meta","catalog"],"types":["movie"],"idPrefixes":["tt"],
                "catalogs":[{"id":"top","type":"movie"}]});
            app.db
                .lock()
                .unwrap()
                .execute(
                    "INSERT INTO addons(id,name,manifest_url,manifest,account_id)VALUES(?1,'Films',?2,?3,1)",
                    rusqlite::params![id, format!("http://{address}/{id}/manifest.json"), manifest.to_string()],
                )
                .unwrap();
        }
        crate::test_support::encrypt_fixture_sources(&app);
        let auth = [("authorization", "Bearer member-token-1")];
        let mut paths = Vec::new();
        for id in [4, 6] {
            let path = format!("/api/discover?type=movie&catalog=top&addon_id={id}");
            let (status, _, page) = req_with_headers(&app, "GET", &path, &auth, Value::Null).await;
            assert_eq!(status, StatusCode::OK, "{page}");
            let card = &page["cards"][0];
            let query = url::form_urlencoded::Serializer::new(String::new())
                .append_pair("metadata_origin", &card["metadata_origin"].to_string())
                .append_pair("card", &card.to_string())
                .finish();
            paths.push(format!("/api/v4/profiles/1/detail/movie/tt0000101?{query}"));
        }
        let mut titles = Vec::new();
        for path in [&paths[0], &paths[1], &paths[0]] {
            let (status, _, body) = req_with_headers(&app, "GET", path, &auth, Value::Null).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            titles.push(body["item"]["title"].as_str().unwrap().to_owned());
        }
        assert_eq!(titles, ["Film of 4", "Film of 6", "Film of 4"]);
        addons.abort();
    }

    #[tokio::test]
    async fn wal_read_pool_and_performance_indexes_work_on_file_backed_db() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("viptv.sqlite");
        let db = rusqlite::Connection::open(&path).unwrap();
        let app = crate::App::new(db, reqwest::Client::new()).unwrap();
        assert!(app.read_pool.is_pooled(), "file DB must open WAL read pool");
        let mode: String = app
            .read_pool
            .read(|db| {
                db.query_row("PRAGMA query_only", [], |r| r.get::<_, i64>(0))
                    .map(|v| v.to_string())
                    .map_err(crate::db_error)
            })
            .await
            .unwrap();
        assert_eq!(mode, "1");
        let idx_count: i64 = app
            .read_pool
            .read(|db| {
                db.query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name IN (
                        'idx_addons_account_enabled_order',
                        'idx_profile_owners_account',
                        'idx_auth_sessions_refresh_expires',
                        'idx_public_meta_cache_stored_at',
                        'idx_public_guide_match_feed_guide'
                    )",
                    [],
                    |r| r.get(0),
                )
                .map_err(crate::db_error)
            })
            .await
            .unwrap();
        assert_eq!(idx_count, 5);
    }

    #[test]
    fn discovery_summary_treats_canonical_available_availability_as_available() {
        let controls = json!({
            "media_types": ["movie", "series", "anime"],
            "controls": [{"id": "genre", "choices": ["Action", {"value": "Drama", "label": "Drama"}]}],
            "calendar": {"availability": "Available"},
            "discovery": {"availability": "Available"},
            "search": {"availability": "NeedsConfiguration"}
        });
        let summary = super::discovery_summary_from_controls(&controls, "etag-1");
        assert_eq!(summary["media_types"], json!(["movie", "series", "anime"]));
        assert_eq!(summary["calendar_available"], json!(true));
        assert_eq!(summary["discovery_available"], json!(true));
        assert_eq!(summary["search_available"], json!(false));
        assert_eq!(summary["home_genres"], json!(["Action", "Drama"]));
        assert_eq!(summary["movie_controls_etag"], json!("etag-1"));
    }

    #[tokio::test]
    async fn v4_boot_records_session_activity() {
        let app = fixture();
        let before = crate::util::now();
        let (status, _, body) = req_with_headers(
            &app,
            "POST",
            "/api/v4/boot",
            &[
                ("authorization", "Bearer member-token-1"),
                ("x-viptv-client", "android-tv/1.0.0"),
            ],
            json!({ "client": "tv" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let recorded: Option<(String, i64)> = app
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT client,last_request FROM auth_session_activity WHERE session_id='s1'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .unwrap();
        let (client, last_request) = recorded.expect("boot must record session activity");
        assert_eq!(client, "android-tv/1.0.0");
        assert!(last_request >= before && last_request <= crate::util::now());
    }

    #[tokio::test]
    async fn pooled_v4_boot_records_activity_even_on_a_cached_snapshot_hit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("viptv.sqlite");
        let db = rusqlite::Connection::open(&path).unwrap();
        let mut app = crate::App::new(db, reqwest::Client::new()).unwrap();
        crate::test_support::configure_vault(&mut app);
        assert!(app.read_pool.is_pooled());
        {
            let db = app.db.lock().unwrap();
            db.execute(
                "INSERT INTO auth_accounts(id,username,name,password_hash,role,recovery_hash,created_at) VALUES(1,'owner','Owner','unused','owner','unused',0)",
                [],
            )
            .unwrap();
            let hash = crate::auth::hash("pooled-boot-token");
            db.execute(
                "INSERT INTO profiles(id,name,avatar_seed,presentation_complete) VALUES(1,'Owned','pooled-one',1)",
                [],
            )
            .unwrap();
            db.execute(
                "INSERT INTO profile_owners(profile_id,account_id,created_at) VALUES(1,1,0)",
                [],
            )
            .unwrap();
            db.execute("INSERT INTO auth_profiles VALUES(1,1)", [])
                .unwrap();
            db.execute(
                "INSERT INTO auth_sessions(id,account_id,access_hash,refresh_hash,csrf_hash,profile_id,kind,device_name,access_expires,refresh_expires,created_at) VALUES('s1',1,?1,'refresh','csrf',1,'browser','test',?2,?2,0)",
                rusqlite::params![hash, crate::util::now() + 3600],
            )
            .unwrap();
        }
        let first = req_with_headers(
            &app,
            "POST",
            "/api/v4/boot",
            &[
                ("authorization", "Bearer pooled-boot-token"),
                ("x-viptv-client", "web/1.0"),
            ],
            json!({ "client": "tv" }),
        )
        .await;
        assert_eq!(first.0, StatusCode::OK, "{}", first.2);
        {
            let mut db = app.db.lock().unwrap();
            app.session_activity.flush_to(&mut db);
            db.execute(
                "UPDATE auth_session_activity SET last_request=1 WHERE session_id='s1'",
                [],
            )
            .unwrap();
        }
        let second = req_with_headers(
            &app,
            "POST",
            "/api/v4/boot",
            &[
                ("authorization", "Bearer pooled-boot-token"),
                ("x-viptv-client", "android-tv/1.0"),
            ],
            json!({ "client": "tv" }),
        )
        .await;
        assert_eq!(second.0, StatusCode::OK, "{}", second.2);
        let mut db = app.db.lock().unwrap();
        app.session_activity.flush_to(&mut db);
        let (client, last_request): (String, i64) = db
            .query_row(
                "SELECT client,last_request FROM auth_session_activity WHERE session_id='s1'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(client, "android-tv/1.0");
        assert!(last_request > 1);
    }

    #[tokio::test]
    async fn v4_boot_supports_single_rtt_bearer_and_known_revisions_delta() {
        let app = fixture();
        let (status, headers, body) = req_with_headers(
            &app,
            "POST",
            "/api/v4/boot",
            &[("authorization", "Bearer member-token-1")],
            json!({ "client": "tv", "initial_rows": 2, "cards_per_row": 8 }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["contract_version"], 4);
        assert!(headers.get("server-timing").is_some());
        assert!(body["identity"]["account_capabilities"]["can_create_profile"].is_boolean());
        assert!(body["discovery_summary"]["media_types"].is_array());
        assert!(body["home_shell"]["featured"].is_array());
        assert!(body["home_shell"]["rows"].is_array());
        assert!(body["origins"].is_array());
        assert!(body.get("library").is_none(), "v4 boot must not duplicate library");
        assert!(
            body.get("continuation").is_none(),
            "v4 boot must not duplicate continuation"
        );
        // Second boot passing known_revisions skips unchanged sections
        let revs = body["revisions"].clone();
        let (status2, _, body2) = req_with_headers(
            &app,
            "POST",
            "/api/v4/boot",
            &[("authorization", "Bearer member-token-1")],
            json!({ "client": "tv", "known_revisions": revs }),
        )
        .await;
        assert_eq!(status2, StatusCode::OK, "{body2}");
        assert!(body2.get("home_shell").is_none(), "unchanged home_shell should be omitted");
        assert!(body2.get("preferences").is_none(), "unchanged preferences should be omitted");
        assert!(body2.get("saved_ids").is_none(), "unchanged saved_ids should be omitted");
    }

    #[tokio::test]
    async fn v4_sync_returns_204_when_unchanged_and_etag_304_on_home_rows() {
        let app = fixture();
        let (status, _, boot) = req_with_headers(
            &app,
            "POST",
            "/api/v4/boot",
            &[("authorization", "Bearer member-token-1")],
            json!({ "client": "tv" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let sync_url = sync_path(1, &boot["revisions"]);
        let (sync_status, _, _) = req_with_headers(
            &app,
            "GET",
            &sync_url,
            &[("authorization", "Bearer member-token-1")],
            Value::Null,
        )
        .await;
        assert_eq!(sync_status, StatusCode::NO_CONTENT);

        // ETag / 304 on /v4/profiles/1/home/rows
        let (s1, h1, rows_body) = req_with_headers(
            &app,
            "GET",
            "/api/v4/profiles/1/home/rows?offset=0&limit=4",
            &[("authorization", "Bearer member-token-1")],
            Value::Null,
        )
        .await;
        assert_eq!(s1, StatusCode::OK, "{rows_body}");
        let etag = h1.get(header::ETAG).unwrap().to_str().unwrap().to_owned();
        let (s2, _, _) = req_with_headers(
            &app,
            "GET",
            "/api/v4/profiles/1/home/rows?offset=0&limit=4",
            &[
                ("authorization", "Bearer member-token-1"),
                ("if-none-match", &etag),
            ],
            Value::Null,
        )
        .await;
        assert_eq!(s2, StatusCode::NOT_MODIFIED);
    }

    #[tokio::test]
    async fn v4_browse_library_history_and_settings_work_in_single_rtt() {
        let app = fixture();
        let (s, browse) = request(
            &app,
            "member-token-1",
            "GET",
            "/api/v4/profiles/1/browse?type=movie",
            Value::Null,
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{browse}");
        assert!(browse["controls"].is_object());
        assert!(browse["cards"].is_array());
        let cetag = browse["controls_etag"].as_str().unwrap().to_owned();
        let (s2, browse2) = request(
            &app,
            "member-token-1",
            "GET",
            &format!("/api/v4/profiles/1/browse?type=movie&controls_etag={cetag}"),
            Value::Null,
        )
        .await;
        assert_eq!(s2, StatusCode::OK, "{browse2}");
        assert!(
            browse2.get("controls").is_none(),
            "matching controls_etag must omit controls"
        );

        let (ls, lib) = request(
            &app,
            "member-token-1",
            "GET",
            "/api/v4/profiles/1/library",
            Value::Null,
        )
        .await;
        assert_eq!(ls, StatusCode::OK, "{lib}");
        assert!(lib.get("statistics").is_none(), "dead statistics field must be omitted");

        // Record a real watch progress entry and verify v4 history returns it (not empty)
        app.db
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO progress(profile_id,id,type,name,poster,position,duration,updated_at,context,title_id)
                 VALUES(1,'tt0800369','movie','Thor','https://images.metahub.space/poster/small/tt0800369/img',1200.0,6900.0,1700000000,'{}','tt0800369')",
                [],
            )
            .unwrap();

        let (hs, hist) = request(
            &app,
            "member-token-1",
            "GET",
            "/api/v4/profiles/1/history?limit=10",
            Value::Null,
        )
        .await;
        assert_eq!(hs, StatusCode::OK, "{hist}");
        let entries = hist["entries"].as_array().unwrap();
        assert!(
            !entries.is_empty(),
            "v4 history must return recorded progress entries, got: {hist}"
        );
        assert_eq!(entries[0]["card"]["title"], "Thor");

        let (ss, settings) = request(
            &app,
            "member-token-1",
            "GET",
            "/api/v4/profiles/1/settings/summary",
            Value::Null,
        )
        .await;
        assert_eq!(ss, StatusCode::OK, "{settings}");
        assert!(settings["preferences"].is_object());
        assert!(settings["profile_management"].is_object());
        assert!(settings["account_capabilities"].is_object());
    }

    #[test]
    fn compact_identity_keeps_episode_order() {
        let id = viptv_engine::identity::MediaIdentity {
            id: "tt1:3:9".into(),
            kind: "series".into(),
            ids: vec![],
            episode: Some(viptv_engine::identity::EpisodeCoordinates {
                order: "special".into(),
                season: Some(3),
                episode: 9,
            }),
            edition: None,
        };
        let value = crate::engine_v3::v4::compact_identity(&id);
        assert_eq!(value["episode"]["order"], "special");
        assert_eq!(value["episode"]["season"], 3);
        assert_eq!(value["episode"]["episode"], 9);
    }

    const STILL: &str = "https://images.example/still.jpg";
    const SHOW_BACKGROUND: &str = "https://images.metahub.space/background/medium/tt9900001/img";

    fn identity(id: &str, kind: &str, episode: bool) -> Value {
        json!({"id": id, "kind": kind, "ids": [], "edition": null,
            "episode": episode.then(|| json!({"order": "aired", "season": 1, "episode": 2}))})
    }

    fn card(identity: Value, parent: Value, landscape: &str) -> viptv_engine::presentation::Card {
        serde_json::from_value(json!({
            "identity": identity, "parent_identity": parent, "provider_id": "stremio",
            "title": "Harbour Lights", "subtitle": null, "description": null,
            "poster": "https://images.example/poster.jpg", "landscape": landscape,
            "logo": null, "progress": null, "badges": []
        }))
        .unwrap()
    }

    fn compact(card: &viptv_engine::presentation::Card, proj: super::CardProjection) -> Value {
        super::compact_card(card, &mut super::OriginTable::default(), proj, None, None, None)
    }

    #[test]
    fn an_episode_card_names_its_shows_background_beside_the_still() {
        let episode = card(
            identity("tt9900001:1:2", "series", true),
            identity("tt9900001", "series", false),
            STILL,
        );
        for proj in [
            super::CardProjection::for_home_row("continue", "phone"),
            super::CardProjection::for_home_row("continue", "tv"),
            super::CardProjection::hero(),
        ] {
            let value = compact(&episode, proj);
            assert_eq!(value["landscape"], STILL);
            assert_eq!(value["background"], SHOW_BACKGROUND);
        }
        for proj in [super::CardProjection::episode(), super::CardProjection::grid()] {
            assert!(compact(&episode, proj).get("background").is_none());
        }
    }

    #[test]
    fn a_background_is_left_out_when_it_adds_nothing() {
        let proj = super::CardProjection::for_home_row("continue", "tv");
        let already_shown = card(
            identity("tt9900001:1:2", "series", true),
            identity("tt9900001", "series", false),
            SHOW_BACKGROUND,
        );
        let unknown_show = card(
            identity("opaque-episode", "series", true),
            identity("opaque-show", "series", false),
            STILL,
        );
        let film = card(identity("tt9900002", "movie", false), Value::Null, STILL);
        for card in [already_shown, unknown_show, film] {
            assert!(compact(&card, proj).get("background").is_none(), "{card:?}");
        }
    }

    #[tokio::test]
    async fn home_answers_carry_the_shows_background_for_an_episode_in_progress() {
        let app = fixture();
        let bearer = [("authorization", "Bearer member-token-1")];
        let (_, _, before) =
            req_with_headers(&app, "POST", "/api/v4/boot", &bearer, json!({"client": "tv"})).await;
        let record = |id: &str, show: &str| {
            json!({"record": {
                "identity": identity(id, "series", true),
                "parent_identity": identity(show, "series", false),
                "provider_id": "stremio", "title": "Harbour Lights",
                "poster": "https://images.example/poster.jpg", "landscape": STILL,
                "position_millis": 30_000, "duration_millis": 100_000,
                "updated_at_millis": 1, "completed_at_millis": null
            }})
        };
        for (id, show) in [("tt9900001:1:2", "tt9900001"), ("opaque-episode", "opaque-show")] {
            let (status, body) = request(
                &app,
                "member-token-1",
                "PUT",
                "/api/profiles/1/progress",
                record(id, show),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{body}");
        }
        let own_background = "https://images.example/show-background.jpg";
        crate::engine_v3::source_integrations::cache_card(
            &app,
            &crate::ResourceLease {
                policy_revision: 0,
                principal: crate::auth::Principal::Account {
                    account_id: 1,
                    profile_id: Some(1),
                    role: "owner".into(),
                    session_id: Some("s1".into()),
                },
                session_id: Some("s1".into()),
            },
            0,
            card(identity("opaque-show", "series", false), Value::Null, own_background),
        );
        let find = |cards: &Value, id: &str| {
            cards
                .as_array()
                .unwrap()
                .iter()
                .find(|card| card["identity"]["id"] == id)
                .unwrap_or_else(|| panic!("{id} missing from {cards}"))
                .clone()
        };

        let (status, _, sync) = req_with_headers(
            &app,
            "GET",
            &sync_path(1, &before["revisions"]),
            &bearer,
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{sync}");
        let synced = find(&sync["continue_cards"], "tt9900001:1:2");
        assert_eq!(synced["landscape"], STILL);
        assert_eq!(synced["background"], SHOW_BACKGROUND);

        let (status, _, boot) =
            req_with_headers(&app, "POST", "/api/v4/boot", &bearer, json!({"client": "tv"})).await;
        assert_eq!(status, StatusCode::OK, "{boot}");
        let row = boot["home_shell"]["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == "continue")
            .unwrap();
        for (id, background) in [
            ("tt9900001:1:2", SHOW_BACKGROUND),
            ("opaque-episode", own_background),
        ] {
            let shown = find(&row["cards"], id);
            assert_eq!(shown["landscape"], STILL);
            assert_eq!(shown["background"], background);
        }
    }
}
