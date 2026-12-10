use serde_json::Value;
use unicode_normalization::{char::is_combining_mark, UnicodeNormalization};

pub(crate) fn is_adult_flag(value: &Value) -> bool {
    match value.get("is_adult") {
        Some(Value::Bool(true)) => true,
        Some(Value::Number(n)) => n.as_i64() == Some(1) || n.as_u64() == Some(1),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            trimmed == "1" || trimmed.eq_ignore_ascii_case("true")
        }
        _ => false,
    }
}

fn fold_text(input: &str) -> String {
    input
        .nfkd()
        .filter(|c| !is_combining_mark(*c))
        .flat_map(char::to_lowercase)
        .collect()
}

fn tokens_from_folded(folded: &str) -> Vec<&str> {
    folded
        .split(|c: char| !c.is_alphanumeric())
        .filter(|token| !token.is_empty())
        .collect()
}

fn has_age_18_plus(folded: &str) -> bool {
    let bytes = folded.as_bytes();
    for needle in ["18+", "+18"] {
        let mut start = 0;
        while let Some(rel) = folded[start..].find(needle) {
            let idx = start + rel;
            let end = idx + needle.len();
            let before_digit = idx > 0 && bytes[idx - 1].is_ascii_digit();
            let after_digit = end < bytes.len() && bytes[end].is_ascii_digit();
            if !before_digit && !after_digit {
                return true;
            }
            start = idx + 1;
        }
    }
    false
}

fn has_phrase(tokens: &[&str], phrase: &[&str]) -> bool {
    tokens.len() >= phrase.len() && tokens.windows(phrase.len()).any(|window| window == phrase)
}

fn has_explicit_xxx_tag(folded: &str) -> bool {
    let trimmed = folded.trim();
    if trimmed.contains("[xxx]")
        || trimmed.contains("(xxx)")
        || trimmed.contains("|xxx|")
        || trimmed.contains("| xxx |")
    {
        return true;
    }
    for prefix in ["xxx |", "xxx|", "xxx - ", "|xxx ", "| xxx "] {
        if trimmed.starts_with(prefix) {
            return true;
        }
    }
    for suffix in ["| xxx", "|xxx", " - xxx"] {
        if trimmed.ends_with(suffix) {
            return true;
        }
    }
    false
}

const CATEGORY_TOKENS: &[&str] = &[
    "xxx",
    "adults",
    "adulto",
    "adultos",
    "adulte",
    "adultes",
    "adulti",
    "erwachsene",
    "porn",
    "porno",
    "pornos",
    "pornografia",
    "erotic",
    "erotica",
    "erotico",
    "eroticos",
    "erotique",
    "erotik",
    "playboy",
    "brazzers",
    "hustler",
    "dorcel",
    "redlight",
    "vivid",
    "bangbros",
    "onlyfans",
    "nsfw",
    "xrated",
    "hentai",
    "penthouse",
    "pornhub",
    "xvideos",
    "xnxx",
    "chaturbate",
    "sexview",
    "babestation",
];

const CATEGORY_PHRASES: &[&[&str]] = &[
    &["for", "adults"],
    &["adults", "only"],
    &["x", "rated"],
    &["caliente", "18"],
    &["mayores", "de", "18"],
    &["solo", "adultos"],
    &["para", "adultos"],
    &["red", "light"],
];

const VOD_TOKENS: &[&str] = &[
    "porn",
    "porno",
    "pornos",
    "pornografia",
    "brazzers",
    "bangbros",
    "dorcel",
    "onlyfans",
    "nsfw",
    "xrated",
    "hentai",
    "pornhub",
    "xvideos",
    "xnxx",
    "chaturbate",
    "sexview",
    "babestation",
];

const VOD_PHRASES: &[&[&str]] = &[
    &["for", "adults"],
    &["adults", "only"],
    &["x", "rated"],
    &["caliente", "18"],
    &["mayores", "de", "18"],
    &["solo", "adultos"],
    &["para", "adultos"],
];

pub(crate) fn is_adult_category(name: &str) -> bool {
    let folded = fold_text(name);
    if has_age_18_plus(&folded) {
        return true;
    }
    let tokens = tokens_from_folded(&folded);
    if CATEGORY_PHRASES
        .iter()
        .any(|phrase| has_phrase(&tokens, phrase))
    {
        return true;
    }
    for (idx, token) in tokens.iter().enumerate() {
        if *token == "adult" {
            if tokens.get(idx + 1).copied() == Some("swim") {
                continue;
            }
            return true;
        }
        if CATEGORY_TOKENS.contains(token) {
            return true;
        }
    }
    false
}

