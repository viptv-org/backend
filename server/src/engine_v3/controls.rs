use super::*;
use viptv_engine::{
    capabilities::{Availability, Capability},
    query::{Choice, ControlKind, QueryControl},
    registry::Registry,
};

fn choice(id: &str, label: &str, choices: Vec<Choice>) -> QueryControl {
    QueryControl {
        id: id.into(),
        label: label.into(),
        kind: ControlKind::SingleChoice,
        required: false,
        choices,
        minimum: None,
        maximum: None,
        maximum_selections: None,
    }
}
#[derive(Deserialize, Default)]
pub(crate) struct ControlsQuery {
    #[serde(rename = "type")]
    pub(super) kind: Option<String>,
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
        let controls = vec![choice(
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
    for catalog in &scoped_catalogs {
        if catalog["id"].as_str().is_none_or(str::is_empty) || !catalog_browsable(catalog) {
            continue;
        }
        if let Some(kind) = catalog["type"].as_str() {
            push_kind(kind);
        }
    }
    let iptv = {
        let (providers, _) =
            super::iptv_catalog::assigned(&app, &lease, profile, Capability::Discovery)?;
        let db = app
            .db
            .lock()
            .map_err(|_| ApiError::from("Database unavailable"))?;
        super::iptv_catalog::catalogs(&db, providers)?
    };
    for catalog in &iptv {
        push_kind(catalog.kind);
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
        controls.push(choice(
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
        for catalog in iptv.iter().filter(|catalog| catalog.kind == kind) {
            let options = if catalog.categories.is_empty() {
                vec![]
            } else {
                vec![choice(
                    "genre",
                    "Category",
                    catalog
                        .categories
                        .iter()
                        .map(|(value, label)| Choice {
                            value: value.clone(),
                            label: label.clone(),
                        })
                        .collect(),
                )]
            };
            catalogs.push(json!({"id":catalog.id(),"name":super::iptv_catalog::kind_label(catalog.kind),"title":catalog.provider.row_title(catalog.kind),"type":catalog.kind,"addon_id":null,"connection_name":catalog.provider.name,"connection_id":format!("iptv:{}",catalog.provider.id),"supports_search":false,"supports_skip":true,"controls":options}));
        }
    }
    if !catalogs.is_empty() {
        filter_state = state(Availability::Available, None);
    }
    configuration::validate_revision(&app, profile, configuration.scope.revision)?;
    let search_state = available(!search.is_empty());
    Ok(axum::Json(
        json!({"provider_id":configuration.browsing_plugin,"media_types":kinds,"controls":controls,"catalogs":catalogs,"discovery":available(!discovery.is_empty()),"search":search_state,"filters":filter_state,"calendar":if library_series{available(true)}else{state(Availability::Unsupported,Some("Calendar needs series in the library"))}}),
    ))
}
