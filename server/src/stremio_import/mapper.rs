use super::*;

use base64::{engine::general_purpose::STANDARD, Engine};
use flate2::read::ZlibDecoder;
use std::{collections::HashSet, io::Read};

const MAX_BITFIELD_BYTES: usize = 8192;

pub(super) struct OrderedVideo {
    pub id: String,
    pub coordinate: Option<(i64, i64)>,
}

pub(super) fn stremio_order(meta: &Value) -> Option<Vec<OrderedVideo>> {
    let videos = meta["videos"]
        .as_array()
        .filter(|v| !v.is_empty() && v.len() <= 2000)?;
    let mut ids = HashSet::new();
    let mut ordered = Vec::with_capacity(videos.len());
    for video in videos {
        let id = video["id"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 512)?;
        let number = |v: &Value| -> Option<Option<i64>> {
            match v {
                Value::Null => Some(None),
                v => v.as_i64().filter(|n| (0..=100000).contains(n)).map(Some),
            }
        };
        let coordinate = match (number(&video["season"])?, number(&video["episode"])?) {
            (Some(season), Some(episode)) => Some((season, episode)),
            _ => None,
        };
        let released = video["released"]
            .as_str()
            .and_then(|v| chrono::DateTime::parse_from_rfc3339(v).ok())
            .map(|d| d.timestamp_millis());
        if !ids.insert(id) {
            return None;
        }
        ordered.push((
            coordinate.map_or((i64::MIN, i64::MIN), |c| c),
            released.unwrap_or(i64::MIN),
            OrderedVideo { id: id.to_owned(), coordinate },
        ));
    }
    ordered.sort_by_key(|(coordinate, released, _)| (*coordinate, *released));
    Some(ordered.into_iter().map(|(_, _, video)| video).collect())
}

pub(super) enum Bitfield {
    Episodes(Vec<(String, i64, i64)>),
    MetadataMissing,
    AnchorMissing,
}

impl Bitfield {
    pub(super) fn reason(&self) -> Option<&'static str> {
        match self {
            Self::Episodes(_) => None,
            Self::MetadataMissing => Some("episode_metadata_missing"),
            Self::AnchorMissing => Some("watched_anchor_missing"),
        }
    }
}

pub(super) fn decode_bitfield(field: &str, title: &str, meta: Option<&Value>) -> Bitfield {
    let Some(ordered) = meta.and_then(stremio_order) else {
        return Bitfield::MetadataMissing;
    };
    decode_ordered(field, title, &ordered).map_or(Bitfield::AnchorMissing, Bitfield::Episodes)
}

pub(super) fn verified_episodes(field: &str, title: &str, meta: &Value) -> Option<Vec<(String, i64, i64)>> {
    decode_ordered(field, title, &stremio_order(meta)?)
}

fn decode_ordered(field: &str, title: &str, ordered: &[OrderedVideo]) -> Option<Vec<(String, i64, i64)>> {
    let (prefix, encoded) = field.rsplit_once(':')?;
    let (anchor, length) = prefix.rsplit_once(':')?;
    let length = length.parse::<i64>().ok().filter(|n| (1..=65536).contains(n))?;
    let anchor_index = ordered.iter().position(|video| video.id == anchor)? as i64;
    let compressed = STANDARD.decode(encoded).ok().filter(|v| v.len() <= MAX_BITFIELD_BYTES)?;
    let mut bytes = Vec::new();
    ZlibDecoder::new(compressed.as_slice())
        .take(MAX_BITFIELD_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > MAX_BITFIELD_BYTES {
        return None;
    }
    let offset = length - anchor_index - 1;
    let mut result = Vec::new();
    for (index, video) in ordered.iter().enumerate() {
        let previous = index as i64 + offset;
        if previous < 0 || previous >= ordered.len() as i64 {
            continue;
        }
        let previous = previous as usize;
        let set = bytes
            .get(previous / 8)
            .is_some_and(|byte| byte & (1 << (previous % 8)) != 0);
        let Some((season, episode_number)) = video.coordinate.filter(|_| set) else {
            continue;
        };
        if imdb(title) && episode(&video.id, title) != Some((season, episode_number)) {
            return None;
        }
        result.push((video.id.clone(), season, episode_number));
    }
    Some(result)
}
#[derive(Clone)]
pub(super) struct Candidate {
    pub kind: String,
    pub id: String,
    pub title: String,
    pub name: String,
    pub favorite: bool,
    pub progress: Option<Progress>,
    pub season_ids: SeasonIds,
}
#[derive(Clone, Default)]
pub(super) struct SeasonIds {
    pub titles: Vec<String>,
    pub rows: Vec<String>,
}
#[derive(Clone)]
pub(super) struct Progress {
    pub position: f64,
    pub duration: f64,
    pub timestamp: i64,
    pub context: Value,
}

fn imdb(id: &str) -> bool {
    id.strip_prefix("tt").is_some_and(|digits| {
        (5..=12).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit())
    })
}
pub(super) fn poster(title: &str) -> Option<String> {
    crate::engine_v3::art::poster_url(title)
}
fn episode(id: &str, title: &str) -> Option<(i64, i64)> {
    let parts: Vec<_> = id.split(':').collect();
    if parts.len() != 3 || parts[0] != title {
        return None;
    }
    let number = |s: &str| {
        if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        s.parse::<i64>().ok().filter(|n| (0..=100000).contains(n))
    };
    Some((number(parts[1])?, number(parts[2])?))
}
fn milliseconds(v: &Value) -> Option<f64> {
    v.as_u64()
        .filter(|n| *n <= 1_000_000_000)
        .map(|n| n as f64 / 1000.0)
}
fn timestamp(v: &Value, now: i64) -> Option<i64> {
    let date = chrono::DateTime::parse_from_rfc3339(v.as_str()?).ok()?;
    let seconds = date.timestamp();
    (seconds > 0 && date.timestamp_millis() <= now.checked_mul(1000)?).then_some(seconds)
}

