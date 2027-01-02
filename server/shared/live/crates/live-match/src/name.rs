use std::sync::LazyLock;

use regex::Regex;
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Feed {
    Main,
    East,
    West,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NameKey {
    pub key: String,
    pub base: String,
    pub feed: Feed,
}

const NOISE: &[&str] = &[
    "hd", "fhd", "uhd", "sd", "hq", "4k", "8k", "hevc", "h264", "h265", "1080p", "1080i", "720p",
    "50fps", "60fps", "raw", "backup", "alt", "vip", "tv",
];

static BRACKETS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\([^)]*\)|\[[^\]]*\]|\{[^}]*\}").unwrap_or_else(|e| panic!("{e}"))
});

pub(crate) fn has_variant(name: &str) -> bool {
    BRACKETS.find_iter(name).any(|m| {
        let tag = name[m.start() + 1..m.end() - 1].trim().to_ascii_lowercase();
        !NOISE.contains(&tag.as_str())
            && !matches!(tag.as_str(), "east" | "west" | "pacific" | "w" | "e")
    })
}

static QUALITY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:\b(?:[uf]?hd|sd|4k)|\[(?:[uf]?hd|sd|4k)\]|\((?:[uf]?hd|sd|4k)\))$")
        .unwrap_or_else(|e| panic!("{e}"))
});

fn without_quality(label: &str) -> &str {
    let label = label.trim();
    QUALITY
        .find(label)
        .map_or(label, |m| label[..m.start()].trim_end())
}

static TERMINAL_FEED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:\(\s*(east|west|pacific|[ew])\s*\)|\b(east|west|pacific))$")
        .unwrap_or_else(|e| panic!("{e}"))
});

pub(crate) struct FeedLabel<'a> {
    pub(crate) base: &'a str,
    pub(crate) feed: Feed,
    pub(crate) short: bool,
}

pub(crate) fn feed_label(name: &str) -> FeedLabel<'_> {
    let name = without_quality(name);
    let Some(captures) = TERMINAL_FEED.captures(name) else {
        return FeedLabel {
            base: name,
            feed: Feed::Main,
            short: false,
        };
    };
    let (suffix, [marker]) = captures.extract();
    let feed = if marker.eq_ignore_ascii_case("east") || marker.eq_ignore_ascii_case("e") {
        Feed::East
    } else {
        Feed::West
    };
    FeedLabel {
        base: without_quality(&name[..name.len() - suffix.len()]),
        feed,
        short: marker.len() == 1,
    }
}

pub fn name_key(name: &str) -> NameKey {
    let last = name.rsplit('|').next().unwrap_or(name);
    let folded: String = last
        .nfkd()
        .filter(|c| !is_combining_mark(*c))
        .collect::<String>()
        .to_lowercase();
    let feed = feed(&folded);
    let unbracketed = BRACKETS.replace_all(&folded, " ");
    let spaced = unbracketed.replace('+', " plus ").replace('&', " and ");
    let words: Vec<&str> = spaced
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty() && !NOISE.contains(w))
        .collect();
    let base: String = words
        .iter()
        .filter(|w| !matches!(**w, "east" | "west" | "pacific"))
        .copied()
        .collect();
    let key = match feed {
        Feed::West => format!("{base}west"),
        Feed::Main | Feed::East => base.clone(),
    };
    NameKey { key, base, feed }
}

fn feed(folded: &str) -> Feed {
    let words: Vec<&str> = folded
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    if words.iter().any(|w| matches!(*w, "west" | "pacific")) {
        Feed::West
    } else if words.contains(&"east") {
        Feed::East
    } else {
        feed_label(folded).feed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &str) -> String {
        name_key(name).key
    }

    #[test]
    fn strips_prefix_quality_tags_brackets_accents_and_punctuation() {
        assert_eq!(key("UK | Sky News HD"), "skynews");
        assert_eq!(key("BR | Telecine Ação [FHD]"), "telecineacao");
        assert_eq!(key("Discovery Channel (Backup) ᴴᴰ"), "discoverychannel");
        assert_eq!(key("A&E 4K"), "aande");
        assert_eq!(key("Sports+ 2"), "sportsplus2");
        assert_eq!(key("News Channel"), key("NewsChannel"));
    }

    #[test]
    fn keeps_the_west_feed_and_folds_east_into_the_main_feed() {
        let west = name_key("US | Movie Channel (West)");
        assert_eq!(west.key, "moviechannelwest");
        assert_eq!(west.base, "moviechannel");
        assert_eq!(west.feed, Feed::West);
        assert_eq!(key("Movie Channel Pacific HD"), "moviechannelwest");
        assert_eq!(key("Movie Channel East"), "moviechannel");
    }
}
