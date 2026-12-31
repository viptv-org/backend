use std::sync::LazyLock;

use live_model::Channel;
use live_xmltv::GuideChannel;
use regex::Regex;

use crate::{
    Feed, GuideIndex, GuideRef, Matcher, country::prefix_country, guide_country, name, name_key,
};

static LABEL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:\|\s*usa?\s*\||usa?\s*(?::\*?|\|)|usa\s+)\s*(?<station>[^|:]+)$")
        .unwrap_or_else(|e| panic!("{e}"))
});

static GROUP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:(?:\|\s*)?usa?\s*\|\s*|am\s*\|\s*usa\s+)(.+)$")
        .unwrap_or_else(|e| panic!("{e}"))
});

static US_STATION_ID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?<stem>[^@]+)\.us[0-9]*(?:@(?:[uf]?hd|sd|4k))?$")
        .unwrap_or_else(|e| panic!("{e}"))
});

static DELAY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\+\s*\d|\b(?:time ?shift|delay(?:ed)?)\b").unwrap_or_else(|e| panic!("{e}"))
});

fn opposite_editions(first: Feed, second: Feed) -> bool {
    matches!(
        (first, second),
        (Feed::West, Feed::East) | (Feed::East, Feed::West)
    )
}

fn group_conflict(group: &str, edition: Feed) -> bool {
    let category = GROUP
        .captures(group.trim())
        .and_then(|c| c.get(1))
        .map_or(group, |m| m.as_str());
    let lower = category.to_ascii_lowercase();
    lower.split('|').map(str::trim).any(|segment| {
        let prefix = segment.split_whitespace().next().unwrap_or_default();
        let word = prefix != segment && matches!(prefix, "my" | "in" | "it" | "me" | "no" | "is");
        (!word && prefix_country(prefix).is_some_and(|c| c != "us"))
            || matches!(
                segment,
                "canada" | "mexico" | "united kingdom" | "france" | "germany"
            )
            || opposite_editions(edition, name::feed_label(segment).feed)
    }) || DELAY.is_match(category)
        || lower.contains("24/7")
        || lower.contains("24x7")
        || lower.split(|c: char| !c.is_ascii_alphabetic()).any(|word| {
            matches!(
                word,
                "ppv" | "event" | "events" | "fast" | "loop" | "loops" | "choice" | "vod"
            )
        })
}

pub(crate) struct Evidence<'a> {
    pub(crate) native: Option<&'a GuideRef>,
    label: name::FeedLabel<'a>,
    require_native: bool,
    conflict: bool,
    variant: bool,
}

impl<'a> Evidence<'a> {
    pub(crate) fn new(channel: &'a Channel, index: &'a GuideIndex) -> Self {
        let label = name::feed_label(&channel.name);
        let us = LABEL.is_match(channel.name.trim());
        let id = channel.tvg_id.as_deref().unwrap_or_default();
        let conflict = (us || crate::us_relay(&channel.name))
            && (guide_country(id).is_some_and(|country| country != "us")
                || channel
                    .group
                    .as_deref()
                    .is_some_and(|group| group_conflict(group, label.feed))
                || DELAY.is_match(&channel.name)
                || opposite_editions(label.feed, id_edition(id)));
        let variant = us && name::has_variant(&channel.name);
        let native = if conflict || variant {
            None
        } else {
            scheduled_station(channel, index)
        };
        let require_native = label.feed == Feed::West
            && (label.short || (us && guide_country(id).as_deref() == Some("us")));
        Self {
            native,
            label,
            require_native,
            conflict,
            variant,
        }
    }

    pub(crate) fn allows_name_shift(&self) -> bool {
        self.label.feed == Feed::West && !self.label.short
    }

    pub(crate) fn allows(
        &self,
        index: &GuideIndex,
        guide: &GuideRef,
        matcher: Matcher,
        shift: i8,
    ) -> bool {
        if self.conflict && matcher != Matcher::AnyName {
            return false;
        }
        let by_name = matches!(
            matcher,
            Matcher::CountryName | Matcher::FastName | Matcher::FeedVariant
        );
        if by_name
            && (self.variant || (self.require_native && shift == 0 && self.native != Some(guide)))
        {
            return false;
        }
        let Some(station) = index.us_station(guide) else {
            return true;
        };
        let Some(edition) = station.edition else {
            return false;
        };
        if self.label.feed == Feed::West && shift == 0 && edition != Feed::West {
            return false;
        }
        edition != Feed::West || (self.label.feed != Feed::East && shift == 0)
    }
}