pub(crate) fn is_adult_live_channel(name: &str, category_adult: bool, is_adult_flag: bool) -> bool {
    is_adult_flag || category_adult || is_adult_category(name)
}

pub(crate) fn is_adult_vod_item(name: &str, category_adult: bool, is_adult_flag: bool) -> bool {
    if is_adult_flag || category_adult {
        return true;
    }
    let folded = fold_text(name);
    if has_age_18_plus(&folded) || has_explicit_xxx_tag(&folded) {
        return true;
    }
    let tokens = tokens_from_folded(&folded);
    VOD_PHRASES
        .iter()
        .any(|phrase| has_phrase(&tokens, phrase))
        || tokens.iter().any(|token| VOD_TOKENS.contains(token))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn adult_flag_recognizes_numeric_string_and_boolean_truthy_values() {
        assert!(is_adult_flag(&json!({"is_adult": 1})));
        assert!(is_adult_flag(&json!({"is_adult": "1"})));
        assert!(is_adult_flag(&json!({"is_adult": " 1 "})));
        assert!(is_adult_flag(&json!({"is_adult": true})));
        assert!(is_adult_flag(&json!({"is_adult": "true"})));
        assert!(!is_adult_flag(&json!({"is_adult": 0})));
        assert!(!is_adult_flag(&json!({"is_adult": "0"})));
        assert!(!is_adult_flag(&json!({"is_adult": false})));
        assert!(!is_adult_flag(&json!({"is_adult": null})));
        assert!(!is_adult_flag(&json!({})));
    }

    #[test]
    fn adult_category_detects_multilingual_markers_without_false_positives() {
        for adult in [
            "XXX",
            "US | XXX HD",
            "ADULT",
            "ES | ADULTOS",
            "FR | ADULTE",
            "18+",
            "+18",
            "VIP (18+)",
            "CANALES [+18]",
            "PORN",
            "PORNO HD",
            "EROTIC",
            "ERÓTICO",
            "FOR ADULTS",
            "ADULTS ONLY",
            "Playboy TV",
            "Brazzers",
            "Hustler HD",
            "Dorcel XXX",
            "Redlight TV",
            "Vivid TV",
            "BangBros",
            "OnlyFans",
            "NSFW",
            "X-Rated",
            "Hentai",
            "Caliente 18",
            "Mayores de 18",
        ] {
            assert!(is_adult_category(adult), "expected adult category: {adult}");
        }

        for safe in [
            "USA",
            "DRAMA",
            "ANIME",
            "**ANIME**",
            "COMEDY",
            "HORROR",
            "Adult Swim",
            "US | Adult Swim HD",
            "Sports 18",
            "News 18",
            "2018+ Hits",
            "XX+ | Event 45",
            "Cinemax",
            "Kim Possible",
            "Kids & Family",
            "24/7 Movies",
        ] {
            assert!(
                !is_adult_category(safe),
                "unexpected false positive category: {safe}"
            );
        }
    }

    #[test]
    fn live_channel_filter_combines_flag_category_and_channel_name() {
        assert!(is_adult_live_channel("Regular Name", true, false));
        assert!(is_adult_live_channel("Regular Name", false, true));
        assert!(is_adult_live_channel("US | Playboy TV HD", false, false));
        assert!(is_adult_live_channel("DORCEL TV +18", false, false));
        assert!(!is_adult_live_channel("ESPN HD", false, false));
        assert!(!is_adult_live_channel("Adult Swim East", false, false));
        assert!(!is_adult_live_channel("XX+ | Event 45", false, false));
    }

    #[test]
    fn vod_filter_avoids_mainstream_false_positives_unless_flagged() {
        for safe in [
            "Sex Education",
            "Hot Fuzz",
            "Basic Instinct",
            "XXX: Return of Xander Cage",
            "xXx (2002)",
            "xXx: State of the Union",
            "Kim Possible",
            "**ANIME**",
            "The Hustler (1961)",
            "American Playboy",
            "Vivid Memories",
            "Red Light (1949)",
        ] {
            assert!(
                !is_adult_vod_item(safe, false, false),
                "unexpected false positive VOD title: {safe}"
            );
        }

        assert!(is_adult_vod_item("Sex Education", true, false));
        assert!(is_adult_vod_item("Basic Instinct", false, true));
        assert!(is_adult_vod_item("XXX | Adult Feature", false, false));
        assert!(is_adult_vod_item("[XXX] Late Night", false, false));
        assert!(is_adult_vod_item("Brazzers Showcase", false, false));
        assert!(is_adult_vod_item("Special (18+)", false, false));
        assert!(is_adult_vod_item("Hentai Collection", false, false));
    }
}
