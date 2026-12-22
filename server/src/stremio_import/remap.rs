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
const MAX_RESPONSE: usize = 4_000_000;
const MAX_EPISODES: i64 = 2000;

pub(crate) struct MetadataService {
    base: String,
    key: String,
    next: tokio::sync::Mutex<tokio::time::Instant>,
    gate: Arc<crate::simkl::public_gate::PublicLookupGate>,
}

impl MetadataService {
    #[cfg(test)]
    pub(crate) fn from_env() -> Option<Self> {
        let key = std::env::var("SIMKL_CLIENT_ID").ok()?;
        Self::new("https://api.simkl.com", &key)
    }

    pub(crate) fn from_env_with_gate(
        gate: Arc<crate::simkl::public_gate::PublicLookupGate>,
    ) -> Option<Self> {
        let key = std::env::var("SIMKL_CLIENT_ID").ok()?;
        Self::with_gate("https://api.simkl.com", &key, gate)
    }

    #[cfg(test)]
    pub(crate) fn new(base: &str, key: &str) -> Option<Self> {
        Self::with_gate(
            base,
            key,
            Arc::new(crate::simkl::public_gate::PublicLookupGate::default()),
        )
    }

    fn with_gate(
        base: &str,
        key: &str,
        gate: Arc<crate::simkl::public_gate::PublicLookupGate>,
    ) -> Option<Self> {
        let base = base.trim().trim_end_matches('/').to_owned();
        let key = key.trim().to_owned();
        (!base.is_empty() && !key.is_empty()).then(|| Self {
            base,
            key,
            next: tokio::sync::Mutex::new(tokio::time::Instant::now()),
            gate,
        })
    }

    async fn get(&self, client: &reqwest::Client, path: &str, transient: &AtomicBool) -> Option<Value> {
        let kind = crate::simkl::public_gate::endpoint_kind(path);
        if self.gate.paused(kind, tokio::time::Instant::now()) {
            return None;
        }
        {
            let mut next = self.next.lock().await;
            tokio::time::sleep_until(*next).await;
            *next = tokio::time::Instant::now() + Duration::from_millis(125);
        }
        let flag = |_| transient.store(true, Ordering::Relaxed);
        let mut response = client
            .get(format!("{}{path}", self.base))
            .header("simkl-api-key", &self.key)
            .header("app-name", "viptv")
            .header("app-version", env!("CARGO_PKG_VERSION"))
            .send()
            .await
            .map_err(flag)
            .ok()?;
        let status = response.status().as_u16();
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(flag).ok()? {
            if body.len() + chunk.len() > MAX_RESPONSE {
                return None;
            }
            body.extend_from_slice(&chunk);
        }
        if !(200..300).contains(&status) {
            let document = matches!(status, 401 | 403 | 412)
                .then(|| serde_json::from_slice::<Value>(&body).ok())
                .flatten();
            if let Some(reason) =
                crate::simkl::public_gate::refusal_reason_from_response(status, document.as_ref())
            {
                self.gate.refuse(kind, tokio::time::Instant::now(), &reason);
            }
            if status == 429 || status >= 500 {
                transient.store(true, Ordering::Relaxed);
            }
            return None;
        }
        serde_json::from_slice(&body).ok()
    }
}

pub(super) struct Remapped {
    pub items: Vec<Value>,
    pub renamed: HashMap<String, String>,
    pub meta: HashMap<(String, String), Value>,
    pub unverified: usize,
    pub complete: bool,
}

