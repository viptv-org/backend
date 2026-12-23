use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use flate2::{write::ZlibEncoder, Compression};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet, VecDeque},
    io::Write,
    sync::atomic::{AtomicBool, Ordering},
};

const PREFIXES: [&str; 4] = ["kitsu", "mal", "anilist", "anidb"];
const MAX_TITLES: usize = 500;
const MAX_EPISODES: i64 = 2000;

pub(super) struct Remapped {
    pub items: Vec<Value>,
    pub renamed: HashMap<String, String>,
    pub meta: HashMap<(String, String), Value>,
    pub season_ids: HashMap<(String, String), mapper::SeasonIds>,
    pub unverified: usize,
    pub complete: bool,
}

impl Remapped {
    pub(super) fn unchanged(items: &[Value]) -> Self {
        Self { items: items.to_vec(), renamed: HashMap::new(), meta: HashMap::new(), season_ids: HashMap::new(), unverified: 0, complete: false }
    }
    pub(super) fn retained_bytes(&self) -> usize {
        let meta = self.meta.values().map(|m| serde_json::to_vec(m).map_or(usize::MAX, |v| v.len()));
        let season_ids = self.season_ids.values().flat_map(|ids| ids.titles.iter().chain(&ids.rows)).map(String::len);
        meta.chain(season_ids).fold(0, usize::saturating_add)
    }
    pub(super) fn trace(&self, candidates: &mut [mapper::Candidate]) {
        for c in candidates {
            if let Some(ids) = self.season_ids.get(&(c.kind.clone(), c.id.clone())) {
                c.season_ids = ids.clone();
            }
        }
    }
    fn remember(&mut self, kind: &str, target: &str, members: &[(&Value, Option<&Resolution>)]) {
        let title_of = |item: &Value| item["_id"].as_str().unwrap_or("").to_owned();
        let show = self.season_ids.entry((kind.to_owned(), target.to_owned())).or_default();
        for (item, resolution) in members {
            if !item["removed"].as_bool().unwrap_or(false) && !item["temp"].as_bool().unwrap_or(false) {
                show.titles.push(title_of(item));
            }
            if kind == "movie" && resolution.is_some() {
                show.rows.push(title_of(item));
            }
        }
        for (item, resolution) in members {
            let title = title_of(item);
            for (n, (s, e)) in resolution.iter().flat_map(|r| &r.episodes) {
                let episode = (kind.to_owned(), format!("{target}:{s}:{e}"));
                self.season_ids.entry(episode).or_default().rows.push(format!("{title}:{n}"));
            }
        }
    }
}

fn imdb(id: &str) -> bool {
    id.strip_prefix("tt").is_some_and(|digits| {
        (5..=12).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit())
    })
}

fn anime_id(id: &str) -> Option<(&str, &str)> {
    let (source, number) = id.split_once(':')?;
    (PREFIXES.contains(&source)
        && (1..=12).contains(&number.len())
        && number.bytes().all(|b| b.is_ascii_digit()))
    .then_some((source, number))
}

struct Resolution {
    imdb: String,
    episodes: HashMap<i64, (i64, i64)>,
}

