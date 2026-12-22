//! Subtitle languages a release names as its complete set; empty is unknown.
use super::source_metadata::{declared_languages, release_language};
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

static BRACKETED_GB: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[\[【]GB(?:[ &+-]?(?:JPN?|MP4|MKV))?[\]】]").expect("release subtitle pattern")
});
static BRACKETED_BAHA: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[\[(][^\[\]()]*\bBaha\b").expect("release subtitle pattern")
});

const CHINESE_MARKERS: &str = "简簡繁体體中文英日韩韓双雙語语字幕内內嵌外挂掛封软軟硬";
/// Three-letter language tags that are also ordinary title words.
const TITLE_WORDS: [&str; 7] = ["dan", "chi", "por", "fin", "nor", "ara", "pol"];

#[derive(Default)]
struct Named {
    languages: Vec<&'static str>,
    incomplete: bool,
}

impl Named {
    fn add(&mut self, language: &'static str) {
        if !self.languages.contains(&language) {
            self.languages.push(language);
        }
    }
}

fn chinese_script(line: &str, named: &mut Named) {
    let mut runs = Vec::new();
    let mut run = String::new();
    let mut before = None;
    let mut start = None;
    for c in line.chars().chain([' ']) {
        if CHINESE_MARKERS.contains(c) {
            if run.is_empty() {
                start = before;
            }
            run.push(c);
        } else if !run.is_empty() {
            let bracketed = start.is_some_and(|c| "[【(".contains(c)) && "]】)".contains(c);
            runs.push((std::mem::take(&mut run), bracketed));
        }
        before = Some(c);
    }
    for (run, bracketed) in runs {
        let has = |marks: &str| run.chars().any(|c| marks.contains(c));
        let script = has("简簡繁") && (bracketed || run.chars().count() > 1);
        let bilingual = has("双雙");
        if !script && !(has("中") && has("字")) {
            named.incomplete |= bilingual;
            continue;
        }
        let beside: Vec<_> = [("英", "en"), ("日", "ja"), ("韩韓", "ko")]
            .into_iter()
            .filter(|(marks, _)| has(marks))
            .map(|(_, language)| language)
            .collect();
        named.incomplete |= bilingual && beside.is_empty();
        named.add("zh");
        beside.into_iter().for_each(|language| named.add(language));
    }
}

/// `CHS`, `CHT`, `BIG5` and their joined forms such as `JPSC` or `GBJP`.
fn chinese_tag(word: &str) -> Option<Vec<&'static str>> {
    const PARTS: [(&str, &str); 10] = [
        ("chs", "zh"),
        ("cht", "zh"),
        ("big5", "zh"),
        ("gb", "script"),
        ("sc", "script"),
        ("tc", "script"),
        ("jpn", "ja"),
        ("jp", "ja"),
        ("eng", "en"),
        ("en", "en"),
    ];
    let mut rest = word;
    let mut found = Vec::new();
    while !rest.is_empty() {
        let (part, language) = PARTS.iter().find(|(part, _)| rest.starts_with(part))?;
        found.push(*language);
        rest = &rest[part.len()..];
    }
    let chinese = found.contains(&"zh") || (found.contains(&"script") && found.contains(&"ja"));
    chinese.then(|| {
        found.retain(|language| *language != "script");
        found.push("zh");
        found
    })
}

fn chinese_latin(line: &str, words: &[String], named: &mut Named) {
    let bracketed_gb = BRACKETED_GB.find(line).map(|tag| tag.as_str());
    if bracketed_gb.is_some_and(|tag| tag.contains("JP")) {
        named.add("ja");
    }
    let mut chinese = bracketed_gb.is_some() || BRACKETED_BAHA.is_match(line);
    for (index, word) in words.iter().enumerate() {
        let near = [index.checked_sub(1), index.checked_add(1)]
            .into_iter()
            .flatten()
            .filter_map(|near| words.get(near));
        let after_number = index
            .checked_sub(1)
            .is_some_and(|before| words[before].bytes().all(|b| b.is_ascii_digit()));
        let paired_gb = word == "gb"
            && !after_number
            && near.clone().any(|near| matches!(near.as_str(), "jp" | "jpn" | "big5"));
        let Some(tag) = chinese_tag(word).or_else(|| paired_gb.then(Vec::new)) else {
            continue;
        };
        chinese = true;
        tag.into_iter().for_each(|language| named.add(language));
        for near in near {
            match near.as_str() {
                "eng" | "en" | "english" => named.add("en"),
                "jp" | "jpn" | "jap" => named.add("ja"),
                _ => {}
            }
        }
    }
    if chinese {
        named.add("zh");
    }
}