impl Remapped {
    pub(super) fn unchanged(items: &[Value]) -> Self {
        Self { items: items.to_vec(), renamed: HashMap::new(), meta: HashMap::new(), unverified: 0, complete: false }
    }
    pub(super) fn retained_bytes(&self) -> usize {
        self.meta.values().map(|m| serde_json::to_vec(m).map_or(usize::MAX, |v| v.len())).fold(0, usize::saturating_add)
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
    let service = app.stremio_import.metadata_service.as_ref()?;
    let client = &app.stremio_import.client;
    let target = match app
        .simkl
        .redirect_target(
            &app.db,
            source,
            number,
            crate::simkl::redirect::RedirectPurpose::Import,
        )
        .await
    {
        Ok(target) => target,
        Err(
            crate::simkl::redirect::RedirectMiss::Failed
            | crate::simkl::redirect::RedirectMiss::Limit,
        ) => {
            transient.store(true, Ordering::Relaxed);
            return None;
        }
        Err(_) => return None,
    };
    if target.kind != "anime" {
        return None;
    }
    let simkl = target.id;
    let detail = service.get(client, &format!("/anime/{simkl}?extended=full"), transient).await?;
    if detail["ids"][source].as_str() != Some(number) {
        crate::simkl::redirect::invalidate(&app.db, source, number);
        app.simkl
            .forget_document(&format!("/anime/{simkl}?extended=full"))
            .await;
        return None;
    }
    let imdb = detail["ids"]["imdb"].as_str().filter(|i| imdb(i))?.to_owned();
    if kind == "movie" {
        return (detail["anime_type"] == "movie").then(|| Resolution { imdb, episodes: HashMap::new() });
    }
    let list = service.get(client, &format!("/anime/episodes/{simkl}?extended=full"), transient).await?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn a_refused_redirect_pauses_only_redirect_lookups() {
        use axum::response::IntoResponse;
        use axum::routing::get;
        use axum::Router;
        use tracing::instrument::WithSubscriber;
        let redirects = Arc::new(AtomicUsize::new(0));
        let catalogs = Arc::new(AtomicUsize::new(0));
        let redirect_count = redirects.clone();
        let catalog_count = catalogs.clone();
        let server = Router::new()
            .route(
                "/redirect",
                get(move || {
                    let count = redirect_count.clone();
                    async move {
                        count.fetch_add(1, Ordering::SeqCst);
                        (
                            StatusCode::UNAUTHORIZED,
                            axum::Json(json!({"error": "user_token_required", "code": 401})),
                        )
                            .into_response()
                    }
                }),
            )
            .route(
                "/anime/5000",
                get(move || {
                    let count = catalog_count.clone();
                    async move {
                        count.fetch_add(1, Ordering::SeqCst);
                        axum::Json(json!({"title": "Attack on Titan", "ids": {"simkl": 5000}}))
                    }
                }),
            )
            .fallback(|method: axum::http::Method, uri: axum::http::Uri| async move {
                if crate::test_support::is_port_probe(&method, uri.path()) {
                    StatusCode::OK
                } else {
                    StatusCode::NOT_FOUND
                }
            });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = crate::test_support::spawn(async move {
            axum::serve(listener, server).await.unwrap()
        });
        let service = MetadataService::new(&format!("http://{address}"), "fixture-key").unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let transient = AtomicBool::new(false);
        let (subscriber, captured) = crate::test_support::capture_logs(tracing::Level::WARN);
        let (first, second, catalog) = async {
            let first = service.get(&client, "/redirect?kitsu=1", &transient).await;
            let second = service.get(&client, "/redirect?kitsu=2", &transient).await;
            let catalog = service
                .get(&client, "/anime/5000?extended=full", &transient)
                .await;
            (first, second, catalog)
        }
        .with_subscriber(subscriber)
        .await;
        task.abort();
        assert!(first.is_none());
        assert!(second.is_none());
        assert!(catalog.is_some());
        assert_eq!(redirects.load(Ordering::SeqCst), 1);
        assert_eq!(catalogs.load(Ordering::SeqCst), 1);
        assert!(!transient.load(Ordering::Relaxed));
        let logs = captured.text();
        assert_eq!(
            logs.matches("Simkl refused the application key").count(),
            1,
            "{logs}"
        );
        assert!(logs.contains("user_token_required"), "{logs}");
        assert!(logs.contains("configuration fault"), "{logs}");
    }
}

pub(super) async fn remap(app: &App, items: &[Value]) -> Remapped {
    use futures::{stream, StreamExt};
    let mut out = Remapped::unchanged(items);
    out.complete = true;
    if app.stremio_import.metadata_service.is_none() {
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
