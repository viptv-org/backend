//! Shared option negotiation for local and server catalog consumers.
use crate::{
    Error,
    presentation::Card,
    query::{Choice, ControlKind, QueryControl},
};
use serde_json::Value;
use viptv_provider::discover::{DiscoveryRequest, plan_discovery};

pub use viptv_provider::discover::{
    DiscoveryPlan as CatalogPlan, DiscoveryRequest as CatalogQuery,
};
pub use viptv_provider::discovery_values::ExtraValues;
pub use viptv_provider::extras::catalog_extras;
pub fn discovery_plan(
    manifest_url: &str,
    manifest: &Value,
    query: &DiscoveryRequest,
) -> Result<CatalogPlan, Error> {
    plan_discovery(&[(1, manifest_url.into(), manifest.clone())], query)
        .map_err(|_| Error::InvalidQuery)
}
pub fn discovery_urls(
    manifest_url: &str,
    manifest: &Value,
    query: &DiscoveryRequest,
) -> Result<Vec<String>, Error> {
    plan_discovery(&[(1, manifest_url.into(), manifest.clone())], query)
        .map(|p| p.endpoints)
        .map_err(|_| Error::InvalidQuery)
}
pub fn catalog_controls(catalog: &Value) -> Vec<QueryControl> {
    catalog_extras(catalog)
        .into_iter()
        .filter(|e| e.name != "skip" && e.options_limit != Some(0))
        .map(|e| QueryControl {
            id: e.name.clone(),
            label: e.name,
            kind: if e.options.is_empty() {
                ControlKind::Text
            } else if e.options_limit.unwrap_or(1) > 1 {
                ControlKind::MultiChoice
            } else {
                ControlKind::SingleChoice
            },
            required: e.required && e.default.is_none(),
            choices: e
                .options
                .iter()
                .map(|v| Choice {
                    label: v.clone(),
                    value: v.clone(),
                })
                .collect(),
            minimum: None,
            maximum: None,
            maximum_selections: Some(if e.options.is_empty() {
                1
            } else {
                e.options_limit.unwrap_or(1).min(64) as u32
            }),
        })
        .collect()
}

/// Each entry comes with the `skip` that continues after it. `whole_list` is the
/// answer of a catalog without `skip` support: it starts at 0 for every `skip`.
pub fn catalog_entries(
    raw: &str,
    provider: &str,
    skip: u32,
    whole_list: bool,
) -> Result<impl Iterator<Item = (u32, Option<Card>)>, Error> {
    if raw.len() > 2 * 1024 * 1024 {
        return Err(Error::InvalidQuery);
    }
    let mut value: Value = serde_json::from_str(raw).map_err(|_| Error::InvalidQuery)?;
    let Some(Value::Array(entries)) = value.get_mut("metas").map(Value::take) else {
        return Err(Error::InvalidQuery);
    };
    let first = if whole_list { 0 } else { skip };
    let mut seen = std::collections::HashSet::new();
    Ok((first + 1..)
        .zip(entries)
        .map(move |(next, entry)| {
            let card = super::media::card(&entry, provider)
                .filter(|card| seen.insert((card.identity.kind.clone(), card.identity.id.clone())));
            (next, card)
        })
        .filter(move |(next, _)| *next > skip))
}
pub fn catalog_pageable(catalog: &Value) -> bool {
    catalog_extras(catalog).iter().any(|e| e.name == "skip")
}
