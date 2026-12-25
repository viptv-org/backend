use super::*;
use futures::StreamExt;
use viptv_engine::{capabilities::Capability, presentation::Card, registry::Registry};

const ROW_BUDGET: Duration = Duration::from_secs(4);
const SEARCH_DEADLINE: Duration = Duration::from_secs(10);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SearchQuery {
    query: String,
    profile_id: Option<i64>,
}

#[derive(Clone)]
struct AddonCatalog {
    addon: i64,
    addon_name: String,
    kind: String,
    catalog: String,
    name: String,
}

#[derive(Clone)]
enum Plan {
    Addon {
        addon: i64,
        kind: String,
        catalog: String,
        title: String,
    },
    Iptv {
        provider: super::iptv_catalog::Provider,
        kind: &'static str,
    },
}
impl Plan {
    fn identity(&self) -> (String, String, &'static str, Option<i64>) {
        match self {
            Self::Addon {
                addon,
                kind,
                catalog,
                title,
            } => (
                format!("addon:{addon}:{kind}:{catalog}"),
                title.clone(),
                "stremio",
                Some(*addon),
            ),
            Self::Iptv { provider, kind } => (
                format!("iptv:{}:{kind}", provider.id),
                provider.row_title(kind),
                "iptv",
                None,
            ),
        }
    }
    fn provider(&self) -> String {
        match self {
            Self::Addon { addon, .. } => format!("addon:{addon}"),
            Self::Iptv { provider, .. } => format!("iptv:{}", provider.id),
        }
    }
    fn row(&self, cards: Vec<Card>, failed: bool, denied: bool) -> Value {
        let (id, title, provider, addon) = self.identity();
        let state = if cards.is_empty() {
            if failed {
                "Failed"
            } else {
                "Empty"
            }
        } else {
            "Ready"
        };
        let error_code = if denied {
            Some("credentials_required")
        } else {
            failed.then_some("search_failed")
        };
        let message = if denied {
            Some("This add-on needs valid credentials to search.")
        } else {
            failed.then_some("Some search results are unavailable. Try again.")
        };
        json!({"id":id,"title":title,"provider_id":provider,"addon_id":addon,"state":state,"cards":cards,
            "message":message,"error_code":error_code})
    }
    fn loading(&self) -> Value {
        let (id, title, provider, addon) = self.identity();
        json!({"id":id,"title":title,"provider_id":provider,"addon_id":addon,"state":"Loading","cards":[],
            "message":null,"error_code":null})
    }
}

