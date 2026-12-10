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
        Feed::Main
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