fn watched_flag(state: &Value) -> bool {
    let positive = |v: &Value| v.as_u64().is_some_and(|n| n > 0) || v.as_bool() == Some(true);
    positive(&state["timesWatched"]) || positive(&state["flaggedWatched"])
}

pub(super) fn removed_without_history(item: &Value) -> bool {
    let state = &item["state"];
    item["removed"].as_bool().unwrap_or(false)
        && milliseconds(&state["timeOffset"]).unwrap_or(0.0) == 0.0
        && !watched_flag(state)
        && !state["watched"].as_str().is_some_and(|s| !s.is_empty())
}

pub(super) fn map(
    items: &[Value],
    library: bool,
    history: bool,
    now: i64,
) -> (Vec<Candidate>, Summary) {
    map_verified(items, library, history, now, &HashMap::new())
}

pub(super) fn map_verified(
    items: &[Value],
    library: bool,
    history: bool,
    now: i64,
    metadata: &HashMap<(String, String), Value>,
) -> (Vec<Candidate>, Summary) {
    let mut result = Vec::new();
    let mut summary = Summary {
        source_items: items.len(),
        ..Default::default()
    };
    let mut identities = HashMap::new();
    for item in items {
        if let (Some(kind), Some(id)) = (item["type"].as_str(), item["_id"].as_str()) {
            *identities.entry((kind, id)).or_insert(0usize) += 1;
        }
    }
    for item in items {
        let state = &item["state"];
        let Some(id) = item["_id"].as_str() else {
            summary.skipped_items += 1;
            continue;
        };
        let kind = item["type"].as_str().unwrap_or("");
        if !matches!(kind, "movie" | "series") || !state.is_object() {
            summary.skipped_items += 1;
            continue;
        }
        if result.len() + 2 > 20_000 {
            summary.needs_review += 1;
            continue;
        }
        let removed = item["removed"].as_bool().unwrap_or(false);
        let temp = item["temp"].as_bool().unwrap_or(false);
        let offset = milliseconds(&state["timeOffset"]);
        let duration = milliseconds(&state["duration"]);
        let watched = watched_flag(state);
        let bitfield = state["watched"].as_str().is_some_and(|s| !s.is_empty());
        if removed_without_history(item) {
            summary.skipped_items += 1;
            continue;
        }
        if !(imdb(id) || metadata.contains_key(&(kind.to_owned(), id.to_owned())))
            || identities.get(&(kind, id)).copied().unwrap_or(0) != 1
        {
            summary.needs_review += 1;
            continue;
        }
        let Some(name) = item["name"].as_str().filter(|s| {
            !s.trim().is_empty()
                && s.len() <= 512
                && !s.chars().any(char::is_control)
                && !s.contains("://")
                && !s.contains('@')
        }) else {
            summary.needs_review += 1;
            continue;
        };
        let favorite = library && !removed && !temp;
        let mut candidate = Candidate {
            kind: kind.into(),
            id: id.into(),
            title: id.into(),
            name: name.into(),
            favorite,
            progress: None,
            season_ids: Default::default(),
        };
        if history {
            let completed = match state["watched"].as_str() {
                Some(field) if kind == "series" && bitfield => {
                    match decode_bitfield(field, id, metadata.get(&(kind.to_owned(), id.to_owned()))) {
                        Bitfield::Episodes(episodes) => Some(episodes),
                        _ => None,
                    }
                }
                _ => None,
            };
            if kind == "series" && bitfield && completed.is_none() {
                summary.needs_review += 1;
            }
            if completed
                .as_ref()
                .is_some_and(|episodes| episodes.len() + result.len() + 2 > 20_000)
            {
                summary.needs_review += 1;
                continue;
            }
            let resume =
                matches!((offset, duration), (Some(p), Some(d)) if p > 0.0 && d > 0.0 && p <= d);
            let time = timestamp(&state["lastWatched"], now);
            let episode_completed = kind == "series"
                && offset == Some(0.0)
                && time.is_some()
                && completed.as_ref().is_some_and(|episodes| {
                    episodes.iter().any(|(video, _, _)| state["video_id"] == *video)
                });
            if let Some(episodes) = &completed {
                for (video, season, episode_number) in episodes {
                    if state["video_id"] == *video && (resume || episode_completed) && time.is_some() {
                        continue;
                    }
                    let mut context = json!({"series_id":id,"season":season,"episode":episode_number,
                        "watched_override":true,"stremio_import_watched":true,
                        "stremio_completion_only":true,"stremio_watch_date_unknown":true});
                    if imdb(id) {
                        context["imdb_id"] = json!(id);
                    }
                    result.push(Candidate {
                        kind: kind.into(),
                        id: video.clone(),
                        title: id.into(),
                        name: name.into(),
                        favorite: false,
                        progress: Some(Progress {
                            position: 0.0,
                            duration: 0.0,
                            timestamp: 0,
                            context,
                        }),
                        season_ids: Default::default(),
                    });
                }
            }
            let movie_completed = kind == "movie" && watched && offset == Some(0.0);
            if resume || movie_completed || episode_completed {
                let identity = if kind == "series" {
                    state["video_id"].as_str().and_then(|video| {
                        (if imdb(id) { episode(video, id) } else { None })
                            .or_else(|| {
                                metadata
                                    .get(&(kind.to_owned(), id.to_owned()))
                                    .and_then(|meta| meta["videos"].as_array())
                                    .and_then(|videos| videos.iter().find(|v| v["id"] == video))
                                    .and_then(|v| {
                                        Some((v["season"].as_i64()?, v["episode"].as_i64()?))
                                    })
                                    .filter(|(s, e)| {
                                        (0..=100000).contains(s) && (0..=100000).contains(e)
                                    })
                            })
                            .map(|(s, e)| {
                                (
                                    video.to_owned(),
                                    if imdb(id) {
                                        json!({"series_id":id,"imdb_id":id,"season":s,"episode":e})
                                    } else {
                                        json!({"series_id":id,"season":s,"episode":e})
                                    },
                                )
                            })
                    })
                } else {
                    Some((
                        id.to_owned(),
                        if imdb(id) {
                            json!({"imdb_id":id})
                        } else {
                            json!({})
                        },
                    ))
                };
                if let (Some(time), Some((progress_id, mut context))) = (time, identity) {
                    if (kind == "movie" && watched)
                        || (kind == "series"
                            && completed.as_ref().is_some_and(|episodes| {
                                episodes.iter().any(|(video, _, _)| video == &progress_id)
                            }))
                    {
                        context["stremio_import_watched"] = json!(true);
                    }
                    if kind == "series" && resume {
                        if let Some(episodes) = &completed {
                            if let Some((_, season, episode_number)) =
                                episodes.iter().find(|(video, _, _)| video == &progress_id)
                            {
                                if let Some((last, _, _)) =
                                    episodes.iter().rev().find(|(_, s, e)| {
                                        (*s == 0) == (*season == 0)
                                            && (*s, *e) > (*season, *episode_number)
                                    })
                                {
                                    context["stremio_continuation"] =
                                        json!({"id":last,"activity_at":time});
                                }
                            }
                        }
                    }
                    let d = duration.unwrap_or(0.0);
                    let p = if resume {
                        offset.unwrap()
                    } else {
                        context["watched_override"] = json!(true);
                        context["stremio_import_watched"] = json!(true);
                        d
                    };
                    if favorite && progress_id != id {
                        result.push(candidate);
                        candidate = Candidate {
                            kind: kind.into(),
                            id: progress_id,
                            title: id.into(),
                            name: name.into(),
                            favorite: false,
                            progress: None,
                            season_ids: Default::default(),
                        };
                    } else {
                        candidate.id = progress_id;
                    }
                    candidate.progress = Some(Progress {
                        position: p,
                        duration: d,
                        timestamp: time,
                        context,
                    });
                } else if !(movie_completed && time.is_none()) {
                    summary.needs_review += 1;
                }
            } else if offset.unwrap_or(0.0) > 0.0 || (watched && kind == "movie") {
                summary.needs_review += 1;
            }
            if kind == "movie" && watched && candidate.progress.is_none() {
                let mut context = if imdb(id) {
                    json!({"imdb_id":id})
                } else {
                    json!({})
                };
                context["watched_override"] = json!(true);
                context["stremio_import_watched"] = json!(true);
                context["stremio_completion_only"] = json!(true);
                context["stremio_watch_date_unknown"] = json!(true);
                candidate.progress = Some(Progress {
                    position: 0.0,
                    duration: 0.0,
                    timestamp: 0,
                    context,
                });
            }
        }
        if candidate.favorite || candidate.progress.is_some() {
            result.push(candidate);
        } else {
            summary.skipped_items += 1;
        }
    }
    (result, summary)
}
