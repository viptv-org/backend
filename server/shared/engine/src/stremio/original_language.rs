use super::source_metadata::declared_languages;
use serde_json::Value;

const EXPLICIT: [&str; 4] = [
    "/original_language",
    "/originalLanguage",
    "/_originalLanguage",
    "/_providerArt/originalLanguage",
];

pub fn original_language(meta: &Value) -> Option<String> {
    if let Some(language) = EXPLICIT
        .iter()
        .find_map(|path| spoken_language(meta.pointer(path)?.as_str()?))
    {
        return Some(language);
    }
    let spoken = listed(&meta["language"], spoken_language);
    if let [Some(language)] = spoken.as_slice() {
        return Some(language.clone());
    }
    match listed(&meta["country"], country_language).as_slice() {
        [Some(language)] if spoken.is_empty() || spoken.contains(&Some(language.clone())) => {
            Some(language.clone())
        }
        _ => None,
    }
}

fn listed(value: &Value, read: fn(&str) -> Option<String>) -> Vec<Option<String>> {
    let names = value
        .as_str()
        .into_iter()
        .chain(value.as_array().into_iter().flatten().filter_map(Value::as_str))
        .flat_map(|names| names.split(','))
        .map(str::trim)
        .filter(|name| !name.is_empty());
    let mut output = Vec::new();
    for language in names.map(read) {
        if !output.contains(&language) {
            output.push(language);
        }
    }
    output
}

fn spoken_language(value: &str) -> Option<String> {
    let tag = declared_languages(vec![value.trim()]).pop()?;
    let primary = tag.split('-').next()?.to_ascii_lowercase();
    (!matches!(primary.as_str(), "xx" | "und" | "mul" | "mis" | "zxx")).then_some(primary)
}

// A multilingual country (Canada, India, Spain) must stay out: its titles would be mislabelled.
fn country_language(value: &str) -> Option<String> {
    let language = match value.to_ascii_lowercase().as_str() {
        "japan" | "jpn" => "ja",
        "south korea" | "kor" => "ko",
        "china" | "chn" => "zh",
        "united states" | "usa" | "united kingdom" | "gbr" | "australia" | "aus" => "en",
        "mexico" | "mex" | "argentina" | "arg" => "es",
        "brazil" | "bra" => "pt",
        "russia" | "rus" => "ru",
        "turkey" | "tur" => "tr",
        "poland" | "pol" => "pl",
        "thailand" | "tha" => "th",
        _ => return None,
    };
    Some(language.to_owned())
}