pub(crate) async fn get(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Query(q): Query<SearchQuery>,
) -> ApiResult {
    let profile = super::watched::selected_profile(&lease);
    let mut result = run(app.clone(), lease, q, false).await?;
    if let Some(profile) = profile {
        let watched = super::watched::Watched::for_profile(&app, profile);
        for row in result.0["rows"].as_array_mut().into_iter().flatten() {
            watched.mark_values(&mut row["cards"]);
        }
    }
    Ok(result)
}
pub(crate) async fn parent(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Query(q): Query<SearchQuery>,
) -> ApiResult {
    run(app, lease, q, true).await
}
pub(crate) async fn get_stream(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Query(q): Query<SearchQuery>,
) -> Result<Response, ApiError> {
    stream(app, lease, q, false)
}
pub(crate) async fn parent_stream(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Query(q): Query<SearchQuery>,
) -> Result<Response, ApiError> {
    stream(app, lease, q, true)
}
async fn run(app: App, lease: ResourceLease, q: SearchQuery, parent: bool) -> ApiResult {
    let search = prepare(app, lease, q, parent)?;
    let rows = futures::future::join_all(search.plans.iter().cloned().map(|plan| search.row(plan)))
        .await;
    search.recheck()?;
    let complete = rows.iter().all(|row| row["message"].is_null());
    Ok(axum::Json(json!({"rows":rows,"complete":complete})))
}
fn stream(
    app: App,
    lease: ResourceLease,
    q: SearchQuery,
    parent: bool,
) -> Result<Response, ApiError> {
    let search = prepare(app, lease, q, parent)?;
    let (sender, receiver) = tokio::sync::mpsc::channel(8);
    tokio::spawn(async move { pump(search, sender).await });
    let body = axum::body::Body::from_stream(futures::stream::unfold(
        receiver,
        |mut receiver| async move {
            receiver
                .recv()
                .await
                .map(|frame| (Ok::<_, std::convert::Infallible>(frame), receiver))
        },
    ));
    Ok((
        [
            (header::CONTENT_TYPE, "text/event-stream; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
            (header::HeaderName::from_static("x-accel-buffering"), "no"),
        ],
        body,
    )
        .into_response())
}
fn frame(event: &str, data: Value) -> String {
    format!("event: {event}\ndata: {data}\n\n")
}
async fn pump(search: Search, sender: tokio::sync::mpsc::Sender<String>) {
    let pending = search
        .plans
        .iter()
        .map(|plan| search.pending(plan))
        .collect::<Vec<_>>();
    if sender
        .send(frame("plan", json!({"rows":pending})))
        .await
        .is_err()
    {
        return;
    }
    let watched = search
        .parent
        .is_none()
        .then(|| super::watched::Watched::for_profile(&search.app, search.profile));
    let mut complete = true;
    let mut rows = search
        .plans
        .iter()
        .cloned()
        .map(|plan| Box::pin(search.row(plan)))
        .collect::<futures::stream::FuturesUnordered<_>>();
    while let Some(mut row) = rows.next().await {
        if let Some(watched) = &watched {
            watched.mark_values(&mut row["cards"]);
        }
        complete &= row["message"].is_null();
        if sender.send(frame("row", row)).await.is_err() {
            return;
        }
    }
    let reply = match search.recheck() {
        Ok(()) => frame("done", json!({"complete":complete})),
        Err(error) => frame("error", json!({"status":error.0.as_u16(),"error":error.1})),
    };
    let _ = sender.send(reply).await;
}
fn prepare(
    app: App,
    lease: ResourceLease,
    q: SearchQuery,
    parent: bool,
) -> Result<Search, ApiError> {
    let deadline = tokio::time::Instant::now() + SEARCH_DEADLINE;
    let query = q.query.trim();
    if query.is_empty() || query.chars().count() > 256 || query.chars().any(char::is_control) {
        return Err("Enter a search query of at most 256 characters".into());
    }
    let auth::Principal::Account {
        profile_id: Some(selected_profile),
        ..
    } = lease.principal
    else {
        return Err(auth::forbidden());
    };
    let app = app.with_lease(lease.clone());
    if !parent && q.profile_id.is_some() {
        return Err("Target profiles are only supported in parent search".into());
    }
    let report_blocked = parent && q.profile_id.is_some();
    let profile = if parent {
        q.profile_id.unwrap_or(selected_profile)
    } else {
        selected_profile
    };
    let parent_scope = parent
        .then(|| crate::kids::parent_scope::ParentScope::new(&app, profile))
        .transpose()?;
    let (mut configuration, connections) = if let Some(scope) = &parent_scope {
        configuration::read_parent(&app, scope)?
    } else {
        configuration::read(&app, &lease, profile)?
    };
    configuration.assignments.retain(|assignment| {
        connections
            .iter()
            .any(|connection| connection.id == assignment.connection_id)
    });
    let registry = Registry::builtin();
    let selected = registry
        .connections_for(&configuration, &connections, Capability::Search)
        .map_err(|_| ApiError::from("Integration unavailable"))?;
    let mut plans = Vec::new();
    let ids = selected
        .iter()
        .filter_map(|connection| connection.id.strip_prefix("addon:")?.parse::<i64>().ok())
        .take(32)
        .collect::<Vec<_>>();
    let mut addons = app.clone();
    addons.addons = addons.addons.with_engine_ids(ids.clone());
    let addon_revision = addons.addons.revision()?;
    let catalogs = addons.addons.catalogs()?;
    let mut resources = Vec::new();
    let mut planned = HashSet::new();
    for id in ids {
        if addons.addons.search_in_cooldown(id) {
            continue;
        }
        let addon_name = selected
            .iter()
            .find(|connection| connection.id == format!("addon:{id}"))
            .map(|connection| {
                connection
                    .name
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(128)
                    .collect::<String>()
            })
            .unwrap_or_else(|| "Stremio addon".into());
        for catalog in catalogs.as_array().into_iter().flatten() {
            if catalog["addon_id"] != id || catalog["supports_search"] != true {
                continue;
            }
            let Some(kind) = catalog["type"]
                .as_str()
                .filter(|kind| super::controls::valid_catalog_type(kind))
            else {
                continue;
            };
            let Some(catalog_id) = catalog["id"].as_str().filter(|id| !id.is_empty()) else {
                continue;
            };
            let (kind, catalog_id) = (kind.to_owned(), catalog_id.to_owned());
            if !planned.insert((id, kind.clone(), catalog_id.clone())) {
                continue;
            }
            let extras = viptv_provider::extras::catalog_extras(catalog);
            if viptv_provider::discovery_values::resolve(
                &extras,
                &[],
                &HashMap::new(),
                None,
                Some(query),
            )
            .is_err()
            {
                continue;
            }
            let name = catalog["name"]
                .as_str()
                .unwrap_or(&catalog_id)
                .to_owned();
            resources.push(AddonCatalog {
                addon: id,
                addon_name: addon_name.clone(),
                kind,
                catalog: catalog_id,
                name,
            });
        }
    }
    let mut titles = super::home_titles::catalog_row_titles(
        &resources
            .iter()
            .map(|resource| super::home_titles::CatalogRow {
                name: &resource.name,
                kind: &resource.kind,
                addon: &resource.addon_name,
            })
            .collect::<Vec<_>>(),
    );
    disambiguate_catalog_titles(&mut titles, &resources);
    for (resource, title) in resources.into_iter().zip(titles) {
        plans.push(Plan::Addon {
            addon: resource.addon,
            kind: resource.kind,
            catalog: resource.catalog,
            title,
        });
    }
    if parent_scope.is_none() {
        let account = lease.principal.account_id().ok_or_else(auth::forbidden)?;
        let db = app
            .db
            .lock()
            .map_err(|_| ApiError::from("Database unavailable"))?;
        if !kids::restricted(&db, &lease.principal)? {
            let ids = selected
                .iter()
                .filter(|connection| connection.plugin_id == "xtream")
                .filter_map(|connection| super::iptv_catalog::connection_provider(&connection.id));
            for provider in super::iptv_catalog::providers(&db, account, ids)? {
                for kind in provider.kinds().collect::<Vec<_>>() {
                    plans.push(Plan::Iptv {
                        provider: provider.clone(),
                        kind,
                    });
                }
            }
        }
    }
    Ok(Search {
        app: addons,
        lease,
        profile,
        query: query.to_owned(),
        plans,
        parent: parent_scope,
        report_blocked,
        revision: configuration.scope.revision,
        addon_revision,
        deadline,
    })
}
struct Search {
    app: App,
    lease: ResourceLease,
    profile: i64,
    query: String,
    plans: Vec<Plan>,
    parent: Option<crate::kids::parent_scope::ParentScope>,
    report_blocked: bool,
    revision: u64,
    addon_revision: String,
    deadline: tokio::time::Instant,
}
impl Search {
    fn pending(&self, plan: &Plan) -> Value {
        let mut row = plan.loading();
        if self.parent.is_some() {
            row.as_object_mut()
                .expect("search row object")
                .remove("cards");
            row["items"] = json!([]);
        }
        row
    }
    async fn row(&self, plan: Plan) -> Value {
        let row_deadline = (tokio::time::Instant::now() + ROW_BUDGET).min(self.deadline);
        let mut row = tokio::time::timeout_at(
            row_deadline,
            complete_row(
                &self.app,
                &self.lease,
                self.profile,
                &plan,
                &self.query,
                self.parent.as_ref(),
                row_deadline,
            ),
        )
        .await
        .unwrap_or_else(|_| plan.row(vec![], true, false));
        if let Some(scope) = &self.parent {
            self.parent_items(&mut row, scope);
        }
        row
    }
    fn parent_items(&self, row: &mut Value, scope: &crate::kids::parent_scope::ParentScope) {
        let provider = row["provider_id"].as_str().unwrap_or("").to_owned();
        let metadata_ready =
            metadata_scope_parent(self.app.clone(), scope, &provider, row["addon_id"].as_i64())
                .is_ok_and(|(_, _, revision)| revision == self.revision);
        let cards = row
            .as_object_mut()
            .and_then(|row| row.remove("cards"))
            .unwrap_or(json!([]));
        let db = self.report_blocked.then(|| self.app.db.lock().ok()).flatten();
        let account = scope.lease().principal.account_id();
        row["items"] = json!(cards.as_array().into_iter().flatten().map(|card| {
            let supported = metadata_ready && (crate::kids::titles::canonical(&provider, card["identity"]["kind"].as_str().unwrap_or(""), card["identity"]["id"].as_str().unwrap_or("")) || provider == "stremio" && card["metadata_origin"].is_object() && !card["identity"]["id"].as_str().is_some_and(|id| id.starts_with("simkl:")));
            let message = if !metadata_ready { Some("Metadata is not configured for this result.") } else if !supported { Some("This result does not have a supported metadata origin.") } else { None };
            let blocked = self.report_blocked.then(|| {
                let (Some(db), Some(account)) = (db.as_deref(), account) else { return false };
                let kind = card["identity"]["kind"].as_str().unwrap_or("");
                let id = card["identity"]["id"].as_str().unwrap_or("");
                crate::kids::blocked::title_blocked(db, account, scope.profile(), kind, id).unwrap_or(false)
            });
            match blocked {
                Some(blocked) => json!({"card":card,"approval_supported":supported,"message":message,"blocked":blocked}),
                None => json!({"card":card,"approval_supported":supported,"message":message}),
            }
        }).collect::<Vec<_>>());
    }
    fn recheck(&self) -> Result<(), ApiError> {
        if let Some(scope) = &self.parent {
            scope.recheck(&self.app)?;
        } else {
            configuration::validate_revision(&self.app, self.profile, self.revision)?;
        }
        if self.app.addons.revision()? != self.addon_revision {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "Search integrations changed. Try again.".into(),
            ));
        }
        Ok(())
    }
}