fn id_edition(id: &str) -> Feed {
    let Some((stem, _)) = id.rsplit_once('.') else {
        return Feed::Main;
    };
    let stem = stem.trim_end_matches(')').to_ascii_lowercase();
    if stem.ends_with("west") || stem.ends_with("pacific") {
        Feed::West
    } else if stem.ends_with("east") {
        Feed::East
    } else {
        Feed::Main
    }
}

pub(crate) struct Station {
    pub(crate) edition: Option<Feed>,
    name: Option<String>,
}

impl Station {
    pub(crate) fn from_guide(guide: &GuideChannel) -> Self {
        let mut edition = Some(id_edition(&guide.id));
        for name in &guide.names {
            let feed = name::feed_label(name).feed;
            if feed != Feed::Main {
                edition = edition
                    .filter(|f| *f == Feed::Main || *f == feed)
                    .map(|_| feed);
            }
        }
        let mut names = guide.names.iter().map(|name| station_name(name));
        let name = names
            .next()
            .flatten()
            .filter(|first| names.all(|n| n.as_ref() == Some(first)));
        Self { edition, name }
    }
}

fn station_name(label: &str) -> Option<String> {
    let base = name::feed_label(label).base.to_ascii_lowercase();
    if !base.bytes().all(|b| b.is_ascii_alphanumeric() || b == b' ') {
        return None;
    }
    let generic = [
        "news",
        "sports",
        "tv",
        "network",
        "music",
        "kids",
        "movies",
        "channel",
        "family",
        "action",
        "comedy",
        "entertainment",
    ];
    if base.len() < 5
        || !base
            .split_whitespace()
            .any(|word| word.bytes().any(|b| b.is_ascii_alphabetic()) && !generic.contains(&word))
    {
        return None;
    }
    Some(base)
}

fn scheduled_station<'a>(channel: &Channel, index: &'a GuideIndex) -> Option<&'a GuideRef> {
    let id = channel.tvg_id.as_deref()?;
    let label = name::feed_label(&channel.name);
    let established_west =
        crate::us_relay(&channel.name) && label.feed == Feed::West && !label.short;
    if !channel
        .group
        .as_deref()
        .map_or(established_west, |group| GROUP.is_match(group.trim()))
    {
        return None;
    }
    let name = LABEL
        .captures(channel.name.trim())?
        .name("station")?
        .as_str();
    let station = station_name(name)?;
    let key = name_key(name);
    let stem = US_STATION_ID
        .captures(id)?
        .name("stem")?
        .as_str()
        .to_ascii_lowercase();
    let base = station.replace(' ', "");
    let suffix = stem
        .strip_prefix(&base)?
        .trim_start_matches(['-', '_', ' ']);
    if !matches!(
        (key.feed, suffix),
        (_, "") | (Feed::East, "east") | (Feed::West, "west" | "pacific")
    ) {
        return None;
    }
    let mut exact = scheduled_names(index, &key.key, &station);
    if let Some(only) = exact.next() {
        return exact.next().is_none().then_some(only);
    }
    if label.feed != Feed::West
        || stem != base
        || channel.group.is_none()
        || station.split_whitespace().count() < 2
        || station.starts_with("the ")
    {
        return None;
    }
    let main = unique(scheduled_names(index, &key.base, &station))?;
    let article = format!("the {station}");
    if station_names(index, &format!("the{}", key.base), &article)
        .next()
        .is_some()
    {
        return None;
    }
    let pacific = unique(scheduled_names(index, &format!("the{}", key.key), &article))?;
    (main.feed == pacific.feed
        && main.id != pacific.id
        && index.us_station(main)?.edition == Some(Feed::Main)
        && index.us_station(pacific)?.edition == Some(Feed::West))
    .then_some(pacific)
}

fn scheduled_names<'a>(
    index: &'a GuideIndex,
    key: &str,
    station: &str,
) -> impl Iterator<Item = &'a GuideRef> {
    station_names(index, key, station).filter(|g| index.is_scheduled(&g.id))
}

fn station_names<'a>(
    index: &'a GuideIndex,
    key: &str,
    station: &str,
) -> impl Iterator<Item = &'a GuideRef> {
    index
        .by_name(key)
        .filter(|g| !g.fast && US_STATION_ID.is_match(&g.id))
        .filter(move |g| {
            index
                .us_station(g)
                .is_some_and(|s| s.name.as_deref() == Some(station))
        })
}

fn unique<'a>(mut found: impl Iterator<Item = &'a GuideRef>) -> Option<&'a GuideRef> {
    let only = found.next()?;
    found.next().is_none().then_some(only)
}
