use std::sync::LazyLock;

use regex::{Captures, Regex};

use crate::parse::{NUMBERED, STAMP, clean, regex};
use crate::{Slot, parse};

static BRACKETED: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"^(?:[A-Za-z]{2,3}\s*)?\((?P<network>[^()]*?\S)\s+(?P<num>\d{1,4})\)$")
});

static EVENT_LEAD: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?i)^event\s*(?P<num>\d{1,3})\s*:?\s*(?P<rest>.*)$"));

const NETWORKS: &[(&str, &str)] = &[("FLSP", "FloSports"), ("OPTUS", "Optus"), ("MILB", "MiLB")];

pub fn display_name(name: &str) -> Option<String> {
    let slot = parse(name)?;
    let (network, number, has_title) = label(name.trim())?;
    let network = NETWORKS
        .iter()
        .find(|(code, _)| code.eq_ignore_ascii_case(network))
        .map_or(network, |(_, full)| full);
    let label = format!("{network} {number}");
    Some(match slot {
        Slot::Scheduled { title, .. } if has_title && title != label => {
            format!("{label} · {title}")
        }
        _ => label,
    })
}

fn label(name: &str) -> Option<(&str, u32, bool)> {
    let body = STAMP.find(name).map_or(name, |m| &name[..m.start()]);
    let segments: Vec<&str> = body.split('|').map(str::trim).collect();
    let more_after = |i: usize| segments[i + 1..].iter().any(|s| !clean(s).is_empty());
    if let Some(c) = BRACKETED.captures(segments[0]) {
        return Some((c.name("network")?.as_str(), number(&c)?, more_after(0)));
    }
    for (i, segment) in segments.iter().enumerate().skip(1) {
        if let Some(c) = EVENT_LEAD.captures(segment) {
            let rest = clean(c.name("rest").map_or("", |m| m.as_str()));
            return Some((
                segments[i - 1],
                number(&c)?,
                !rest.is_empty() || more_after(i),
            ))
            .filter(|(network, ..)| !network.is_empty());
        }
    }
    let c = NUMBERED.captures(segments.last()?)?;
    let network = clean(c.name("label")?.as_str());
    let rest = clean(c.name("rest").map_or("", |m| m.as_str()));
    Some((network, number(&c)?, !rest.is_empty())).filter(|(network, ..)| !network.is_empty())
}

fn number(c: &Captures<'_>) -> Option<u32> {
    c.name("num")?.as_str().parse().ok()
}