fn disambiguate_catalog_titles(titles: &mut [String], resources: &[AddonCatalog]) {
    let mut counts = HashMap::<String, usize>::new();
    for title in titles.iter() {
        *counts.entry(title.to_lowercase()).or_default() += 1;
    }
    for (title, resource) in titles.iter_mut().zip(resources) {
        if counts[&title.to_lowercase()] > 1 {
            title.push_str(&format!(" · {}", resource.catalog));
        }
    }
}

async fn complete_row(
    app: &App,
    lease: &ResourceLease,
    profile: i64,
    plan: &Plan,
    query: &str,
    parent: Option<&crate::kids::parent_scope::ParentScope>,
    deadline: tokio::time::Instant,
) -> Value {
    let (mut cards, failed, denied) = match load(app, lease, profile, plan, query, parent, deadline).await {
        Ok(loaded) => loaded,
        Err(_) => return plan.row(vec![], true, false),
    };
    let provider = plan.provider();
    match super::origins::stamp(app, &mut cards, &provider) {
        Ok(()) => {
            dedupe_display_names(&mut cards);
            plan.row(cards, failed, denied)
        }
        Err(_) => plan.row(vec![], true, false),
    }
}

async fn load(
    app: &App,
    lease: &ResourceLease,
    _profile: i64,
    plan: &Plan,
    query: &str,
    parent: Option<&crate::kids::parent_scope::ParentScope>,
    deadline: tokio::time::Instant,
) -> Result<(Vec<Card>, bool, bool), ApiError> {
    match plan {
        Plan::Addon {
            addon,
            kind,
            catalog,
            ..
        } => {
            let budget = deadline
                .saturating_duration_since(tokio::time::Instant::now())
                .min(ROW_BUDGET);
            let refill = if parent.is_some() {
                false
            } else {
                let db = app
                    .db
                    .lock()
                    .map_err(|_| ApiError::from("Database unavailable"))?;
                kids::restricted(&db, &lease.principal)?
            };
            let (items, mut failed, denied) = app
                .addons
                .search_results(
                    *addon,
                    vec![kind.clone()],
                    Some(catalog.clone()),
                    query.to_owned(),
                    budget,
                    refill,
                )
                .await?;
            let mut cards = Vec::new();
            for batch in items.chunks(24) {
                if tokio::time::Instant::now() >= deadline {
                    cards.clear();
                    failed = true;
                    break;
                }
                if parent.is_some() {
                    cards.extend(
                        batch
                            .iter()
                            .filter(|meta| !crate::kids::adult(meta))
                            .filter_map(|meta| projection::card(meta, &format!("addon:{addon}"))),
                    );
                } else {
                    cards.extend(projection::cards(
                        app,
                        batch.to_vec(),
                        &format!("addon:{addon}"),
                    )?);
                }
            }
            viptv_engine::search::rank(&mut cards, query);
            Ok((cards, failed, denied))
        }
        Plan::Iptv { provider, kind } => {
            let db = app
                .db
                .lock()
                .map_err(|_| ApiError::from("Database unavailable"))?;
            Ok((super::iptv_catalog::search(&db, provider, kind, query)?, false, false))
        }
    }
}