async fn resolve(
    app: &App,
    kind: &str,
    source: &str,
    number: &str,
    transient: &AtomicBool,
) -> Option<Resolution> {
    let record = match app
        .simkl
        .verified_redirect_record(
            &app.db,
            source,
            number,
            crate::simkl::redirect::RedirectPurpose::Import,
        )
        .await
    {
        Ok(record) => record,
        Err(
            crate::simkl::redirect::VerifiedMiss::Unavailable
            | crate::simkl::redirect::VerifiedMiss::Limit,
        ) => {
            transient.store(true, Ordering::Relaxed);
            return None;
        }
        Err(_) => return None,
    };
    if record.kind != "anime" {
        return None;
    }
    let simkl = record.id;
    let detail = &record.document;
    if !crate::simkl::redirect::record_carries(detail, source, number) {
        return None;
    }
    let imdb = detail["ids"]["imdb"].as_str().filter(|i| imdb(i))?.to_owned();
    if kind == "movie" {
        return (detail["anime_type"] == "movie").then(|| Resolution { imdb, episodes: HashMap::new() });
    }
    let list = match crate::simkl::public_document(
        app,
        &format!("/anime/episodes/{simkl}?extended=full"),
    )
    .await
    {
        Ok(list) => list,
        Err(error) => {
            if !crate::simkl::public_gate::is_public_refusal(&error)
                && (error.0 == StatusCode::TOO_MANY_REQUESTS || error.0.is_server_error())
            {
                transient.store(true, Ordering::Relaxed);
            }
            return None;
        }
    };
    let mut episodes = HashMap::new();
    let mut conflicting = HashSet::new();
    for e in list.as_array()?.iter().filter(|e| e["type"] == "episode") {
        let (Some(n), Some(s), Some(t)) =
            (e["episode"].as_i64(), e["tvdb"]["season"].as_i64(), e["tvdb"]["episode"].as_i64())
        else {
            continue;
        };
        if !(1..=MAX_EPISODES).contains(&n) {
            continue;
        }
        if episodes.insert(n, (s, t)).is_some_and(|prior| prior != (s, t)) {
            conflicting.insert(n);
        }
    }
    episodes.retain(|n, _| !conflicting.contains(n));
    Some(Resolution { imdb, episodes })
}

fn episode_number(video: &str, title: &str) -> Option<i64> {
    video
        .strip_prefix(title)?
        .strip_prefix(':')?
        .parse()
        .ok()
        .filter(|n| (1..=MAX_EPISODES).contains(n))
}

fn translate(n: i64, resolution: &Resolution, known: &HashSet<String>) -> Option<String> {
    let (s, e) = resolution.episodes.get(&n)?;
    let video = format!("{}:{s}:{e}", resolution.imdb);
    known.contains(&video).then_some(video)
}

fn anime_watched(field: &str, title: &str, resolution: &Resolution) -> Option<Vec<i64>> {
    let (prefix, _) = field.rsplit_once(':')?;
    let (anchor, _) = prefix.rsplit_once(':')?;
    let last = resolution
        .episodes
        .keys()
        .copied()
        .chain(episode_number(anchor, title))
        .max()?;
    let videos: Vec<Value> = (1..=last)
        .map(|n| json!({"id":format!("{title}:{n}"),"season":1,"episode":n}))
        .collect();
    let decoded = mapper::verified_episodes(field, title, &json!({"videos":videos}))?;
    Some(decoded.into_iter().map(|(_, _, n)| n).collect())
}

fn encode(watched: &HashSet<String>, title: &str, meta: &Value) -> Option<String> {
    let ordered: Vec<String> = mapper::stremio_order(meta)?.into_iter().map(|v| v.id).collect();
    let anchor = ordered.iter().rposition(|id| watched.contains(id))?;
    let count = anchor + 1;
    let mut bytes = vec![0u8; count.div_ceil(8)];
    for (index, id) in ordered[..count].iter().enumerate() {
        if watched.contains(id) {
            bytes[index / 8] |= 1 << (index % 8);
        }
    }
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&bytes).ok()?;
    let field = format!("{}:{count}:{}", ordered[anchor], STANDARD.encode(encoder.finish().ok()?));
    let decoded: HashSet<String> = mapper::verified_episodes(&field, title, meta)?
        .into_iter()
        .map(|(id, _, _)| id)
        .collect();
    (&decoded == watched).then_some(field)
}

fn last_watched(item: &Value) -> i64 {
    item["state"]["lastWatched"]
        .as_str()
        .and_then(|v| chrono::DateTime::parse_from_rfc3339(v).ok())
        .map_or(0, |d| d.timestamp_millis())
}

