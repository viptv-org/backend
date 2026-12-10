#![allow(clippy::unwrap_used, clippy::unnecessary_wraps)]

use chrono::{DateTime, Duration, NaiveDate, NaiveTime, TimeZone, Utc};
use chrono_tz::{America, Tz, UTC};
use live_events::{Emptiness, EventClock, EventGuide, Slot, SlotTime, guide, parse};
use live_model::{Channel, GuideSource};

fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> SlotTime {
    SlotTime::At(
        NaiveDate::from_ymd_opt(y, mo, d)
            .unwrap()
            .and_hms_opt(h, mi, s)
            .unwrap(),
    )
}

fn clock(h: u32, m: u32, zone: Option<Tz>) -> SlotTime {
    SlotTime::Clock {
        time: NaiveTime::from_hms_opt(h, m, 0).unwrap(),
        zone,
    }
}

fn scheduled(title: &str, start: Option<SlotTime>) -> Option<Slot> {
    Some(Slot::Scheduled {
        title: title.to_owned(),
        start,
    })
}

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 10, 15, 0, 0).unwrap()
}

#[test]
fn timestamped_slot_gives_title_and_start() {
    assert_eq!(
        parse("US (Sports+ 214) | NHL: CHI vs. WPG (2026-12-10 18:31:00)"),
        scheduled("NHL: CHI vs. WPG", Some(at(2026, 12, 10, 18, 31, 0)))
    );
    assert_eq!(
        parse("XX | Fight Pass 03: UFC 300 [2026-12-12 22:00]"),
        scheduled("UFC 300", Some(at(2026, 12, 12, 22, 0, 0)))
    );
    assert_eq!(
        parse("Game Pack 07 - A vs. B 2026-12-11T01:05"),
        scheduled("Game Pack 07 - A vs. B", Some(at(2026, 12, 11, 1, 5, 0)))
    );
}

#[test]
fn timestamp_without_title_uses_the_channel_label() {
    assert_eq!(
        parse("US (Sports+ 214) | (2099-01-01 00:00:00)"),
        scheduled("US (Sports+ 214)", Some(at(2099, 1, 1, 0, 0, 0)))
    );
}

#[test]
fn numbered_slot_with_clock_time() {
    assert_eq!(
        parse("Streamer+ 02: 1PM A vs. B"),
        scheduled("A vs. B", Some(clock(13, 0, None)))
    );
    assert_eq!(
        parse("US | Hoops 11: 7:30 pm ET - A @ B"),
        scheduled("A @ B", Some(clock(19, 30, Some(America::New_York))))
    );
    assert_eq!(
        parse("Event 05: 12AM PT: Late Match"),
        scheduled("Late Match", Some(clock(0, 0, Some(America::Los_Angeles))))
    );
    assert_eq!(
        parse("Soccer 04: 18:00 Home v Away"),
        scheduled("Home v Away", Some(clock(18, 0, None)))
    );
}

#[test]
fn numbered_slot_with_title_only() {
    assert_eq!(parse("Streamer+ 09: A vs. B"), scheduled("A vs. B", None));
    assert_eq!(
        parse("Event 12: 13PM Not A Time"),
        scheduled("13PM Not A Time", None)
    );
}

#[test]
fn empty_slots() {
    for name in [
        "NBA 08:",
        "Event 24:",
        "US | NFL 01:  ",
        "Streamer+ 102: --",
    ] {
        assert_eq!(parse(name), Some(Slot::Empty), "{name}");
    }
}

#[test]
fn linear_channels_are_not_event_slots() {
    for name in [
        "GA | ATLANTA | FOX - WAGA",
        "UK | News 24 HD",
        "ABC Miami 10 (WPLG)",
        "DE | Sport 1+",
        "Channel 5",
        "News at 10:30",
        "08:",
    ] {
        assert_eq!(parse(name), None, "{name}");
    }
}

