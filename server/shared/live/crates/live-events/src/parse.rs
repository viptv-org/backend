use std::sync::LazyLock;

use chrono::{NaiveDate, NaiveDateTime, NaiveTime};
use chrono_tz::Tz;
use regex::{Captures, Regex};

use crate::{Slot, SlotTime};

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|e| panic!("{pattern}: {e}"))
}

static STAMP: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"[\(\[]?\s*(?P<date>\d{4}-\d{2}-\d{2})[ T](?P<h>\d{1,2}):(?P<m>\d{2})(?::(?P<s>\d{2}))?\s*[\)\]]?\s*$",
    )
});

static NUMBERED: LazyLock<Regex> =
    LazyLock::new(|| regex(r"^(?P<label>.*?\D)\s*(?P<num>\d{1,3})\s*:(?:\s+(?P<rest>.*))?$"));

static EVENT_SEGMENT: LazyLock<Regex> = LazyLock::new(|| regex(r"(?i)^event\s*\d{1,3}$"));

static CLOCK: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?ix)^
        (?:
            (?P<h12>\d{1,2})(?::(?P<m12>\d{2}))?\s*(?P<ampm>[ap])\.?m\.?
          | (?P<h24>\d{1,2}):(?P<m24>\d{2})
        )
        (?:\s*(?P<zone>et|est|edt|ct|cst|cdt|mt|mst|mdt|pt|pst|pdt|gmt|bst|uk|utc))?
        (?:\s+|\s*[-–|:]\s*|$)
        (?P<rest>.*)$",
    )
});

pub fn parse(name: &str) -> Option<Slot> {
    let name = name.trim();
    if let Some(stamp) = STAMP.captures(name) {
        let at = stamp_time(&stamp)?;
        let before = clean(&name[..stamp.get(0).map_or(name.len(), |m| m.start())]);
        let title = event_title(before).unwrap_or_else(|| before.to_owned());
        return Some(Slot::Scheduled {
            title,
            start: Some(SlotTime::At(at)),
        });
    }

    let rest = slot_rest(name)?;
    if rest.is_empty() {
        return Some(Slot::Empty);
    }
    Some(match CLOCK.captures(rest) {
        Some(clock) => {
            let title = clean(clock.name("rest").map_or("", |m| m.as_str()));
            match clock_time(&clock) {
                Some(time) if !title.is_empty() => Slot::Scheduled {
                    title: title.to_owned(),
                    start: Some(time),
                },
                _ => Slot::Scheduled {
                    title: rest.to_owned(),
                    start: None,
                },
            }
        }
        None => Slot::Scheduled {
            title: rest.to_owned(),
            start: None,
        },
    })
}

fn slot_rest(name: &str) -> Option<&str> {
    let mut segments = name.rsplit('|').map(str::trim);
    let last = segments.next().unwrap_or(name);
    if EVENT_SEGMENT.is_match(last) {
        return Some("");
    }
    if segments.next().is_some_and(|s| EVENT_SEGMENT.is_match(s)) && segments.next().is_some() {
        return Some(clean(last));
    }
    let numbered = NUMBERED.captures(last)?;
    Some(clean(numbered.name("rest").map_or("", |m| m.as_str())))
}

fn event_title(before_stamp: &str) -> Option<String> {
    let last = before_stamp.rsplit('|').next()?.trim();
    if last.is_empty() {
        return None;
    }
    let title = NUMBERED
        .captures(last)
        .and_then(|c| c.name("rest").map(|m| clean(m.as_str())))
        .filter(|rest| !rest.is_empty())
        .unwrap_or_else(|| clean(last));
    Some(title.to_owned())
}

fn clean(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || matches!(c, '|' | '-' | '–' | ':' | '@'))
}

fn stamp_time(c: &Captures<'_>) -> Option<NaiveDateTime> {
    let date = NaiveDate::parse_from_str(c.name("date")?.as_str(), "%Y-%m-%d").ok()?;
    let time = NaiveTime::from_hms_opt(
        number(c, "h")?,
        number(c, "m")?,
        number(c, "s").unwrap_or(0),
    )?;
    Some(date.and_time(time))
}

fn clock_time(c: &Captures<'_>) -> Option<SlotTime> {
    let time = if let Some(ampm) = c.name("ampm") {
        let hour = number(c, "h12")?;
        if !(1..=12).contains(&hour) {
            return None;
        }
        let pm = ampm.as_str().eq_ignore_ascii_case("p");
        NaiveTime::from_hms_opt(
            hour % 12 + if pm { 12 } else { 0 },
            number(c, "m12").unwrap_or(0),
            0,
        )?
    } else {
        NaiveTime::from_hms_opt(number(c, "h24")?, number(c, "m24")?, 0)?
    };
    let zone = c.name("zone").and_then(|z| zone(z.as_str()));
    Some(SlotTime::Clock { time, zone })
}

fn zone(abbreviation: &str) -> Option<Tz> {
    Some(match abbreviation.to_ascii_lowercase().as_str() {
        "et" | "est" | "edt" => chrono_tz::America::New_York,
        "ct" | "cst" | "cdt" => chrono_tz::America::Chicago,
        "mt" | "mst" | "mdt" => chrono_tz::America::Denver,
        "pt" | "pst" | "pdt" => chrono_tz::America::Los_Angeles,
        "uk" | "bst" => chrono_tz::Europe::London,
        "gmt" | "utc" => chrono_tz::UTC,
        _ => return None,
    })
}

fn number(c: &Captures<'_>, name: &str) -> Option<u32> {
    c.name(name)?.as_str().parse().ok()
}
