mod display;
mod length;
mod parse;

use chrono::{DateTime, Duration, NaiveDateTime, NaiveTime, TimeZone, Utc};
use chrono_tz::Tz;
use live_model::{Channel, GuideSource, Programme};
use serde::Serialize;

pub use display::display_name;
pub use parse::parse;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Slot {
    Scheduled {
        title: String,
        start: Option<SlotTime>,
    },
    Empty,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotTime {
    At(NaiveDateTime),
    Clock { time: NaiveTime, zone: Option<Tz> },
}

pub struct EventClock {
    pub zone: Tz,
    pub now: DateTime<Utc>,
    pub placeholder_after: Duration,
}

impl EventClock {
    pub fn new(zone: Tz, now: DateTime<Utc>) -> Self {
        Self {
            zone,
            now,
            placeholder_after: Duration::days(365),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EventGuide {
    Programme(Programme),
    Untimed { title: String },
    NothingScheduled(Emptiness),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Emptiness {
    EmptySlot,
    PlaceholderDate,
}

pub fn guide(channel: &Channel, clock: &EventClock) -> Option<EventGuide> {
    Some(match parse(&channel.name)? {
        Slot::Empty => EventGuide::NothingScheduled(Emptiness::EmptySlot),
        Slot::Scheduled { title, start: None } => EventGuide::Untimed { title },
        Slot::Scheduled {
            title,
            start: Some(time),
        } => {
            let Some(start) = resolve(time, clock) else {
                return Some(EventGuide::Untimed { title });
            };
            if start - clock.now > clock.placeholder_after {
                return Some(EventGuide::NothingScheduled(Emptiness::PlaceholderDate));
            }
            let end = start + length::for_event(&title, &channel.name);
            EventGuide::Programme(Programme {
                channel_id: channel.id.clone(),
                title,
                description: None,
                start,
                end,
                source: GuideSource::EventName,
            })
        }
    })
}

fn resolve(time: SlotTime, clock: &EventClock) -> Option<DateTime<Utc>> {
    match time {
        SlotTime::At(local) => in_zone(clock.zone, local),
        SlotTime::Clock { time, zone } => {
            let zone = zone.unwrap_or(clock.zone);
            let today = clock.now.with_timezone(&zone).date_naive();
            in_zone(zone, today.and_time(time))
        }
    }
}

fn in_zone(zone: Tz, local: NaiveDateTime) -> Option<DateTime<Utc>> {
    zone.from_local_datetime(&local)
        .earliest()
        .map(|t| t.with_timezone(&Utc))
}
