use super::addons::{CatalogRequest, DiscoverPart, DiscoverState, Paging, PendingHome};
use super::*;
use serde::Deserialize;
use serde_json::json;
use viptv_engine::{
    capabilities::Capability,
    query::{Choice, ControlKind, QueryControl},
    stremio,
};
const PAGE_CARDS: usize = 200;
const MAX_SKIP: u32 = 10_000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Query {
    #[serde(rename = "type")]
    kind: String,
    catalog: Option<String>,
    connection_id: Option<String>,
    #[serde(default)]
    skip: usize,
    cursor: Option<String>,
    search: Option<String>,
    genre: Option<String>,
    #[serde(default)]
    extras: std::collections::HashMap<String, String>,
    #[serde(default)]
    values: Vec<viptv_engine::query::QueryValue>,
}
impl LocalEngine {
    fn browse_connections(
        &self,
        profile: &ProfileConfiguration,
        capability: Capability,
    ) -> Result<Vec<viptv_engine::profile::IntegrationConnection>, CoreError> {
        Ok(self
            .store
            .lock()
            .map_err(|_| CoreError::Bridge)?
            .connections("local")
            .map_err(|_| CoreError::Bridge)?
            .into_iter()
            .filter(|c| {
                c.enabled
                    && c.plugin_id == profile.browsing_plugin()
                    && profile
                        .assignments
                        .iter()
                        .any(|a| a.connection_id == c.id && a.enabled.contains(&capability))
            })
            .collect())
    }
}
fn valid_catalog_type(kind: &str) -> bool {
    !kind.is_empty()
        && kind.len() <= 64
        && kind
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

fn catalog_browsable(catalog: &serde_json::Value) -> bool {
    stremio::catalog_extras(catalog)
        .iter()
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
    match kind {
        "movie" => "Movies".into(),
        "series" => "TV Shows".into(),
        "tv" => "TV".into(),
        other => {
            let label = other
                .split(|c: char| !c.is_alphanumeric())
                .filter(|part| !part.is_empty())
                .map(|part| {
                    let mut chars = part.chars();
                    match chars.next() {
                        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                        None => String::new(),
                    }
                })
                .collect::<Vec<_>>()
                .join(" ");
            if label.is_empty() {
                other.to_owned()
            } else {
                label
            }
        }
    }
}

#[uniffi::export]
impl LocalEngine {
    pub fn discovery_controls(&self, profile: String, kind: String) -> Result<String, CoreError> {
        if !kind.is_empty() && !valid_catalog_type(&kind) {
            return Err(CoreError::InvalidInput);
        }
        let profile: ProfileConfiguration =
            serde_json::from_str(&self.profile(profile)?).map_err(|_| CoreError::Bridge)?;
        let discovery = self.browse_connections(&profile, Capability::Discovery)?;
        let search = self.browse_connections(&profile, Capability::Search)?;
        let addons: Vec<_> = discovery
            .iter()
            .take(8)
            .filter_map(|connection| self.addon(&connection.id).ok().map(|stored| (connection, stored)))
            .collect();
        let mut kinds = Vec::new();
        let mut browsable = Vec::new();
        for (connection, stored) in &addons {
            for catalog in stored.manifest["catalogs"]
                .as_array()
                .into_iter()
                .flatten()
                .take(256)
            {
                let Some(id) = catalog["id"]
                    .as_str()
                    .filter(|v| !v.is_empty() && v.len() <= 256)
                else {
                    continue;
                };
                let Some(catalog_type) = catalog["type"]
                    .as_str()
                    .filter(|v| valid_catalog_type(v))
                else {
                    continue;
                };
                if !catalog_browsable(catalog) {
                    continue;
                }
                if !kinds.iter().any(|existing| existing == catalog_type) {
                    kinds.push(catalog_type.to_owned());
                }
                browsable.push((*connection, id, catalog_type, catalog));
            }
        }
        let selected_kind = if kind.is_empty() {
            kinds.first().cloned()
        } else {
            Some(kind)
        };
        let mut catalogs = Vec::new();
        if let Some(selected) = selected_kind.as_deref() {
            for (connection, id, catalog_type, catalog) in browsable {
                if catalog_type != selected {
                    continue;
                }
                if catalogs.len() >= 100 {
                    break;
                }
                let raw_controls = stremio::catalog_controls(catalog);
                let supports_search = raw_controls.iter().any(|c| c.id == "search");
                let controls: Vec<_> = raw_controls
                    .into_iter()
                    .filter(|c| c.id != "search")
                    .collect();
                catalogs.push(json!({"id":id,"name":catalog["name"].as_str().unwrap_or(&connection.name),"type":catalog_type,"connection_id":connection.id,"addon_id":null,"connection_name":connection.name,"supports_search":supports_search,"supports_skip":stremio::catalog_pageable(catalog),"controls":controls}));
            }
        }
        let controls = if kinds.is_empty() {
            Vec::new()
        } else {
            vec![QueryControl {
                id: "type".into(),
                label: "Type".into(),
                kind: ControlKind::SingleChoice,
                required: false,
                choices: kinds
                    .iter()
                    .map(|k| Choice {
                        value: k.clone(),
                        label: type_label(k),
                    })
                    .collect(),
                minimum: None,
                maximum: None,
                maximum_selections: None,
            }]
        };
        let state = |enabled: bool| json!({"availability":if enabled{"Available"}else{"NeedsConfiguration"},"message":if enabled{None}else{Some("Enable this capability for the selected profile")}});
        serde_json::to_string(&json!({"provider_id":profile.browsing_plugin(),"media_types":kinds,"controls":controls,"catalogs":catalogs,"discovery":state(!discovery.is_empty()),"search":state(!search.is_empty()),"filters":state(!catalogs.is_empty()),"calendar":{"availability":"Unsupported","message":"Calendar is not available for Stremio addons"}})).map_err(|_|CoreError::Bridge)
    }
    pub fn project_discover(
        &self,
        operation: String,
        raw_results: String,
    ) -> Result<String, CoreError> {
        if raw_results.len() > 24 * 1024 * 1024 {
            return Err(CoreError::InvalidInput);
        }
        let responses: serde_json::Value =
            serde_json::from_str(&raw_results).map_err(|_| CoreError::InvalidInput)?;
        let responses = responses.as_array().ok_or(CoreError::InvalidInput)?;
        let pending = self
            .pending
            .lock()
            .map_err(|_| CoreError::Bridge)?
            .remove(&operation)
            .ok_or(CoreError::InvalidInput)?;
        let discover = pending.discover.ok_or(CoreError::InvalidInput)?;
        let store = self.store.lock().map_err(|_| CoreError::Bridge)?;
        let current = store
            .profile(&pending.scope)
            .map_err(|_| CoreError::Bridge)?
            .ok_or(CoreError::InvalidInput)?;
        if current.scope.revision != pending.scope.revision {
            return Err(CoreError::Bridge);
        }
        let mut result = viptv_engine::presentation::CatalogPage {
            cards: Vec::new(),
            next_cursor: None,
            complete: true,
            failures: vec![],
        };
        let mut parts = Vec::new();
        for request in &pending.rows {
            let part = discover
                .parts
                .iter()
                .find(|part| part.id == request.id)
                .ok_or(CoreError::InvalidInput)?;
            parts.push((request, part, part.skip.ok_or(CoreError::InvalidInput)?));
        }
        let mut least_shown_first: Vec<usize> = (0..parts.len()).collect();
        least_shown_first.sort_by_key(|&index| parts[index].2);
        let mut shown = vec![Vec::new(); parts.len()];
        let mut seen = std::collections::HashSet::new();
        let mut room = PAGE_CARDS;
        let mut success = false;
        let mut offsets = std::collections::HashMap::new();
        for index in least_shown_first {
            let (request, part, skip) = parts[index];
            let entries = responses
                .iter()
                .find(|v| v["id"].as_str() == Some(&request.id))
                .and_then(|v| v["body"].as_str())
                .and_then(|raw| {
                    let whole_list = part.paging == Paging::WholeList;
                    stremio::catalog_entries(raw, &request.provider_id, skip, whole_list).ok()
                });
            let Some(entries) = entries else {
                offsets.insert(request.id.clone(), Some(skip));
                continue;
            };
            store
                .validate_metadata_origin(&pending.scope, &request.origin)
                .map_err(|_| CoreError::InvalidInput)?;
            success = true;
            let mut cards = Vec::new();
            let mut read = skip;
            let mut cut = false;
            for (next, card) in entries {
                if let Some(mut card) = card.filter(origins::stremio_card_allowed)
                    && !seen.contains(&(card.identity.kind.clone(), card.identity.id.clone()))
                {
                    if cards.len() == room {
                        cut = true;
                        break;
                    }
                    origins::stamp_card(&mut card, &request.origin);
                    cards.push(card);
                }
                read = next;
            }
            // Add-ons that round skip down to a page would repeat or lose titles after a cut inside it.
            if cut && part.paging == Paging::Skip && room < PAGE_CARDS {
                cards.clear();
                read = skip;
            }
            let more = match part.paging {
                Paging::Skip => cut || read > skip,
                Paging::WholeList => cut,
                Paging::OnePage => false,
            };
            offsets.insert(
                request.id.clone(),
                (more && read <= MAX_SKIP).then_some(read),
            );
            room -= cards.len();
            seen.extend(
                cards
                    .iter()
                    .map(|card| (card.identity.kind.clone(), card.identity.id.clone())),
            );
            shown[index] = cards;
        }
        result.cards = shown.into_iter().flatten().collect();
        if !success {
            return Err(CoreError::Bridge);
        }
        let next: Vec<(String, Option<u32>)> = discover
            .parts
            .iter()
            .map(|part| {
                (
                    part.id.clone(),
                    part.skip
                        .and_then(|_| offsets.get(&part.id).copied().flatten()),
                )
            })
            .collect();
        result.complete = next.iter().all(|(_, offset)| offset.is_none());
        result.next_cursor = if discover.composite {
            (!result.complete).then(|| discovery_cursor::encode(&next))
        } else {
            next.iter().find_map(|(_, offset)| *offset)
                .map(|offset| offset.to_string())
        };
        serde_json::to_string(&result).map_err(|_| CoreError::Bridge)
    }
    pub fn plan_discover(&self, profile: String, query_json: String) -> Result<String, CoreError> {
        if query_json.len() > 16 * 1024 {
            return Err(CoreError::InvalidInput);
        }
        let query: Query =
            serde_json::from_str(&query_json).map_err(|_| CoreError::InvalidInput)?;
        if !valid_catalog_type(&query.kind)
            || query.skip > MAX_SKIP as usize
            || query
                .search
                .as_ref()
                .is_some_and(|v| v.chars().count() > 256)
            || query
                .cursor
                .as_deref()
                .is_some_and(|v| v.len() > discovery_cursor::MAX_LENGTH)
        {
            return Err(CoreError::InvalidInput);
        }
        let cursor: std::collections::HashMap<String, Option<u32>> =
            match query.cursor.as_deref() {
                Some(raw) => discovery_cursor::decode(raw)
                    .ok_or(CoreError::InvalidInput)?
                    .into_iter()
                    .collect(),
                None => std::collections::HashMap::new(),
            };
        if !query.values.is_empty() && (query.catalog.is_none() || query.connection_id.is_none()) {
            return Err(CoreError::InvalidInput);
        }
        let profile: ProfileConfiguration =
            serde_json::from_str(&self.profile(profile)?).map_err(|_| CoreError::Bridge)?;
        let cap = if query.search.as_ref().is_some_and(|s| !s.trim().is_empty()) {
            Capability::Search
        } else {
            Capability::Discovery
        };
        let connections = self.browse_connections(&profile, cap)?;
        if query
            .connection_id
            .as_ref()
            .is_some_and(|id| !connections.iter().any(|c| c.id == *id))
        {
            return Err(CoreError::InvalidInput);
        }
        let mut rows = Vec::new();
        let mut parts = Vec::new();
        for connection in connections
            .into_iter()
            .filter(|c| query.connection_id.as_ref().is_none_or(|id| c.id == *id))
            .take(8)
        {
            let first = format!("discover:{}:0", connection.id);
            let skip = match cursor.get(&first) {
                Some(None) => {
                    parts.push(DiscoverPart {
                        id: first,
                        skip: None,
                        paging: Paging::OnePage,
                    });
                    continue;
                }
                Some(Some(skip)) => *skip,
                None => query.skip as u32,
            };
            let stored = self.addon(&connection.id)?;
            let mut request = stremio::CatalogQuery {
                kind: query.kind.clone(),
                catalog: query.catalog.clone(),
                addon: query.connection_id.as_ref().map(|_| 1),
                skip: 0,
                search: query.search.clone(),
                genre: query.genre.clone(),
                extras: query.extras.clone(),
                values: query
                    .values
                    .iter()
                    .map(|v| stremio::ExtraValues {
                        id: v.id.clone(),
                        values: v.values.clone(),
                    })
                    .collect(),
            };
            let discovery_plan = |request: &stremio::CatalogQuery| {
                stremio::discovery_plan(&stored.manifest_url, &stored.manifest, request)
                    .map_err(|_| CoreError::InvalidInput)
            };
            let mut plan = discovery_plan(&request)?;
            let paging = match (plan.single_catalog, plan.pageable) {
                (true, true) => Paging::Skip,
                (true, false) => Paging::WholeList,
                (false, _) => Paging::OnePage,
            };
            if skip > 0 && paging != Paging::WholeList {
                request.skip = skip as usize;
                plan = discovery_plan(&request)?;
            }
            for (index, url) in plan.endpoints.into_iter().enumerate().take(12 - rows.len()) {
                let id = format!("discover:{}:{index}", connection.id);
                if matches!(cursor.get(&id), Some(None)) {
                    parts.push(DiscoverPart {
                        id,
                        skip: None,
                        paging: Paging::OnePage,
                    });
                    continue;
                }
                rows.push(CatalogRequest {
                    origin: self
                        .store
                        .lock()
                        .map_err(|_| CoreError::Bridge)?
                        .metadata_origin(&profile.scope, &connection.id)
                        .map_err(|_| CoreError::InvalidInput)?,
                    browse: None,
                    id: id.clone(),
                    title: connection.name.clone(),
                    provider_id: connection.id.clone(),
                    url: Some(url),
                });
                parts.push(DiscoverPart {
                    id,
                    skip: Some(skip),
                    paging,
                });
            }
        }
        if rows.is_empty() {
            return Err(CoreError::InvalidInput);
        }
        let id = uuid::Uuid::new_v4().to_string();
        let store = self.store.lock().map_err(|_| CoreError::Bridge)?;
        if !store
            .profile(&profile.scope)
            .map_err(|_| CoreError::Bridge)?
            .is_some_and(|current| current.scope == profile.scope)
        {
            return Err(CoreError::InvalidInput);
        }
        let mut pending = self.pending.lock().map_err(|_| CoreError::Bridge)?;
        pending.retain(|_, p| p.scope.profile_id != profile.scope.profile_id);
        pending.insert(
            id.clone(),
            PendingHome {
                scope: profile.scope,
                rows: rows.clone(),
                cached: Default::default(),
                cache_home: false,
                discover: Some(DiscoverState {
                    composite: query.cursor.is_some() || rows.len() > 1,
                    parts,
                }),
            },
        );
        serde_json::to_string(&json!({"id":id,"requests":rows})).map_err(|_| CoreError::Bridge)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    #[derive(Default)]
    struct Secrets(Mutex<std::collections::HashMap<String, String>>);
    impl SecretStore for Secrets {
        fn get(&self, key: String) -> Result<Option<String>, CoreError> {
            Ok(self.0.lock().unwrap().get(&key).cloned())
        }
        fn put(&self, key: String, value: String) -> Result<(), CoreError> {
            self.0.lock().unwrap().insert(key, value);
            Ok(())
        }
        fn remove(&self, key: String) -> Result<(), CoreError> {
            self.0.lock().unwrap().remove(&key);
            Ok(())
        }
    }
    #[test]
    fn local_browse_negotiates_manifest_options_scopes_connections_and_keeps_home_cache_separate() {
        let dir = std::env::temp_dir().join(format!("viptv-local-browse-{}", uuid::Uuid::new_v4()));
        let engine = LocalEngine::without_default_addons(
            dir.join("local.sqlite").to_string_lossy().into(),
            Arc::new(Secrets::default()),
        )
        .unwrap();
        let manifest = json!({"id":"fixture","name":"Provider","version":"1","resources":["catalog"],"catalogs":[{"id":"opaque.catalog","name":"Films","type":"movie","extra":[{"name":"genre","options":["Drama","Sci-Fi / Space"]},{"name":"skip"},{"name":"orderby","isRequired":true,"options":["rating","year"]}]}]});
        let connection: Value = serde_json::from_str(
            &engine
                .install_addon(
                    "default".into(),
                    "https://addon.example/manifest.json".into(),
                    manifest.to_string(),
                )
                .unwrap(),
        )
        .unwrap();
        let controls: Value = serde_json::from_str(
            &engine
                .discovery_controls("default".into(), "movie".into())
                .unwrap(),
        )
        .unwrap();
        let catalog = &controls["catalogs"][0];
        assert_eq!(catalog["connection_id"], connection["id"]);
        assert_eq!(catalog["supports_skip"], true);
        assert!(
            catalog["controls"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["id"] == "orderby" && c["required"] == true)
        );
        let query = json!({"type":"movie","catalog":"opaque.catalog","connection_id":connection["id"],"skip":24,"genre":"Sci-Fi / Space","extras":{"orderby":"rating"}});
        let plan: Value = serde_json::from_str(
            &engine
                .plan_discover("default".into(), query.to_string())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(plan["requests"].as_array().unwrap().len(), 1);
        let url = plan["requests"][0]["url"].as_str().unwrap();
        assert!(url.contains("genre=Sci-Fi"));
        assert!(url.contains("orderby=rating"));
        assert!(url.contains("skip=24"));
        let values:Vec<_>=(0..80).map(|n|json!({"id":format!("opaque:film:{n}"),"type":"movie","name":format!("Actual film {n}")})).collect();
        let results =
            json!([{"id":plan["requests"][0]["id"],"body":json!({"metas":values}).to_string()}]);
        let projected: Value = serde_json::from_str(
            &engine
                .project_discover(plan["id"].as_str().unwrap().into(), results.to_string())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(projected["cards"].as_array().unwrap().len(), 80);
        assert_eq!(projected["cards"][0]["identity"]["id"], "opaque:film:0");
        assert_eq!(projected["next_cursor"], "104");
        assert_eq!(projected["cards"][79]["identity"]["id"], "opaque:film:79");
        let home: Value =
            serde_json::from_str(&engine.plan_home("default".into()).unwrap()).unwrap();
        assert!(
            home["requests"].as_array().unwrap().is_empty(),
            "required custom catalog must never pollute unfiltered Home cache"
        );
        let mut invalid = query.clone();
        invalid["extras"]["orderby"] = json!("unadvertised");
        assert!(
            engine
                .plan_discover("default".into(), invalid.to_string())
                .is_err()
        );
        invalid = query.clone();
        invalid["connection_id"] = json!("unassigned");
        assert!(
            engine
                .plan_discover("default".into(), invalid.to_string())
                .is_err()
        );
        engine
            .set_addon_enabled(
                "default".into(),
                connection["id"].as_str().unwrap().into(),
                false,
            )
            .unwrap();
        assert!(
            engine
                .plan_discover("default".into(), query.to_string())
                .is_err()
        );
        drop(engine);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn aiometadata_manifest_exposes_dynamic_types_filters_unbrowsable_and_plans_anime() {
        let dir = std::env::temp_dir().join(format!("viptv-aiom-browse-{}", uuid::Uuid::new_v4()));
        let engine = LocalEngine::without_default_addons(
            dir.join("local.sqlite").to_string_lossy().into(),
            Arc::new(Secrets::default()),
        )
        .unwrap();
        let mut catalogs = Vec::new();
        for i in 0..35 {
            catalogs.push(json!({
                "id": format!("movie.cat.{i}"),
                "name": format!("Movie {i}"),
                "type": "movie",
                "extra": [{"name": "skip"}]
            }));
        }
        for i in 0..30 {
            catalogs.push(json!({
                "id": format!("series.cat.{i}"),
                "name": format!("Series {i}"),
                "type": "series",
                "extra": [{"name": "skip"}]
            }));
        }
        catalogs.push(json!({
            "id": "anime.popular",
            "name": "Popular Anime",
            "type": "anime",
            "extra": [{"name": "skip"}, {"name": "search"}]
        }));
        catalogs.push(json!({
            "id": "anime.genres",
            "name": "Anime by Genre",
            "type": "anime",
            "extra": [
                {"name": "genre", "isRequired": true, "options": ["Action", "Slice of Life"]},
                {"name": "skip"}
            ]
        }));
        catalogs.push(json!({
            "id": "anime.seasonal",
            "name": "Seasonal Anime",
            "type": "anime",
            "extra": [
                {"name": "genre", "isRequired": true, "default": "Current"},
                {"name": "skip"}
            ]
        }));
        catalogs.push(json!({
            "id": "calendar-videos",
            "name": "Calendar",
            "type": "series",
            "extra": [{"name": "calendarVideosIds", "isRequired": true, "optionsLimit": 0, "options": ["x"]}]
        }));
        catalogs.push(json!({
            "id": "calendar-type",
            "name": "Calendar Only",
            "type": "calendar-videos",
            "extra": [{"name": "calendarVideosIds", "isRequired": true}]
        }));
        catalogs.push(json!({
            "id": "aiom.similar",
            "name": "Similar",
            "type": "aiom.similar",
            "extra": [{"name": "similar", "isRequired": true}]
        }));
        catalogs.push(json!({
            "id": "search.anime.series",
            "name": "Search Anime Series",
            "type": "anime.series",
            "extra": [{"name": "search", "isRequired": true}]
        }));
        catalogs.push(json!({
            "id": "search.anime.movie",
            "name": "Search Anime Movies",
            "type": "anime.movie",
            "extra": [{"name": "search", "isRequired": true}]
        }));
        catalogs.push(json!({
            "id": "search.collection",
            "name": "Search Collections",
            "type": "collection",
            "extra": [{"name": "search", "isRequired": true}]
        }));
        for i in 0..8 {
            catalogs.push(json!({
                "id": format!("search.tail.{i}"),
                "name": format!("Tail Search {i}"),
                "type": "movie",
                "extra": [{"name": "search", "isRequired": true}]
            }));
        }
        assert!(catalogs.len() >= 78);
        let manifest = json!({
            "id": "aiometadata",
            "name": "AIOMetadata",
            "version": "1.0.0",
            "resources": ["catalog", "meta"],
            "catalogs": catalogs
        });
        let connection: Value = serde_json::from_str(
            &engine
                .install_addon(
                    "default".into(),
                    "https://aiom.example/manifest.json".into(),
                    manifest.to_string(),
                )
                .unwrap(),
        )
        .unwrap();
        let capabilities = connection["capabilities"].as_array().unwrap();
        assert!(capabilities.iter().any(|c| c == "Search"));

        let anime_controls: Value = serde_json::from_str(
            &engine
                .discovery_controls("default".into(), "anime".into())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(anime_controls["media_types"], json!(["movie", "series", "anime"]));
        assert_eq!(anime_controls["search"]["availability"], "Available");
        assert_eq!(
            anime_controls["controls"][0]["choices"],
            json!([
                {"value": "movie", "label": "Movies"},
                {"value": "series", "label": "TV Shows"},
                {"value": "anime", "label": "Anime"}
            ])
        );
        let anime_catalogs = anime_controls["catalogs"].as_array().unwrap();
        let anime_ids: Vec<&str> = anime_catalogs
            .iter()
            .map(|c| c["id"].as_str().unwrap())
            .collect();
        assert_eq!(anime_ids, vec!["anime.popular", "anime.genres", "anime.seasonal"]);
        assert_eq!(anime_catalogs[0]["supports_search"], true);
        assert!(
            anime_catalogs[0]["controls"]
                .as_array()
                .unwrap()
                .iter()
                .all(|c| c["id"] != "search")
        );

        let default_controls: Value = serde_json::from_str(
            &engine
                .discovery_controls("default".into(), String::new())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(default_controls["media_types"], json!(["movie", "series", "anime"]));
        let default_catalogs = default_controls["catalogs"].as_array().unwrap();
        assert_eq!(default_catalogs.len(), 35);
        assert!(default_catalogs.iter().all(|c| c["type"] == "movie"));
        assert!(
            default_catalogs
                .iter()
                .all(|c| !c["id"].as_str().unwrap().starts_with("search.tail."))
        );

        let series_controls: Value = serde_json::from_str(
            &engine
                .discovery_controls("default".into(), "series".into())
                .unwrap(),
        )
        .unwrap();
        assert!(
            series_controls["catalogs"]
                .as_array()
                .unwrap()
                .iter()
                .all(|c| c["id"] != "calendar-videos")
        );

        let plan: Value = serde_json::from_str(
            &engine
                .plan_discover(
                    "default".into(),
                    json!({
                        "type": "anime",
                        "catalog": "anime.genres",
                        "connection_id": connection["id"],
                        "genre": "Action"
                    })
                    .to_string(),
                )
                .unwrap(),
        )
        .unwrap();
        assert_eq!(plan["requests"].as_array().unwrap().len(), 1);
        let url = plan["requests"][0]["url"].as_str().unwrap();
        assert!(url.contains("/catalog/anime/anime.genres/"));
        assert!(url.contains("genre=Action"));

        drop(engine);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn anime_only_addon_advertises_anime_even_when_probed_for_movie() {
        let dir = std::env::temp_dir().join(format!("viptv-anime-only-{}", uuid::Uuid::new_v4()));
        let engine = LocalEngine::without_default_addons(
            dir.join("local.sqlite").to_string_lossy().into(),
            Arc::new(Secrets::default()),
        )
        .unwrap();
        let manifest = json!({
            "id": "anime-only",
            "name": "Anime Addon",
            "version": "1.0.0",
            "resources": ["catalog"],
            "catalogs": [{
                "id": "anime.top",
                "name": "Top Anime",
                "type": "anime",
                "extra": [{"name": "skip"}]
            }]
        });
        engine
            .install_addon(
                "default".into(),
                "https://anime.example/manifest.json".into(),
                manifest.to_string(),
            )
            .unwrap();

        let probed: Value = serde_json::from_str(
            &engine
                .discovery_controls("default".into(), "movie".into())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(probed["media_types"], json!(["anime"]));
        assert_eq!(probed["catalogs"], json!([]));
        assert_eq!(
            probed["controls"][0]["choices"],
            json!([{"value": "anime", "label": "Anime"}])
        );

        let empty_kind: Value = serde_json::from_str(
            &engine
                .discovery_controls("default".into(), String::new())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(empty_kind["media_types"], json!(["anime"]));
        assert_eq!(empty_kind["catalogs"].as_array().unwrap().len(), 1);
        assert_eq!(empty_kind["catalogs"][0]["id"], "anime.top");

        drop(engine);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn invalid_catalog_type_returns_invalid_input_and_type_labels_format_cleanly() {
        let dir = std::env::temp_dir().join(format!("viptv-invalid-type-{}", uuid::Uuid::new_v4()));
        let engine = LocalEngine::without_default_addons(
            dir.join("local.sqlite").to_string_lossy().into(),
            Arc::new(Secrets::default()),
        )
        .unwrap();
        assert!(matches!(
            engine.discovery_controls("default".into(), "bad/type".into()),
            Err(CoreError::InvalidInput)
        ));
        assert!(matches!(
            engine.plan_discover("default".into(), json!({"type": "bad/type"}).to_string()),
            Err(CoreError::InvalidInput)
        ));
        let empty: Value = serde_json::from_str(
            &engine
                .discovery_controls("default".into(), String::new())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(empty["media_types"], json!([]));
        assert_eq!(empty["controls"], json!([]));
        assert_eq!(empty["catalogs"], json!([]));
        assert_eq!(type_label("movie"), "Movies");
        assert_eq!(type_label("series"), "TV Shows");
        assert_eq!(type_label("tv"), "TV");
        assert_eq!(type_label("anime"), "Anime");
        assert_eq!(type_label("anime.series"), "Anime Series");

        drop(engine);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(test)]
#[path = "browse_selection_tests.rs"]
mod selection_tests;

#[cfg(test)]
#[path = "browse_merged_tests.rs"]
mod merged_tests;