fn merge(
    kind: &str,
    target: &str,
    members: &[(&Value, Option<&Resolution>)],
    meta: &Value,
    unverified: &mut usize,
) -> Value {
    let known: HashSet<String> = meta["videos"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v["id"].as_str().map(str::to_owned))
        .collect();
    let mut watched = HashSet::new();
    let mut lost = false;
    let mut videos: Vec<Option<String>> = Vec::with_capacity(members.len());
    for (item, resolution) in members {
        let title = item["_id"].as_str().unwrap_or("");
        let state = &item["state"];
        let field = state["watched"].as_str().filter(|s| !s.is_empty());
        match resolution {
            Some(resolution) => {
                if let Some(field) = field {
                    match anime_watched(field, title, resolution) {
                        Some(numbers) => {
                            for n in numbers {
                                match translate(n, resolution, &known) {
                                    Some(video) => {
                                        watched.insert(video);
                                    }
                                    None => lost = true,
                                }
                            }
                        }
                        None => lost = true,
                    }
                }
                videos.push(
                    state["video_id"]
                        .as_str()
                        .and_then(|v| episode_number(v, title))
                        .and_then(|n| translate(n, resolution, &known)),
                );
            }
            None => {
                if let Some(field) = field {
                    match mapper::verified_episodes(field, target, meta) {
                        Some(list) => watched.extend(list.into_iter().map(|(id, _, _)| id)),
                        None => lost = true,
                    }
                }
                videos.push(state["video_id"].as_str().map(str::to_owned));
            }
        }
    }
    let latest = (0..members.len()).max_by_key(|&i| last_watched(members[i].0)).unwrap_or(0);
    let mut merged = members[latest].0.clone();
    merged["_id"] = json!(target);
    if let Some((native, _)) = members.iter().find(|(_, r)| r.is_none()) {
        merged["name"] = native["name"].clone();
    }
    merged["removed"] = json!(members.iter().all(|(i, _)| i["removed"].as_bool().unwrap_or(false)));
    merged["temp"] = json!(members.iter().all(|(i, _)| i["temp"].as_bool().unwrap_or(false)));
    if !merged["state"].is_object() {
        merged["state"] = json!({});
    }
    let state = &mut merged["state"];
    state["timesWatched"] = json!(members
        .iter()
        .filter_map(|(i, _)| i["state"]["timesWatched"].as_u64())
        .max()
        .unwrap_or(0));
    state["flaggedWatched"] = json!(members
        .iter()
        .filter_map(|(i, _)| i["state"]["flaggedWatched"].as_u64())
        .max()
        .unwrap_or(0));
    if kind == "series" {
        match videos[latest].take() {
            Some(video) => state["video_id"] = json!(video),
            None => {
                if state["timeOffset"].as_u64().unwrap_or(0) > 0 {
                    lost = true;
                }
                state["timeOffset"] = json!(0);
                state["video_id"] = Value::Null;
            }
        }
        match encode(&watched, target, meta) {
            Some(field) => state["watched"] = json!(field),
            None => {
                lost |= !watched.is_empty();
                state["watched"] = Value::Null;
            }
        }
    }
    if lost {
        *unverified += 1;
    }
    merged
}