pub(crate) async fn canonical_search(
    app: &App,
    lease: &ResourceLease,
    profile: i64,
    query: &str,
    kind: &str,
) -> Result<Vec<Card>, ApiError> {
    let registry = Registry::builtin();
    let (configuration, connections) = configuration::read(app, lease, profile)?;
    let selected = registry
        .connections_for(&configuration, &connections, Capability::Search)
        .map_err(|_| ApiError::from("Integration unavailable"))?;
    let ids = selected
        .iter()
        .filter_map(|connection| connection.id.strip_prefix("addon:")?.parse::<i64>().ok())
        .take(32)
        .collect::<Vec<_>>();
    let mut scoped = app.clone();
    scoped.addons = scoped.addons.with_engine_ids(ids.clone());
    let mut cards = Vec::new();
    for id in ids {
        let (items, _, _) = scoped
            .addons
            .search_results(
                id,
                vec![kind.to_owned()],
                None,
                query.to_owned(),
                ROW_BUDGET,
                false,
            )
            .await?;
        for batch in items.chunks(24) {
            cards.extend(projection::cards(
                &scoped,
                batch.to_vec(),
                &format!("addon:{id}"),
            )?);
        }
    }
    Ok(cards)
}

fn display_title(title: &str) -> String {
    title
        .chars()
        .flat_map(char::to_lowercase)
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}
fn dedupe_display_names(cards: &mut Vec<Card>) {
    let titled = |card: &Card| (card.identity.kind.clone(), display_title(&card.title));
    let dated = cards
        .iter()
        .filter(|card| card.metadata.as_ref().and_then(|m| m.year).is_some())
        .map(|card| titled(card))
        .collect::<std::collections::HashSet<_>>();
    cards.retain(|card| {
        card.metadata.as_ref().and_then(|m| m.year).is_some()
            || !dated.contains(&titled(card))
    });
}
pub(crate) fn metadata_scope(
    app: App,
    lease: &ResourceLease,
    profile: i64,
    provider: &str,
    addon: Option<i64>,
) -> Result<(App, String, u64), ApiError> {
    metadata_scope_inner(app, lease, profile, provider, addon, None)
}
pub(crate) fn metadata_scope_parent(
    app: App,
    parent: &crate::kids::parent_scope::ParentScope,
    provider: &str,
    addon: Option<i64>,
) -> Result<(App, String, u64), ApiError> {
    metadata_scope_inner(
        app,
        parent.lease(),
        parent.profile(),
        provider,
        addon,
        Some(parent),
    )
}
fn metadata_scope_inner(
    mut app: App,
    lease: &ResourceLease,
    profile: i64,
    provider: &str,
    addon: Option<i64>,
    parent: Option<&crate::kids::parent_scope::ParentScope>,
) -> Result<(App, String, u64), ApiError> {
    if !matches!(provider, "simkl" | "stremio" | "iptv")
        || (provider != "stremio" && addon.is_some())
        || addon.is_some_and(|id| id <= 0)
    {
        return Err("Invalid metadata origin".into());
    }
    if provider == "iptv" {
        if parent.is_some() {
            return Err(auth::forbidden());
        }
        let restricted = {
            let db = app
                .db
                .lock()
                .map_err(|_| ApiError::from("Database unavailable"))?;
            kids::restricted(&db, &lease.principal)?
        };
        if restricted {
            return Err(auth::forbidden());
        }
    }
    let (mut configuration, connections) = if let Some(scope) = parent {
        configuration::read_parent(&app, scope)?
    } else {
        configuration::read(&app, lease, profile)?
    };
    configuration.assignments.retain(|assignment| {
        connections
            .iter()
            .any(|connection| connection.id == assignment.connection_id)
    });
    let revision = configuration.scope.revision;
    if provider == "iptv" {
        app.addons = app.addons.with_engine_ids(vec![]);
        return Ok((app, "iptv".into(), revision));
    }
    // Legacy stored origins may still name Simkl, but Simkl no longer serves
    // metadata; resolve those titles through the Stremio add-ons instead.
    if provider == "simkl" && addon.is_none() {
        return Ok((app, "simkl".into(), revision));
    }
    configuration.browsing_plugin = provider.to_owned();
    let registry = Registry::builtin();
    let metadata = registry
        .connections_for(&configuration, &connections, Capability::Metadata)
        .map_err(|_| auth::forbidden())?;
    if metadata.is_empty() {
        return Err(auth::forbidden());
    }
    let origin = if let Some(id) = addon {
        let owner = format!("addon:{id}");
        let connection = connections
            .iter()
            .find(|connection| {
                connection.id == owner && connection.enabled && connection.plugin_id == "stremio"
            })
            .ok_or_else(auth::forbidden)?;
        if !configuration.assignments.iter().any(|assignment| {
            assignment.connection_id == connection.id
                && assignment
                    .enabled
                    .iter()
                    .any(|cap| matches!(cap, Capability::Search | Capability::Metadata))
        }) {
            return Err(auth::forbidden());
        }
        owner
    } else {
        provider.to_owned()
    };
    let preferred = metadata.iter().find(|connection| connection.id == origin);
    let ids = if let Some(connection) = preferred {
        vec![connection
            .id
            .strip_prefix("addon:")
            .and_then(|id| id.parse().ok())
            .ok_or_else(auth::forbidden)?]
    } else {
        metadata
            .iter()
            .filter_map(|connection| connection.id.strip_prefix("addon:")?.parse().ok())
            .collect()
    };
    app.addons = app.addons.with_engine_ids(ids);
    Ok((app, origin, revision))
}