fn subtitle_word(word: &str) -> bool {
    matches!(
        word,
        "sub" | "subs" | "subbed" | "subtitle" | "subtitles" | "subtitled" | "hardsub"
            | "hardsubs" | "hardsubbed" | "softsub" | "softsubs"
    )
}

fn subtitle_language(tag: &str) -> Option<&'static str> {
    match tag {
        "e" => Some("en"),
        "esp" => Some("es"),
        "viet" | "vie" => Some("vi"),
        "heb" => Some("he"),
        _ => release_language(tag),
    }
}

/// `VOSTFR`, `KORSUB`, `ESubs`, `SubITA`; `MultiSub` counts tracks without naming them.
fn joined_marker(word: &str, named: &mut Named) -> bool {
    match word {
        "vostfr" | "vost" => named.add("fr"),
        "vose" => named.add("es"),
        "legendado" | "legendada" | "legendas" => named.add("pt"),
        _ => {
            let tag = ["subs", "sub"]
                .iter()
                .find_map(|suffix| word.strip_suffix(suffix))
                .or_else(|| word.strip_prefix("sub"))
                .unwrap_or("");
            if matches!(tag, "multi" | "m" | "dual") {
                named.incomplete = true;
            } else if let Some(language) = subtitle_language(tag) {
                named.add(language);
            } else {
                return false;
            }
        }
    }
    true
}

/// `ENG SUB ITA` can name audio before the marker, so only one side may add languages.
fn spelled_out(words: &[String], named: &mut Named) {
    let mut marked = false;
    for (index, word) in words.iter().enumerate() {
        if joined_marker(word, named) {
            marked = true;
        }
        if !subtitle_word(word) {
            continue;
        }
        marked = true;
        let before: Vec<_> = words[..index]
            .iter()
            .rev()
            .map_while(|word| subtitle_language(word))
            .collect();
        let after: Vec<_> = words[index + 1..]
            .iter()
            .map_while(|word| subtitle_language(word))
            .collect();
        let counted = index
            .checked_sub(1)
            .is_some_and(|before| matches!(words[before].as_str(), "multi" | "multiple" | "dual"));
        let audio_version = word.ends_with("subbed") && before.iter().any(|tag| *tag != "en");
        let before_only_japanese = before.iter().all(|tag| *tag == "ja");
        if counted || (audio_version && !before_only_japanese) {
            named.incomplete = true;
        } else if !after.is_empty() {
            named.incomplete |= before.iter().any(|tag| *tag != "ja" && !after.contains(tag));
            after.into_iter().for_each(|tag| named.add(tag));
        } else if !before_only_japanese {
            before.into_iter().for_each(|tag| named.add(tag));
        }
    }
    if marked && !named.languages.is_empty() {
        named.incomplete |= words.iter().any(|word| {
            !TITLE_WORDS.contains(&word.as_str())
                && release_language(word)
                    .is_some_and(|tag| tag != "ja" && !named.languages.contains(&tag))
        });
    }
}

/// The declared list wins. A name that counts tracks without naming them, or
/// that also names another spoken language, stays unknown.
pub(super) fn subtitle_languages(source: &Value, lines: &[String]) -> Vec<String> {
    let texts = |value: &Value, key: Option<&str>| -> Vec<String> {
        value
            .as_array()
            .into_iter()
            .flatten()
            .take(16)
            .filter_map(|item| key.map_or(item, |key| &item[key]).as_str())
            .map(str::to_owned)
            .collect()
    };
    let declared = declared_languages(texts(&source["subtitle_languages"], None));
    if !declared.is_empty() {
        return declared;
    }
    let mut named = Named::default();
    for line in lines {
        let words: Vec<String> = line
            .to_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .filter(|word| !word.is_empty())
            .map(str::to_owned)
            .collect();
        chinese_script(line, &mut named);
        chinese_latin(line, &words, &mut named);
        spelled_out(&words, &mut named);
    }
    if named.incomplete || named.languages.is_empty() {
        return Vec::new();
    }
    let mut languages: Vec<String> = named.languages.into_iter().map(str::to_owned).collect();
    for language in declared_languages(texts(&source["subtitles"], Some("lang"))) {
        if !languages.contains(&language) {
            languages.push(language);
        }
    }
    languages
}
