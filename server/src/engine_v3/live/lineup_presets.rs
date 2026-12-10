use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::OnceLock;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct PresetChannel {
    pub name: String,
    pub number: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct RawPreset {
    package: String,
    country: String,
    #[serde(default)]
    description: String,
    categories: BTreeMap<String, Vec<PresetChannel>>,
}

#[derive(Clone, Debug)]
pub(crate) struct PresetCategory {
    pub name: String,
    pub channels: Vec<PresetChannel>,
}

#[derive(Clone, Debug)]
pub(crate) struct LoadedPreset {
    pub id: &'static str,
    pub name: String,
    pub country: String,
    pub description: String,
    pub categories: Vec<PresetCategory>,
    pub channel_count: usize,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct PresetSummary {
    pub id: &'static str,
    pub name: String,
    pub country: String,
    pub description: String,
    pub channel_count: usize,
    pub category_count: usize,
}

impl LoadedPreset {
    pub(crate) fn summary(&self) -> PresetSummary {
        PresetSummary {
            id: self.id,
            name: self.name.clone(),
            country: self.country.clone(),
            description: self.description.clone(),
            channel_count: self.channel_count,
            category_count: self.categories.len(),
        }
    }
}

const EMBEDDED: [(&str, &str); 9] = [
    ("US_Combined", include_str!("presets/US_Combined.json")),
    ("UK_Combined", include_str!("presets/UK_Combined.json")),
    ("CA_Telus", include_str!("presets/CA_Telus.json")),
    ("ES_Movistar", include_str!("presets/ES_Movistar.json")),
    ("FR_CanalPlus", include_str!("presets/FR_CanalPlus.json")),
    ("NL_KPN", include_str!("presets/NL_KPN.json")),
    ("AU_Foxtel", include_str!("presets/AU_Foxtel.json")),
    ("DO_Combined", include_str!("presets/DO_Combined.json")),
    ("PE_Claro", include_str!("presets/PE_Claro.json")),
];

static PRESETS: OnceLock<Vec<LoadedPreset>> = OnceLock::new();

fn parse_embedded(id: &'static str, raw_json: &str) -> Result<LoadedPreset, serde_json::Error> {
    let raw: RawPreset = serde_json::from_str(raw_json)?;
    let mut categories: Vec<PresetCategory> = raw
        .categories
        .into_iter()
        .filter(|(_, channels)| !channels.is_empty())
        .map(|(name, mut channels)| {
            channels.sort_by(|a, b| a.number.cmp(&b.number).then_with(|| a.name.cmp(&b.name)));
            PresetCategory { name, channels }
        })
        .collect();
    categories.sort_by(|a, b| {
        let min_a = a.channels.iter().map(|c| c.number).min().unwrap_or(u32::MAX);
        let min_b = b.channels.iter().map(|c| c.number).min().unwrap_or(u32::MAX);
        min_a.cmp(&min_b).then_with(|| a.name.cmp(&b.name))
    });
    let channel_count = categories.iter().map(|c| c.channels.len()).sum();
    Ok(LoadedPreset {
        id,
        name: raw.package,
        country: raw.country.to_ascii_uppercase(),
        description: raw.description,
        categories,
        channel_count,
    })
}

pub(crate) fn all_presets() -> &'static [LoadedPreset] {
    PRESETS
        .get_or_init(|| {
            EMBEDDED
                .iter()
                .filter_map(|(id, json)| match parse_embedded(id, json) {
                    Ok(preset) => Some(preset),
                    Err(err) => {
                        tracing::error!(preset = id, error = %err, "embedded lineup preset failed to parse");
                        None
                    }
                })
                .collect()
        })
        .as_slice()
}

fn canonical_lookup_key(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_suffix(".json")
        .unwrap_or(trimmed);
    let stripped = stripped
        .strip_suffix("_lineup")
        .or_else(|| stripped.strip_suffix("-lineup"))
        .unwrap_or(stripped);
    stripped
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

pub(crate) fn find_preset(id: &str) -> Option<&'static LoadedPreset> {
    let key = canonical_lookup_key(id);
    if key.is_empty() {
        return None;
    }
    all_presets()
        .iter()
        .find(|preset| preset.id.eq_ignore_ascii_case(id) || canonical_lookup_key(preset.id) == key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_embedded_presets_parse_cleanly_and_have_channels() {
        let presets = all_presets();
        assert_eq!(presets.len(), 9);
        for preset in presets {
            assert!(!preset.name.is_empty(), "empty name for {}", preset.id);
            assert_eq!(preset.country.len(), 2, "invalid country for {}", preset.id);
            assert!(!preset.categories.is_empty(), "no categories for {}", preset.id);
            assert!(preset.channel_count > 50, "too few channels for {}", preset.id);
        }
        let us = find_preset("US_Combined").expect("US_Combined preset");
        assert_eq!(us.country, "US");
        assert!(find_preset("us_combined").is_some());
        assert!(find_preset("us-combined").is_some());
        assert!(find_preset("UK_Combined").is_some());
        assert!(find_preset("FR_CanalPlus").is_some());
        assert!(find_preset("DO_Combined").is_some());
        assert!(find_preset("PE_Claro").is_some());
    }
}