pub(super) async fn remap(app: &App, items: &[Value]) -> Remapped {
    use futures::{stream, StreamExt};
    let mut out = Remapped::unchanged(items);
    out.complete = true;
    if !app.simkl.public_configured() {
        return out;
    }
    let mut seen = HashSet::new();
    let wanted: Vec<(String, String)> = items
        .iter()
        .filter_map(|i| Some((i["type"].as_str()?, i["_id"].as_str()?)))
        .filter(|(kind, id)| matches!(*kind, "movie" | "series") && anime_id(id).is_some())
        .filter(|identity| seen.insert(*identity))
        .take(MAX_TITLES)
        .map(|(k, i)| (k.to_owned(), i.to_owned()))
        .collect();
    if wanted.is_empty() {
        return out;
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(25);
    let mut resolved: HashMap<(String, String), Resolution> = HashMap::new();
    let transient = AtomicBool::new(false);
    let transient = &transient;
    let mut complete = true;
    let mut pending = stream::iter(wanted)
        .map(|(kind, id)| async move {
            let (source, number) = anime_id(&id)?;
            let r = resolve(app, &kind, source, number, transient).await?;
            Some(((kind, id), r))
        })
        .buffer_unordered(8);
    loop {
        match tokio::time::timeout_at(deadline, pending.next()).await {
            Ok(Some(Some((identity, r)))) => { resolved.insert(identity, r); }
            Ok(Some(None)) => {}
            Ok(None) => break,
            Err(_) => { complete = false; break; }
        }
    }
    drop(pending);
    complete &= !transient.load(Ordering::Relaxed);
    out.complete = complete;
    let targets: HashSet<(String, String)> =
        resolved.iter().map(|((kind, _), r)| (kind.clone(), r.imdb.clone())).collect();
    let mut fetching = stream::iter(targets)
        .map(|(kind, id)| async move {
            let meta = addon_review::cinemeta(app, &kind, &id).await?;
            Some(((kind, id), meta))
        })
        .buffer_unordered(8);
    loop {
        match tokio::time::timeout_at(deadline, fetching.next()).await {
            Ok(Some(Some((identity, meta)))) => { out.meta.insert(identity, meta); }
            Ok(Some(None)) => {}
            Ok(None) => break,
            Err(_) => { out.complete = false; break; }
        }
    }
    drop(fetching);
    let mut fallback: BTreeMap<String, BTreeSet<(i64, i64)>> = BTreeMap::new();
    for ((kind, _), r) in &resolved {
        if kind == "series" && !out.meta.contains_key(&(kind.clone(), r.imdb.clone())) {
            fallback.entry(r.imdb.clone()).or_default().extend(r.episodes.values().copied());
        }
    }
    for (imdb, episodes) in fallback.into_iter().filter(|(_, e)| !e.is_empty()) {
        let videos: Vec<Value> = episodes
            .iter()
            .map(|(s, e)| json!({"id":format!("{imdb}:{s}:{e}"),"season":s,"episode":e}))
            .collect();
        out.meta.insert(("series".into(), imdb.clone()), json!({"id":imdb,"type":"series","videos":videos}));
    }

    let mut groups: BTreeMap<(String, String), Vec<usize>> = BTreeMap::new();
    for (index, item) in items.iter().enumerate() {
        let (Some(kind), Some(id)) = (item["type"].as_str(), item["_id"].as_str()) else { continue };
        if let Some(r) = resolved.get(&(kind.to_owned(), id.to_owned())) {
            if out.meta.contains_key(&(kind.to_owned(), r.imdb.clone())) {
                groups.entry((kind.to_owned(), r.imdb.clone())).or_default().push(index);
            }
        }
    }
    for (index, item) in items.iter().enumerate() {
        let (Some(kind), Some(id)) = (item["type"].as_str(), item["_id"].as_str()) else { continue };
        if let Some(members) = groups.get_mut(&(kind.to_owned(), id.to_owned())) {
            members.push(index);
        }
    }
    let mut consumed = HashSet::new();
    let mut merged = VecDeque::new();
    for ((kind, target), indices) in &groups {
        let members: Vec<(&Value, Option<&Resolution>)> = indices
            .iter()
            .map(|&i| {
                let item = &items[i];
                let id = item["_id"].as_str().unwrap_or("");
                (item, resolved.get(&(kind.clone(), id.to_owned())))
            })
            .collect();
        out.remember(kind, target, &members);
        merged.push_back(merge(kind, target, &members, &out.meta[&(kind.clone(), target.clone())], &mut out.unverified));
        for &i in indices {
            consumed.insert(i);
            if let Some(id) = items[i]["_id"].as_str().filter(|id| anime_id(id).is_some()) {
                out.renamed.insert(id.to_owned(), target.clone());
            }
        }
    }
    out.items = items
        .iter()
        .enumerate()
        .filter(|(i, _)| !consumed.contains(i))
        .map(|(_, item)| item.clone())
        .chain(merged)
        .collect();
    out
}
