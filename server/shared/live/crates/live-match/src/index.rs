use std::collections::{HashMap, HashSet};

use live_xmltv::GuideChannel;
use serde::Serialize;

use crate::callsign::guide_call_signs;
use crate::{guide_country, name_key, us};

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct GuideRef {
    pub feed: String,
    pub id: String,
    pub country: Option<String>,
    pub fast: bool,
}

#[derive(Default)]
pub struct GuideIndex {
    guides: Vec<GuideRef>,
    ids: HashMap<String, usize>,
    loose_ids: HashMap<String, Vec<usize>>,
    names: HashMap<String, Vec<usize>>,
    us_stations: HashMap<usize, us::Station>,
    call_signs: HashMap<String, Vec<(u8, usize)>>,
    scheduled: HashSet<usize>,
}

impl GuideIndex {
    pub fn add(&mut self, feed: &str, channel: &GuideChannel) {
        self.insert(feed, channel, false);
    }

    pub fn add_fast(&mut self, feed: &str, channel: &GuideChannel) {
        self.insert(feed, channel, true);
    }

    fn insert(&mut self, feed: &str, channel: &GuideChannel, fast: bool) {
        let id_key = id_key(&channel.id);
        if id_key.is_empty() || self.ids.contains_key(&id_key) {
            return;
        }
        let at = self.guides.len();
        self.guides.push(GuideRef {
            feed: feed.to_owned(),
            id: channel.id.clone(),
            country: guide_country(&channel.id),
            fast,
        });
        self.ids.insert(id_key, at);
        if let Some(loose) = loose_id(&channel.id) {
            self.loose_ids.entry(loose).or_default().push(at);
        }
        if self.guides[at].country.as_deref() == Some("us") {
            self.us_stations
                .insert(at, us::Station::from_guide(channel));
        }
        for name in &channel.names {
            let key = name_key(name).key;
            if key.is_empty() {
                continue;
            }
            let entry = self.names.entry(key).or_default();
            if !entry.contains(&at) {
                entry.push(at);
            }
        }
        for found in guide_call_signs(&channel.id, &channel.names) {
            self.call_signs
                .entry(found.call)
                .or_default()
                .push((found.sub, at));
        }
    }

    pub fn mark_scheduled(&mut self, id: &str) {
        if let Some(&at) = self.ids.get(&id_key(id)) {
            self.scheduled.insert(at);
        }
    }

    pub fn is_scheduled(&self, id: &str) -> bool {
        self.ids
            .get(&id_key(id))
            .is_some_and(|at| self.scheduled.contains(at))
    }

    pub fn scheduled_len(&self) -> usize {
        self.scheduled.len()
    }

    pub fn len(&self) -> usize {
        self.guides.len()
    }

    pub fn is_empty(&self) -> bool {
        self.guides.is_empty()
    }

    pub fn by_id(&self, id: &str) -> Option<&GuideRef> {
        self.ids.get(&id_key(id)).map(|&i| &self.guides[i])
    }

    pub(crate) fn us_station(&self, guide: &GuideRef) -> Option<&us::Station> {
        self.us_stations.get(self.ids.get(&id_key(&guide.id))?)
    }

    pub fn by_loose_id(&self, id: &str) -> impl Iterator<Item = &GuideRef> {
        loose_id(id)
            .and_then(|k| self.loose_ids.get(&k))
            .into_iter()
            .flatten()
            .map(|&i| &self.guides[i])
    }

    pub fn by_name(&self, key: &str) -> impl Iterator<Item = &GuideRef> {
        self.names
            .get(key)
            .into_iter()
            .flatten()
            .map(|&i| &self.guides[i])
    }

    pub fn by_call_sign(&self, call: &str) -> Vec<&GuideRef> {
        let mut found: Vec<(u8, usize)> = self.call_signs.get(call).cloned().unwrap_or_default();
        found.sort_by_key(|(sub, at)| (u8::from(*sub > 1), *sub, *at));
        found.dedup_by_key(|(_, at)| *at);
        found.into_iter().map(|(_, i)| &self.guides[i]).collect()
    }
}

fn loose_id(id: &str) -> Option<String> {
    let country = guide_country(id)?;
    let id = id.split('@').next().unwrap_or(id);
    let (stem, _) = id.rsplit_once('.')?;
    let stem: String = stem
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_ascii_lowercase();
    (!stem.is_empty()).then(|| format!("{stem}.{country}"))
}

fn id_key(id: &str) -> String {
    id.split('@').next().unwrap_or(id).trim().to_lowercase()
}