pub(crate) fn source_origin(
    app: &App,
    value: &Value,
) -> Result<Option<(String, Option<i64>, String)>, ApiError> {
    if let Some(origin) = value.get("metadata_origin") {
        let origin: viptv_engine::origin::MetadataOrigin =
            serde_json::from_value(origin.clone())
                .map_err(|_| ApiError::from("Invalid metadata origin"))?;
        let provider = value
            .get("metadata_provider_id")
            .map(|v| v.as_str().ok_or("Invalid metadata origin"))
            .transpose()?;
        let addon = value
            .get("metadata_addon_id")
            .map(|v| v.as_i64().ok_or("Invalid metadata origin"))
            .transpose()?;
        let (provider, addon) = super::origins::selectors(app, provider, addon, Some(&origin))?;
        return request_origin(app, provider.as_deref(), addon);
    }
    let Some(raw) = value.get("metadata_provider_id") else {
        if value.get("metadata_addon_id").is_some() {
            return Err("Metadata provider is required".into());
        }
        return Ok(None);
    };
    let provider = raw.as_str().ok_or("Invalid metadata origin")?;
    let addon = value
        .get("metadata_addon_id")
        .map(|value| {
            value
                .as_i64()
                .ok_or_else(|| ApiError::from("Invalid metadata origin"))
        })
        .transpose()?;
    request_origin(app, Some(provider), addon)
}

