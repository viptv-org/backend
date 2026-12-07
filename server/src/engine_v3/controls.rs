use super::*;
use viptv_engine::{
    capabilities::{Availability, Capability},
    query::Choice,
    registry::Registry,
};
#[derive(Deserialize, Default)]
pub(crate) struct ControlsQuery {
    #[serde(rename = "type")]
    kind: Option<String>,
    genre: Option<String>,
}
fn state(availability: Availability, message: Option<&str>) -> Value {
    json!({"availability":availability,"message":message})
}
pub(super) fn valid_catalog_type(kind: &str) -> bool {
    !kind.is_empty()
        && kind.len() <= 64
        && kind
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}
fn catalog_browsable(catalog: &Value) -> bool {
    viptv_provider::extras::catalog_extras(catalog)
        .into_iter()
        .filter(|extra| extra.required && extra.name != "skip")
        .all(|extra| {
            extra.options_limit != Some(0)
                && if extra.name == "search" {
                    extra.default.is_some()
                } else {
                    extra.default.is_some() || !extra.options.is_empty()
                }
        })
}
fn type_label(kind: &str) -> String {
    match kind.to_ascii_lowercase().as_str() {
        "movie" => "Movies".into(),
        "series" => "TV Shows".into(),
        "tv" => "TV".into(),
        _ => {
            let titled = super::home_titles::title_case(kind);
            if titled.is_empty() {
                kind.to_owned()
            } else {
                titled
            }
        }
    }
}
pub(crate) async fn get(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Query(q): Query<ControlsQuery>,
) -> ApiResult {
    let auth::Principal::Account {
        profile_id: Some(profile),
        ..
    } = lease.principal
    else {
        return Err(auth::forbidden());
    };
    let app = app.with_lease(lease.clone());
    let (mut configuration, connections) = configuration::read(&app, &lease, profile)?;
    configuration
        .assignments
        .retain(|a| connections.iter().any(|c| c.id == a.connection_id));
    let registry = Registry::builtin();
    let discovery = registry
        .connections_for(&configuration, &connections, Capability::Discovery)
        .map_err(|_| ApiError::from("Integration unavailable"))?;
    let search = registry
        .connections_for(&configuration, &connections, Capability::Search)
        .map_err(|_| ApiError::from("Integration unavailable"))?;
    let available = |enabled: bool| {
        if enabled {
            state(Availability::Available, None)
        } else {
            state(
                Availability::NeedsConfiguration,
                Some("Enable this capability for the selected profile"),
            )
        }
    };
    let (restricted, library_series) = {
        let db = app
            .db
            .lock()
            .map_err(|_| ApiError::from("Database unavailable"))?;
        app.require_profile(&db, profile)?;
        (
            kids::restricted(&db, &app.identity())?,
            super::continuation::calendar::has_series_db(&db, profile)?,
        )
    };
    let mut filter_state = state(
        Availability::Unsupported,
        Some("No discovery filters are configured"),
    );
    if restricted {
        let restricted_kinds = ["movie", "series"];
        let kind = q.kind.unwrap_or_else(|| "movie".into());
        if !restricted_kinds.contains(&kind.as_str()) {
            return Err("Invalid discovery type".into());
        }
        let controls = vec![crate::simkl::browse::choice(
            "type",
            "Type",
            restricted_kinds
                .iter()
                .map(|kind| Choice {
                    value: (*kind).into(),
                    label: type_label(kind),
                })
                .collect(),
        )];
        return Ok(axum::Json(
            json!({"provider_id":"library","media_types":restricted_kinds,"controls":controls,"catalogs":[],"discovery":available(true),"search":available(true),"filters":filter_state,"calendar":state(Availability::Unsupported,Some("Calendar requires approved library observations"))}),
        ));
    }
    let is_simkl = configuration.browsing_plugin == "simkl";
    let simkl_discovery = is_simkl && !discovery.is_empty();
    let (scoped, _) =
        configuration::apply(app.clone(), &lease, profile, Capability::Discovery)?;
    let scoped_catalogs_value = scoped.addons.catalogs()?;
    let scoped_catalogs = scoped_catalogs_value
        .as_array()
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    let mut kinds: Vec<String> = Vec::new();
    let mut push_kind = |kind: &str| {
        if valid_catalog_type(kind) && !kinds.iter().any(|existing| existing == kind) {
            kinds.push(kind.to_owned());
        }
    };
    if simkl_discovery {
        for kind in ["movie", "series", "anime"] {
            push_kind(kind);
        }
    }
    for catalog in &scoped_catalogs {
        if catalog["id"].as_str().is_none_or(str::is_empty) || !catalog_browsable(catalog) {
            continue;
        }
        if let Some(kind) = catalog["type"].as_str() {
            push_kind(kind);
        }
    }
    let selected_kind = match q.kind {
        Some(requested) => {
            if !valid_catalog_type(&requested) {
                return Err("Invalid discovery type".into());
            }
            Some(requested)
        }
        None => kinds.first().cloned(),
    };
    let mut controls = Vec::new();
    if !kinds.is_empty() {
        controls.push(crate::simkl::browse::choice(
            "type",
            "Type",
            kinds
                .iter()
                .map(|kind| Choice {
                    value: kind.clone(),
                    label: type_label(kind),
                })
                .collect(),
        ));
    }
    let mut catalogs = Vec::new();
    let simkl_handled = simkl_discovery
        && selected_kind
            .as_deref()
            .is_some_and(|kind| matches!(kind, "movie" | "series" | "anime"));
    if simkl_handled {
        let kind = selected_kind.as_deref().expect("simkl kind checked");
        let category = if kind == "series" { "tv" } else { kind };
        let mut catalog_controls = Vec::new();
        match tokio::time::timeout(
            Duration::from_secs(4),
            crate::simkl::browse::controls(&app, profile, category),
        )
        .await
        {
            Ok(Ok(mut extra)) => {
                if let Some(genre) = q.genre.as_deref().filter(|g| *g != "all") {
                    if !extra[0].choices.iter().any(|c| c.value == genre) {
                        return Err("Unsupported Simkl genre".into());
                    }
                    for control in &mut extra {
                        if control.id == "timeframe" {
                            control.choices.retain(|c| c.value == "month");
                        }
                    }
                }
                catalog_controls = extra.clone();
                controls.extend(extra);
                filter_state = state(Availability::Available, None);
            }
            _ => {
                filter_state = state(
                    Availability::TemporarilyUnavailable,
                    Some("Simkl genre controls are unavailable. Try again."),
                )
            }
        }
        catalogs.push(json!({
            "id":"simkl-trending",
            "name":"Simkl Trending",
            "title":match kind {
                "movie" => "Simkl Trending Movies",
                "series" => "Simkl Trending TV Shows",
                _ => "Simkl Trending Anime",
            },
            "type":kind,
            "connection_id":format!("simkl:{profile}"),
            "connection_name":"Simkl",
            "supports_search":true,
            "supports_skip":false,
            "controls":catalog_controls,
        }));
    }
    let titles = super::home_titles::catalog_row_titles(
        &scoped_catalogs
            .iter()
            .map(|c| super::home_titles::CatalogRow {
                name: c["name"].as_str().or(c["id"].as_str()).unwrap_or_default(),
                kind: c["type"].as_str().unwrap_or_default(),
                addon: c["addon_name"].as_str().unwrap_or_default(),
            })
            .collect::<Vec<_>>(),
    );
    if let Some(kind) = selected_kind.as_deref() {
        let mut added = 0usize;
        for (catalog, title) in scoped_catalogs.into_iter().zip(titles) {
            if catalog["type"].as_str() != Some(kind)
                || catalog["id"].as_str().is_none_or(str::is_empty)
                || !catalog_browsable(catalog)
            {
                continue;
            }
            if added >= 100 {
                break;
            }
            added += 1;
            let options = viptv_engine::stremio::catalog_controls(catalog)
                .into_iter()
                .filter(|c| c.id != "search")
                .collect::<Vec<_>>();
            catalogs.push(json!({"id":catalog["id"],"name":catalog["name"],"title":title,"type":catalog["type"],"addon_id":catalog["addon_id"],"connection_name":catalog["addon_name"],"connection_id":catalog["addon_id"].as_i64().map(|id|format!("addon:{id}")),"supports_search":catalog["supports_search"],"supports_skip":catalog["supports_skip"],"controls":options}));
        }
    }
    if !simkl_handled && !catalogs.is_empty() {
        filter_state = state(Availability::Available, None);
    }
    configuration::validate_revision(&app, profile, configuration.scope.revision)?;
    let search_state = if is_simkl && !search.is_empty() {
        let db = app
            .db
            .lock()
            .map_err(|_| ApiError::from("Database unavailable"))?;
        let linked = crate::simkl::linked_db(&db, lease.principal.account_id().ok_or_else(auth::forbidden)?, profile)?;
        if linked {
            available(true)
        } else {
            state(
                Availability::NeedsAuthorization,
                Some("Link Simkl for authenticated search"),
            )
        }
    } else {
        available(!search.is_empty())
    };
    Ok(axum::Json(
        json!({"provider_id":configuration.browsing_plugin,"media_types":kinds,"controls":controls,"catalogs":catalogs,"discovery":available(!discovery.is_empty()),"search":search_state,"filters":filter_state,"calendar":if library_series || (is_simkl && !discovery.is_empty()){available(true)}else if is_simkl{available(false)}else{state(Availability::Unsupported,Some("Calendar needs series in the library or Simkl"))}}),
    ))
}
