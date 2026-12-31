mod callsign;
mod country;
mod index;
mod name;
mod overrides;
mod us;

use live_model::Channel;
use serde::Serialize;

pub use callsign::call_sign;
pub use country::{channel_country, guide_country};
pub use index::{GuideIndex, GuideRef};
pub use name::{Feed, NameKey, name_key};
pub use overrides::{Choice, Override, Overrides};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    High,
    Medium,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Matcher {
    TvgId,
    FeedVariant,
    CallSign,
    CountryName,
    FastName,
    AnyName,
}

impl Matcher {
    pub const ALL: [Self; 6] = [
        Self::TvgId,
        Self::FeedVariant,
        Self::CallSign,
        Self::CountryName,
        Self::FastName,
        Self::AnyName,
    ];

    pub fn confidence(self) -> Confidence {
        match self {
            Self::AnyName => Confidence::Medium,
            _ => Confidence::High,
        }
    }
}

pub const WEST_SHIFT_HOURS: i8 = 3;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Match {
    pub guide: GuideRef,
    pub matcher: Matcher,
    pub shift_hours: i8,
}

impl Match {
    pub fn confidence(&self) -> Confidence {
        self.matcher.confidence()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resolution {
    Applied(Match),
    Suggested(Match),
    Pinned(String),
    NoGuide,
    Unmatched,
}

pub fn resolve(channel: &Channel, index: &GuideIndex, overrides: &Overrides) -> Resolution {
    match overrides.choice(channel) {
        Some(Choice::Guide(id)) => return Resolution::Pinned(id.clone()),
        Some(Choice::NoGuide) => return Resolution::NoGuide,
        None => {}
    }
    match best(channel, index) {
        Some(m) if m.confidence() == Confidence::High => Resolution::Applied(m),
        Some(m) => Resolution::Suggested(m),
        None => Resolution::Unmatched,
    }
}

pub fn best(channel: &Channel, index: &GuideIndex) -> Option<Match> {
    let all = candidates(channel, index);
    let pick = |confidence: Confidence| {
        let mut of = all.iter().filter(|m| m.confidence() == confidence);
        of.clone()
            .find(|m| index.is_scheduled(&m.guide.id))
            .or_else(|| of.next())
    };
    pick(Confidence::High)
        .or_else(|| pick(Confidence::Medium))
        .cloned()
}

pub fn candidates(channel: &Channel, index: &GuideIndex) -> Vec<Match> {
    let key = name_key(&channel.name);
    let evidence = us::Evidence::new(channel, index);
    let mut out: Vec<Match> = Vec::new();
    let mut add = |guide: &GuideRef, matcher: Matcher, shift_hours| {
        if !evidence.allows(index, guide, matcher, shift_hours) {
            return;
        }
        if !out.iter().any(|m| m.guide.id == guide.id) {
            out.push(Match {
                guide: guide.clone(),
                matcher,
                shift_hours,
            });
        }
    };
    if let Some(tvg_id) = channel.tvg_id.as_deref() {
        for g in index
            .by_id(tvg_id)
            .into_iter()
            .chain(index.by_loose_id(tvg_id))
        {
            add(g, Matcher::TvgId, 0);
        }
        if let Some(g) = evidence.native {
            add(g, Matcher::CountryName, 0);
        }
        if let Some(base) = west_base(tvg_id) {
            for g in index
                .by_id(&base)
                .into_iter()
                .chain(index.by_loose_id(&base))
            {
                add(g, Matcher::FeedVariant, WEST_SHIFT_HOURS);
            }
        }
    }
    if let Some(call) = call_sign(&channel.name) {
        for g in index.by_call_sign(&call) {
            add(g, Matcher::CallSign, 0);
        }
    }
    if key.key.is_empty() {
        return out;
    }
    let mut keys = vec![(key.key.clone(), 0)];
    let country = channel_country(&channel.name);
    if evidence.allows_name_shift() && (channel.tvg_id.is_none() || country != Some("us")) {
        keys.push((key.base.clone(), WEST_SHIFT_HOURS));
    }
    for (k, shift) in &keys {
        for g in index.by_name(k) {
            if country.is_some() && g.country.as_deref() == country {
                add(g, Matcher::CountryName, *shift);
            }
        }
    }
    if us_relay(&channel.name) {
        let fast: Vec<&GuideRef> = index.by_name(&key.key).filter(|g| g.fast).collect();
        let one_per_feed = fast
            .iter()
            .enumerate()
            .all(|(i, g)| fast[..i].iter().all(|other| other.feed != g.feed));
        if let (Some(g), true) = (fast.first(), one_per_feed) {
            add(g, Matcher::FastName, 0);
        }
    }
    for (k, shift) in &keys {
        for g in index.by_name(k) {
            add(g, Matcher::AnyName, *shift);
        }
    }
    out
}

fn us_relay(name: &str) -> bool {
    name.split_once('|').is_some_and(|(prefix, _)| {
        ["US", "USA"]
            .iter()
            .any(|us| prefix.trim().eq_ignore_ascii_case(us))
    })
}

fn west_base(tvg_id: &str) -> Option<String> {
    let id = tvg_id.split('@').next().unwrap_or(tvg_id);
    let (stem, suffix) = id.rsplit_once('.')?;
    let lower = stem.to_ascii_lowercase();
    ["pacific", "west"].iter().find_map(|feed| {
        let base = lower.strip_suffix(feed)?;
        let base = base.trim_end_matches(['-', '_', ' ']);
        (!base.is_empty()).then(|| format!("{}.{suffix}", &stem[..base.len()]))
    })
}

#[cfg(test)]
mod tests {
    use super::west_base;

    #[test]
    fn west_feed_ids_map_to_their_base() {
        assert_eq!(
            west_base("MovieChannelPacific.us").as_deref(),
            Some("MovieChannel.us")
        );
        assert_eq!(
            west_base("MovieChannel-West.us@HD").as_deref(),
            Some("MovieChannel.us")
        );
        assert_eq!(west_base("MovieChannel.us"), None);
        assert_eq!(west_base("West.us"), None);
    }
}