pub(crate) fn request_origin(
    app: &App,
    provider: Option<&str>,
    addon: Option<i64>,
) -> Result<Option<(String, Option<i64>, String)>, ApiError> {
    let Some(provider) = provider else {
        if addon.is_some() {
            return Err("Metadata provider is required".into());
        }
        return Ok(None);
    };
    let lease = app.request_lease();
    let auth::Principal::Account {
        profile_id: Some(profile),
        ..
    } = lease.principal
    else {
        return Err(auth::forbidden());
    };
    let (_, origin, _) = metadata_scope(app.clone(), &lease, profile, provider, addon)?;
    Ok(Some((provider.to_owned(), addon, origin)))
}
#[cfg(test)]
mod tests {
    use super::*;
    use viptv_engine::{identity::MediaIdentity, presentation::CardMetadata};
    fn card(kind: &str, title: &str, year: Option<u32>) -> Card {
        Card {
            direct_play: false,
            metadata_origin: None,
            identity: MediaIdentity {
                id: format!("{kind}:{title}:{year:?}"),
                kind: kind.into(),
                ids: vec![],
                episode: None,
                edition: None,
            },
            provider_id: "addon:1".into(),
            title: title.into(),
            subtitle: None,
            description: None,
            poster: None,
            landscape: None,
            logo: None,
            progress: None,
            badges: vec![],
            parent_identity: None,
            added_at_millis: None,
            released_at_millis: None,
            released_at_date: None,
            category: Some(kind.into()),
            metadata: Some(CardMetadata {
                year,
                ..Default::default()
            }),
        }
    }
    #[test]
    fn year_less_duplicate_display_names_are_dropped() {
        let mut cards = vec![
            card("movie", "Inception", Some(2010)),
            card("movie", "Inception", None),
            card("series", "Inception", None),
        ];
        dedupe_display_names(&mut cards);
        assert_eq!(cards.len(), 2);
        assert!(cards.iter().any(|card| card.identity.kind == "movie"
            && card.metadata.as_ref().and_then(|m| m.year) == Some(2010)));
        assert!(cards.iter().any(|card| card.identity.kind == "series"));
    }
    #[test]
    fn year_less_same_name_is_kept_when_no_same_named_title_has_a_year() {
        let mut cards = vec![
            card("movie", "Inception", None),
            card("movie", "Inception", None),
        ];
        dedupe_display_names(&mut cards);
        assert_eq!(cards.len(), 2);
    }
}