#[test]
fn timed_slot_becomes_a_programme_in_the_configured_zone() {
    let channel = Channel::named(
        "s1",
        "US (Sports+ 214) | NHL: CHI vs. WPG (2026-12-10 18:31:00)",
    );
    let Some(EventGuide::Programme(p)) =
        guide(&channel, &EventClock::new(America::New_York, now()))
    else {
        panic!("no programme");
    };
    assert_eq!(p.channel_id, "s1");
    assert_eq!(p.title, "NHL: CHI vs. WPG");
    assert_eq!(
        p.start,
        Utc.with_ymd_and_hms(2026, 12, 10, 23, 31, 0).unwrap()
    );
    assert_eq!(p.end - p.start, Duration::hours(3));
    assert_eq!(p.source, GuideSource::EventName);

    let Some(EventGuide::Programme(utc)) = guide(&channel, &EventClock::new(UTC, now())) else {
        panic!("no programme");
    };
    assert_eq!(
        utc.start,
        Utc.with_ymd_and_hms(2026, 12, 10, 18, 31, 0).unwrap()
    );
}

#[test]
fn clock_slot_lands_on_today_in_its_zone() {
    let channel = Channel::named("s2", "Streamer+ 02: 1PM ET NFL: A vs. B");
    let Some(EventGuide::Programme(p)) = guide(&channel, &EventClock::new(UTC, now())) else {
        panic!("no programme");
    };
    assert_eq!(
        p.start,
        Utc.with_ymd_and_hms(2026, 12, 10, 18, 0, 0).unwrap()
    );
    assert_eq!(p.end - p.start, Duration::minutes(210));
}

#[test]
fn far_future_date_is_a_placeholder() {
    let channel = Channel::named("s3", "US (Sports+ 214) | (2099-01-01 00:00:00)");
    assert_eq!(
        guide(&channel, &EventClock::new(UTC, now())),
        Some(EventGuide::NothingScheduled(Emptiness::PlaceholderDate))
    );
}

#[test]
fn empty_and_untimed_slots() {
    let clock = EventClock::new(UTC, now());
    assert_eq!(
        guide(&Channel::named("s4", "NBA 08:"), &clock),
        Some(EventGuide::NothingScheduled(Emptiness::EmptySlot))
    );
    assert_eq!(
        guide(&Channel::named("s5", "Streamer+ 09: A vs. B"), &clock),
        Some(EventGuide::Untimed {
            title: "A vs. B".to_owned()
        })
    );
    assert_eq!(
        guide(&Channel::named("s6", "UK | News 24 HD"), &clock),
        None
    );
}

#[test]
fn nonexistent_local_time_stays_untimed() {
    let channel = Channel::named("s7", "Event 01: A vs. B (2026-03-08 02:30:00)");
    assert_eq!(
        guide(&channel, &EventClock::new(America::New_York, now())),
        Some(EventGuide::Untimed {
            title: "A vs. B".to_owned()
        })
    );
}

#[test]
fn event_segment_slots_parse_like_numbered_slots() {
    assert_eq!(parse("XX+ | Event 45"), Some(Slot::Empty));
    assert_eq!(parse("Event 45"), Some(Slot::Empty));
    assert_eq!(
        parse("XX+ | Event 6 | 6PM NCAA Hockey: A vs. B"),
        scheduled("NCAA Hockey: A vs. B", Some(clock(18, 0, None)))
    );
    assert_eq!(
        parse("XX+ | Event 3 | 1:48PM League: A vs. B"),
        scheduled("League: A vs. B", Some(clock(13, 48, None)))
    );
    assert_eq!(
        parse("XX+ | Event 2 | Studio Show"),
        scheduled("Studio Show", None)
    );
}

#[test]
fn event_words_in_linear_names_are_not_slots() {
    assert_eq!(parse("US | Events TV"), None);
    assert_eq!(parse("US | Event 6 Network | News"), None);
}
