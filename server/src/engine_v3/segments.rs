use super::*;
use serde::Serialize;
use viptv_engine::identity::{ExternalId, MediaIdentity};
use viptv_engine::presentation::Card;

const ANISKIP_BASE: &str = "https://api.aniskip.com";
const ANIMESKIP_BASE: &str = "https://api.anime-skip.com/graphql";
pub(crate) const ANIMESKIP_CLIENT_ID: &str = "ZGfO0sMF3eCwLYf8yMSCJjlynwNGRXWE";
const THEINTRODB_BASE: &str = "https://api.theintrodb.org/v4";
pub(crate) const SKIPDB_BASE: &str = "https://api.skipdb.tv";
const ANIMESKIP_SHOWS_QUERY: &str = "query Shows($serviceId: String!) { findShowsByExternalId(service: ANILIST, serviceId: $serviceId) { id deletedAt externalLinks { service url } } }";
const ANIMESKIP_EPISODES_QUERY: &str = "query Episodes($showId: ID!) { findEpisodesByShowId(showId: $showId) { season number absoluteNumber deletedAt timestamps { at type { name } } } }";
const ANILIST_HOST: &str = "anilist.co";
const RELEASE_NAMESPACES: [&str; 4] = ["mal", "kitsu", "anilist", "anidb"];
const BUDGET: Duration = Duration::from_secs(7);
const PLACING: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const ANISKIP_SPACING: Duration = Duration::from_millis(2000);
const ANIMESKIP_SPACING: Duration = Duration::from_millis(1500);
const THEINTRODB_SPACING: Duration = Duration::from_millis(1000);
const SKIPDB_SPACING: Duration = Duration::from_millis(600);
const MAX_RESPONSE: usize = 256 * 1024;
const MAX_GRAPHQL_RESPONSE: usize = 1024 * 1024;
const MAX_RESULTS: usize = 64;
const MAX_SECONDS: f64 = 86_400.0;
const MAX_MILLISECONDS: f64 = 86_400_000.0;
const MAX_INFERRED_MS: u64 = 600_000;
const OPEN_ENDED_MS: u64 = 600_000;
const MAX_CACHED: usize = 4096;
const MAX_CROSSWALK_CANDIDATES: usize = 4;
const MAX_ANIMESKIP_SHOWS: usize = 3;
const SHOW_NAMESPACES: [&str; 3] = ["tvdb", "tmdb", "imdb"];
const FRESH: Duration = Duration::from_secs(24 * 60 * 60);
const NO_DATA: Duration = Duration::from_secs(60 * 60);
const BACKOFF: Duration = Duration::from_secs(40);
const THEINTRODB_UNLISTED: &str = "Failed to resolve episode mapping";

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Segment {
    pub(crate) kind: &'static str,
    pub(crate) start_ms: u64,
    pub(crate) end_ms: u64,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) mixed: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) open_ended: bool,
    #[serde(skip)]
    stated_length_ms: Option<u64>,
}

impl Segment {
    fn new(kind: &'static str, start_ms: u64, end: End) -> Option<Self> {
        let (end_ms, open_ended) = match end {
            End::At(end_ms) => (end_ms, false),
            End::Open if kind == "credits" && start_ms > 0 => (start_ms + OPEN_ENDED_MS, true),
            End::Open => return None,
        };
        (end_ms > start_ms).then_some(Self {
            kind,
            start_ms,
            end_ms,
            mixed: false,
            open_ended,
            stated_length_ms: None,
        })
    }

    fn latest_ms(&self) -> u64 {
        if self.open_ended { self.start_ms } else { self.end_ms }
    }

    fn fits(&self, length: &Length) -> bool {
        match self.kind {
            "credits" => self.start_ms * 5 >= length.ms * 3,
            _ => !length.stated || self.start_ms * 3 <= length.ms * 2,
        }
    }

    fn ending_with(self, length_ms: Option<u64>) -> Self {
        match length_ms {
            Some(length_ms) if self.open_ended && length_ms > self.start_ms => Self {
                end_ms: length_ms,
                ..self
            },
            _ => self,
        }
    }
}

struct Length {
    ms: u64,
    stated: bool,
}

impl Length {
    fn of(rows: &[Segment], file_ms: Option<u64>) -> Self {
        if let Some(ms) = file_ms {
            return Self { ms, stated: true };
        }
        let stated = rows.iter().filter_map(|row| row.stated_length_ms).max();
        let latest = rows.iter().map(Segment::latest_ms).max();
        Self {
            ms: stated.max(latest).unwrap_or(0),
            stated: stated.is_some(),
        }
    }
}

pub(crate) fn choose(rows: Vec<Segment>, file_ms: Option<u64>) -> Vec<Segment> {
    let length = Length::of(&rows, file_ms);
    let mut chosen: Vec<Segment> = Vec::new();
    for row in rows.into_iter().filter(|row| row.fits(&length)) {
        match chosen.iter_mut().find(|existing| existing.kind == row.kind) {
            Some(existing) if existing.open_ended && !row.open_ended => *existing = row,
            Some(_) => {}
            None => chosen.push(row),
        }
    }
    chosen.sort_by_key(|segment| segment.start_ms);
    chosen
}

enum End {
    At(u64),
    Open,
}

impl End {
    fn milliseconds(value: &Value) -> Option<Self> {
        if value.is_null() {
            return Some(Self::Open);
        }
        milliseconds_ms(value).map(Self::At)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Unfinished;

type Found = Result<Vec<Segment>, Unfinished>;

#[derive(Clone)]
struct Cached {
    found: Found,
    expires: tokio::time::Instant,
}

enum Fetched {
    Document(Value),
    None,
    Failed,
}

pub(crate) struct Target {
    pub(crate) season: Option<u32>,
    pub(crate) episode: u32,
    pub(crate) mal: Option<u64>,
    pub(crate) anilist: Option<u64>,
    pub(crate) release_episode: Option<u32>,
    pub(crate) tvdb: Option<u64>,
    pub(crate) tmdb: Option<u64>,
    pub(crate) imdb: Option<String>,
    pub(crate) unplaced: bool,
}

struct Adapter {
    enabled: bool,
    base: String,
    client_id: String,
    cache: Mutex<HashMap<String, Cached>>,
    next: tokio::sync::Mutex<tokio::time::Instant>,
    inflight: tokio::sync::Semaphore,
    spacing: Duration,
}

impl Adapter {
    fn new(enabled: bool, base: String, client_id: String, spacing: Duration) -> Self {
        Self {
            enabled,
            base,
            client_id,
            cache: Mutex::new(HashMap::new()),
            next: tokio::sync::Mutex::new(tokio::time::Instant::now()),
            inflight: tokio::sync::Semaphore::new(2),
            spacing,
        }
    }

    fn cached(&self, key: &str) -> Option<Found> {
        let cache = self.cache.lock().ok()?;
        let entry = cache.get(key)?;
        (entry.expires > tokio::time::Instant::now()).then(|| entry.found.clone())
    }

    fn remember(&self, key: String, found: Found, ttl: Duration) {
        let Ok(mut cache) = self.cache.lock() else {
            return;
        };
        if cache.len() >= MAX_CACHED {
            let now = tokio::time::Instant::now();
            cache.retain(|_, entry| entry.expires > now);
        }
        if cache.len() < MAX_CACHED {
            cache.insert(
                key,
                Cached {
                    found,
                    expires: tokio::time::Instant::now() + ttl,
                },
            );
        }
    }

    async fn fetch(
        &self,
        client: &reqwest::Client,
        key: &str,
        url: String,
        parse: fn(&Value) -> Vec<Segment>,
    ) -> Found {
        if !self.enabled {
            return Ok(Vec::new());
        }
        if let Some(found) = self.cached(key) {
            return found;
        }
        let (found, ttl) = match self.exchange(client.get(url), MAX_RESPONSE).await {
            Fetched::Document(document) => (Ok(parse(&document)), FRESH),
            Fetched::None => (Ok(Vec::new()), NO_DATA),
            Fetched::Failed => (Err(Unfinished), BACKOFF),
        };
        self.remember(key.to_owned(), found.clone(), ttl);
        found
    }

    async fn graphql(&self, client: &reqwest::Client, query: &str, variables: Value) -> Option<Value> {
        if !self.enabled {
            return None;
        }
        let request = client
            .post(self.base.trim_end_matches('/'))
            .header("X-Client-ID", self.client_id.as_str())
            .json(&json!({"query": query, "variables": variables}));
        match self.exchange(request, MAX_GRAPHQL_RESPONSE).await {
            Fetched::Document(document) if document["errors"].is_null() => Some(document),
            _ => None,
        }
    }

    async fn exchange(&self, request: reqwest::RequestBuilder, max_response: usize) -> Fetched {
        let Ok(_permit) = self.inflight.try_acquire() else {
            return Fetched::Failed;
        };
        {
            let mut next = self.next.lock().await;
            tokio::time::sleep_until(*next).await;
            *next = tokio::time::Instant::now() + self.spacing;
        }
        let Ok(response) = request.send().await else {
            return Fetched::Failed;
        };
        let status = response.status().as_u16();
        let Ok(Ok(body)) = tokio::time::timeout(REQUEST_TIMEOUT, response.bytes()).await else {
            return Fetched::Failed;
        };
        if body.len() > max_response {
            return Fetched::Failed;
        }
        match status {
            200 => match serde_json::from_slice::<Value>(&body) {
                Ok(document) => Fetched::Document(document),
                Err(_) => Fetched::Failed,
            },
            400 | 404 => Fetched::None,
            500 if serde_json::from_slice::<Value>(&body).is_ok_and(|answer| answer["error"] == THEINTRODB_UNLISTED) => Fetched::None,
            _ => Fetched::Failed,
        }
    }
}

pub(crate) struct Service {
    client: reqwest::Client,
    aniskip: Adapter,
    animeskip: Adapter,
    theintrodb: Adapter,
    skipdb: Adapter,
}

impl Service {
    pub(crate) fn from_env() -> Result<Self, String> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .timeout(REQUEST_TIMEOUT)
            .user_agent(concat!("VIPTV/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|_| "Skip segment HTTP client unavailable")?;
        let animeskip_client_id = std::env::var("VIPTV_ANIMESKIP_CLIENT_ID")
            .unwrap_or_else(|_| ANIMESKIP_CLIENT_ID.into());
        let animeskip_client_id = animeskip_client_id.trim().to_owned();
        Ok(Self {
            client,
            aniskip: Adapter::new(flag("VIPTV_ANISKIP"), var_or("VIPTV_ANISKIP_BASE", ANISKIP_BASE), String::new(), ANISKIP_SPACING),
            animeskip: Adapter::new(
                flag("VIPTV_ANIMESKIP") && !animeskip_client_id.is_empty(),
                var_or("VIPTV_ANIMESKIP_BASE", ANIMESKIP_BASE),
                animeskip_client_id,
                ANIMESKIP_SPACING,
            ),
            theintrodb: Adapter::new(flag("VIPTV_THEINTRODB"), var_or("VIPTV_THEINTRODB_BASE", THEINTRODB_BASE), String::new(), THEINTRODB_SPACING),
            skipdb: Adapter::new(flag("VIPTV_SKIPDB"), var_or("VIPTV_SKIPDB_BASE", SKIPDB_BASE), String::new(), SKIPDB_SPACING),
        })
    }

    #[cfg(test)]
    pub(crate) fn fixture(aniskip: Option<&str>, animeskip: Option<&str>, theintrodb: Option<&str>, skipdb: Option<&str>) -> Self {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .timeout(REQUEST_TIMEOUT)
            .user_agent(concat!("VIPTV/", env!("CARGO_PKG_VERSION")))
            .build()
            .unwrap();
        Self {
            client,
            aniskip: Adapter::new(aniskip.is_some(), aniskip.unwrap_or_default().into(), String::new(), ANISKIP_SPACING),
            animeskip: Adapter::new(animeskip.is_some(), animeskip.unwrap_or_default().into(), ANIMESKIP_CLIENT_ID.into(), ANIMESKIP_SPACING),
            theintrodb: Adapter::new(theintrodb.is_some(), theintrodb.unwrap_or_default().into(), String::new(), THEINTRODB_SPACING),
            skipdb: Adapter::new(skipdb.is_some(), skipdb.unwrap_or_default().into(), String::new(), SKIPDB_SPACING),
        }
    }

    #[cfg(test)]
    pub(crate) async fn lookup(&self, target: &Target, length_ms: Option<u64>) -> Vec<Segment> {
        self.lookup_until(tokio::time::Instant::now() + BUDGET, target, length_ms)
            .await
            .unwrap_or_default()
    }

    async fn lookup_until(
        &self,
        deadline: tokio::time::Instant,
        target: &Target,
        length_ms: Option<u64>,
    ) -> Found {
        let (aniskip, animeskip, theintrodb, skipdb) = tokio::join!(
            tokio::time::timeout_at(deadline, self.aniskip_lookup(target)),
            tokio::time::timeout_at(deadline, self.animeskip_lookup(target)),
            tokio::time::timeout_at(deadline, self.theintrodb_lookup(target)),
            tokio::time::timeout_at(deadline, self.skipdb_lookup(target))
        );
        let found = [aniskip, animeskip, theintrodb, skipdb].map(|found| found.unwrap_or(Err(Unfinished)));
        let unfinished = found.iter().any(Result::is_err) || (target.unplaced && self.lacks_ids(target));
        let segments = choose(found.into_iter().flatten().flatten().collect(), length_ms);
        if segments.is_empty() && unfinished {
            return Err(Unfinished);
        }
        Ok(segments)
    }

    fn lacks_ids(&self, target: &Target) -> bool {
        let release = target.release_episode.is_some();
        let show = target.tvdb.is_some() || target.tmdb.is_some() || target.imdb.is_some();
        (self.aniskip.enabled && !(release && target.mal.is_some()))
            || (self.animeskip.enabled && !(release && target.anilist.is_some()))
            || (self.theintrodb.enabled && !show)
            || (self.skipdb.enabled && target.imdb.is_none())
    }

    async fn aniskip_lookup(&self, target: &Target) -> Found {
        let (Some(mal), Some(episode)) = (target.mal, target.release_episode) else {
            return Ok(Vec::new());
        };
        if mal == 0 {
            return Ok(Vec::new());
        }
        let url = format!(
            "{}/v2/skip-times/{mal}/{episode}?types[]=op&types[]=ed&types[]=mixed-op&types[]=mixed-ed&types[]=recap&episodeLength=0",
            self.aniskip.base.trim_end_matches('/')
        );
        self.aniskip
            .fetch(&self.client, &format!("{mal}/{episode}"), url, parse)
            .await
    }

    async fn animeskip_lookup(&self, target: &Target) -> Found {
        if !self.animeskip.enabled {
            return Ok(Vec::new());
        }
        let Some(anilist) = target.anilist else {
            return Ok(Vec::new());
        };
        let key = format!(
            "animeskip:{anilist}:{}:{}:{}",
            target.season.map(|season| season.to_string()).unwrap_or_default(),
            target.episode,
            target.release_episode.map(|episode| episode.to_string()).unwrap_or_default()
        );
        if let Some(found) = self.animeskip.cached(&key) {
            return found;
        }
        let (found, ttl) = tokio::time::timeout(REQUEST_TIMEOUT, self.animeskip_episode(anilist, target))
            .await
            .unwrap_or((Err(Unfinished), BACKOFF));
        self.animeskip.remember(key, found.clone(), ttl);
        found
    }

    async fn animeskip_episode(&self, anilist: u64, target: &Target) -> (Found, Duration) {
        let Some(shows) = self
            .animeskip
            .graphql(
                &self.client,
                ANIMESKIP_SHOWS_QUERY,
                json!({"serviceId": anilist.to_string()}),
            )
            .await
        else {
            return (Err(Unfinished), BACKOFF);
        };
        let shows = animeskip_shows_for(&shows, anilist);
        if shows.is_empty() {
            return (Ok(Vec::new()), NO_DATA);
        }
        for show in shows {
            let Some(episodes) = self
                .animeskip
                .graphql(&self.client, ANIMESKIP_EPISODES_QUERY, json!({"showId": show}))
                .await
            else {
                return (Err(Unfinished), BACKOFF);
            };
            if let Some(segments) = animeskip_segments(&episodes, target) {
                return (Ok(segments), FRESH);
            }
        }
        (Ok(Vec::new()), NO_DATA)
    }

    async fn theintrodb_lookup(&self, target: &Target) -> Found {
        let Some(season) = target.season else {
            return Ok(Vec::new());
        };
        let (field, value, key) = if let Some(tvdb) = target.tvdb {
            ("tvdb_id", tvdb.to_string(), format!("tvdb:{tvdb}"))
        } else if let Some(tmdb) = target.tmdb {
            ("tmdb_id", tmdb.to_string(), format!("tmdb:{tmdb}"))
        } else if let Some(imdb) = &target.imdb {
            ("imdb_id", imdb.clone(), format!("imdb:{imdb}"))
        } else {
            return Ok(Vec::new());
        };
        let url = format!(
            "{}/media?{field}={value}&season={season}&episode={}",
            self.theintrodb.base.trim_end_matches('/'),
            target.episode
        );
        self.theintrodb
            .fetch(
                &self.client,
                &format!("theintrodb:{key}:{season}:{}", target.episode),
                url,
                parse_theintrodb,
            )
            .await
    }

    async fn skipdb_lookup(&self, target: &Target) -> Found {
        let (Some(season), Some(imdb)) = (target.season, target.imdb.as_ref()) else {
            return Ok(Vec::new());
        };
        let url = format!(
            "{}/api/segments?imdb_id={imdb}&season={season}&episode={}",
            self.skipdb.base.trim_end_matches('/'),
            target.episode
        );
        self.skipdb
            .fetch(
                &self.client,
                &format!("skipdb:{imdb}:{season}:{}", target.episode),
                url,
                parse_skipdb,
            )
            .await
    }
}

fn flag(name: &str) -> bool {
    std::env::var(name).is_ok_and(|value| value == "1" || value == "true")
}

fn var_or(name: &str, fallback: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| fallback.into())
}

pub(crate) fn parse(document: &Value) -> Vec<Segment> {
    let mut segments: Vec<Segment> = Vec::new();
    for result in document["results"]
        .as_array()
        .into_iter()
        .flatten()
        .take(MAX_RESULTS)
    {
        let (kind, mixed) = match result["skipType"].as_str() {
            Some("op") => ("intro", false),
            Some("ed") => ("credits", false),
            Some("mixed-op") => ("intro", true),
            Some("mixed-ed") => ("credits", true),
            Some("recap") => ("recap", false),
            _ => continue,
        };
        let (Some(start_ms), Some(end_ms)) = (
            seconds_ms(&result["interval"]["startTime"]),
            seconds_ms(&result["interval"]["endTime"]),
        ) else {
            continue;
        };
        let Some(segment) = Segment::new(kind, start_ms, End::At(end_ms)) else {
            continue;
        };
        segments.push(Segment {
            mixed,
            stated_length_ms: seconds_ms(&result["episodeLength"]).filter(|length| *length > 0),
            ..segment
        });
    }
    segments.sort_by_key(|segment| segment.mixed);
    segments
}

pub(crate) fn parse_theintrodb(document: &Value) -> Vec<Segment> {
    let mut segments: Vec<Segment> = Vec::new();
    for (field, kind) in [("intro", "intro"), ("recap", "recap"), ("credits", "credits")] {
        segments.extend(introdb_rows(&document[field], kind));
    }
    segments
}

fn introdb_rows(list: &Value, kind: &'static str) -> Vec<Segment> {
    let rows = list.as_array().into_iter().flatten().take(MAX_RESULTS);
    rows.filter_map(|row| {
        let start_ms = match &row["start_ms"] {
            Value::Null => 0,
            value => milliseconds_ms(value)?,
        };
        Segment::new(kind, start_ms, End::milliseconds(&row["end_ms"])?)
    })
    .collect()
}

pub(crate) fn parse_skipdb(document: &Value) -> Vec<Segment> {
    let mut segments: Vec<Segment> = Vec::new();
    for (field, kind) in [("intro", "intro"), ("recap", "recap"), ("outro", "credits")] {
        let row = &document["segments"][field];
        let (Some(start_ms), Some(end)) = (
            milliseconds_ms(&row["start_ms"]),
            End::milliseconds(&row["end_ms"]),
        ) else {
            continue;
        };
        segments.extend(Segment::new(kind, start_ms, end));
    }
    segments
}

pub(crate) fn animeskip_shows_for(document: &Value, anilist: u64) -> Vec<String> {
    let mut shows: Vec<String> = Vec::new();
    for show in document["data"]["findShowsByExternalId"]
        .as_array()
        .into_iter()
        .flatten()
    {
        if !show["deletedAt"].is_null() {
            continue;
        }
        let links = show["externalLinks"].as_array();
        if !links
            .into_iter()
            .flatten()
            .any(|link| links_to_anime(link, anilist))
        {
            continue;
        }
        let Some(id) = show["id"].as_str() else {
            continue;
        };
        if shows.iter().any(|seen| seen == id) {
            continue;
        }
        shows.push(id.to_owned());
        if shows.len() == MAX_ANIMESKIP_SHOWS {
            break;
        }
    }
    shows
}

fn links_to_anime(link: &Value, anilist: u64) -> bool {
    let from_anilist = link["service"].as_str().is_some_and(|service| {
        service.eq_ignore_ascii_case(ANILIST_HOST) || service.eq_ignore_ascii_case("ANILIST")
    });
    let Some(url) = link["url"].as_str().and_then(|url| url::Url::parse(url).ok()) else {
        return false;
    };
    let mut path = url.path_segments().into_iter().flatten();
    from_anilist
        && url.host_str() == Some(ANILIST_HOST)
        && path.next() == Some("anime")
        && path.next().and_then(|id| id.parse().ok()) == Some(anilist)
}

pub(crate) fn animeskip_segments(document: &Value, target: &Target) -> Option<Vec<Segment>> {
    let episodes = document["data"]["findEpisodesByShowId"].as_array()?;
    let timestamps = animeskip_episode(episodes, target)?.get("timestamps")?;
    let segments = animeskip_timestamps(timestamps);
    (!segments.is_empty()).then_some(segments)
}

fn animeskip_episode<'a>(episodes: &'a [Value], target: &Target) -> Option<&'a Value> {
    let release = target.release_episode.map(|episode| episode.to_string());
    let season = target.season.map(|season| season.to_string());
    let number = Some(target.episode.to_string());
    let says = |value: &Value, wanted: &Option<String>| wanted.is_some() && value.as_str() == wanted.as_deref();
    let find = |wanted: &dyn Fn(&Value) -> bool| {
        episodes.iter().find(|episode| {
            episode["deletedAt"].is_null()
                && episode["timestamps"].as_array().is_some_and(|timestamps| !timestamps.is_empty())
                && wanted(episode)
        })
    };
    find(&|episode| says(&episode["season"], &season) && says(&episode["number"], &number))
        .or_else(|| find(&|episode| says(&episode["absoluteNumber"], &release)))
        .or_else(|| {
            find(&|episode| {
                (episode["season"].is_null() || says(&episode["season"], &season))
                    && says(&episode["number"], &release)
            })
        })
}

fn animeskip_timestamps(timestamps: &Value) -> Vec<Segment> {
    let mut points: Vec<(u64, Option<&'static str>)> = Vec::new();
    for timestamp in timestamps
        .as_array()
        .into_iter()
        .flatten()
        .take(MAX_RESULTS)
    {
        let Some(at) = seconds_ms(&timestamp["at"]) else {
            continue;
        };
        let kind = match timestamp["type"]["name"].as_str() {
            Some("Intro") | Some("New Intro") => Some("intro"),
            Some("Recap") => Some("recap"),
            Some("Credits") | Some("New Credits") => Some("credits"),
            _ => None,
        };
        points.push((at, kind));
    }
    points.sort_by_key(|point| point.0);
    let mut segments: Vec<Segment> = Vec::new();
    for (position, (start_ms, kind)) in points.iter().enumerate() {
        let Some(kind) = kind else {
            continue;
        };
        let end = match points.get(position + 1) {
            Some((end_ms, _)) if end_ms - start_ms > MAX_INFERRED_MS => continue,
            Some((end_ms, _)) => End::At(*end_ms),
            None => End::Open,
        };
        segments.extend(Segment::new(kind, *start_ms, end));
    }
    segments
}

fn seconds_ms(value: &Value) -> Option<u64> {
    let seconds = value.as_f64()?;
    (seconds.is_finite() && (0.0..=MAX_SECONDS).contains(&seconds))
        .then(|| (seconds * 1000.0).round() as u64)
}

fn milliseconds_ms(value: &Value) -> Option<u64> {
    let millis = value.as_f64()?;
    (0.0..=MAX_MILLISECONDS).contains(&millis).then(|| millis.round() as u64)
}

fn release(ids: &[ExternalId]) -> Option<MediaIdentity> {
    let id = RELEASE_NAMESPACES.iter().find_map(|namespace| {
        ids.iter()
            .find(|id| id.namespace == *namespace)
            .map(|id| format!("{namespace}:{}", id.value))
    })?;
    Some(MediaIdentity {
        id,
        kind: "series".into(),
        ids: ids.to_vec(),
        episode: None,
        edition: None,
    })
}

fn ids_of(card: &Card) -> Vec<ExternalId> {
    let parent = card
        .parent_identity
        .as_ref()
        .map(|parent| parent.ids.as_slice())
        .unwrap_or(&[]);
    let mut combined: Vec<ExternalId> = Vec::new();
    for id in card.identity.ids.iter().chain(parent.iter()) {
        if !combined
            .iter()
            .any(|existing| existing.namespace == id.namespace && existing.value == id.value)
        {
            combined.push(id.clone());
        }
    }
    combined
}

pub(crate) async fn target(app: &App, lease: &ResourceLease, card: &Card) -> Option<Target> {
    let placed_by = tokio::time::Instant::now() + PLACING;
    let coordinates = card.identity.episode.as_ref()?;
    let season = coordinates.season_number();
    let own = card.identity.ids.as_slice();
    let parent = card
        .parent_identity
        .as_ref()
        .map(|parent| parent.ids.as_slice())
        .unwrap_or(&[]);
    let release = [own, parent]
        .into_iter()
        .find_map(|ids| release(ids));
    let ids = ids_of(card);
    let known = app.cross_ids.known().await;
    let cross = known.resolve(&ids);
    let mut unplaced = known.is_missing_for(&ids);

    let mut release_episode = None;
    let mut mal = cross.mal.or_else(|| id_u64(&ids, "mal"));
    let mut anilist = cross.anilist.or_else(|| id_u64(&ids, "anilist"));
    let mut tvdb = cross.tvdb;
    let mut tmdb = cross.tmdb;
    let mut imdb = cross.imdb;
    let shown = super::anime_show::TvdbEpisode {
        season,
        episode: coordinates.episode,
    };
    if let Some(release) = &release {
        let app = app.clone().with_lease(lease.clone());
        let placed = tokio::time::timeout_at(placed_by, super::anime_show::resolve(&app, release)).await;
        unplaced |= placed.is_err();
        if let Ok(Some(show)) = placed {
            release_episode = show
                .release_episode(shown)
                .map(|release_episode| release_episode.episode);
            tvdb = tvdb.or_else(|| id_u64(&show.identity().ids, "tvdb"));
            tmdb = tmdb.or_else(|| id_u64(&show.identity().ids, "tmdb"));
            imdb = imdb.or_else(|| id_str(&show.identity().ids, "imdb"));
        }
    } else {
        let show = if parent.is_empty() { own } else { parent };
        let entries = known.anime_entries(show);
        let placed = tokio::time::timeout_at(placed_by, crosswalk(app, lease, &entries, show, shown)).await;
        unplaced |= placed.is_err();
        if let Ok(Some(crosswalk)) = placed {
            mal = Some(crosswalk.mal);
            anilist = crosswalk.anilist;
            release_episode = Some(crosswalk.episode);
        } else {
            let single = match entries.as_slice() {
                [entry] => Some(entry),
                _ => None,
            };
            mal = id_u64(&ids, "mal").or_else(|| single.map(|entry| entry.mal));
            anilist = id_u64(&ids, "anilist").or_else(|| single.and_then(|entry| entry.anilist));
        }
    }
    Some(Target {
        season: Some(season),
        episode: coordinates.episode,
        mal,
        anilist,
        release_episode,
        tvdb,
        tmdb,
        imdb,
        unplaced,
    })
}

struct Crosswalk {
    mal: u64,
    anilist: Option<u64>,
    episode: u32,
}

async fn crosswalk(
    app: &App,
    lease: &ResourceLease,
    entries: &[super::cross_ids::AnimeEntry],
    show: &[ExternalId],
    shown: super::anime_show::TvdbEpisode,
) -> Option<Crosswalk> {
    if shown.season == 0 {
        return None;
    }
    let mut candidates: Vec<_> = entries
        .iter()
        .filter(|entry| entry.tvdb_season.is_none_or(|season| season == shown.season))
        .filter(|entry| {
            agrees(show, "tvdb", entry.tvdb.map(|value| value.to_string()).as_deref())
                && agrees(show, "tmdb", entry.tmdb.map(|value| value.to_string()).as_deref())
        })
        .collect();
    let offsets: Vec<u32> = candidates.iter().filter_map(|entry| entry.tvdb_offset).collect();
    candidates.sort_by_key(|entry| entry.mal);
    candidates.dedup_by_key(|entry| entry.mal);
    if candidates.is_empty() || candidates.len() > MAX_CROSSWALK_CANDIDATES {
        return None;
    }
    let app = app.clone().with_lease(lease.clone());
    let mut found = None;
    for entry in candidates {
        let ids: Vec<ExternalId> = [
            ("mal", Some(entry.mal.to_string())),
            ("anilist", entry.anilist.map(|value| value.to_string())),
            ("simkl", entry.simkl.map(|value| value.to_string())),
            ("tvdb", entry.tvdb.map(|value| value.to_string())),
            ("tmdb", entry.tmdb.map(|value| value.to_string())),
            ("imdb", entry.imdb.clone()),
        ]
        .into_iter()
        .filter_map(|(namespace, value)| {
            Some(ExternalId {
                namespace: namespace.into(),
                value: value?,
            })
        })
        .collect();
        let release = MediaIdentity {
            id: format!("mal:{}", entry.mal),
            kind: "series".into(),
            ids,
            episode: None,
            edition: None,
        };
        let anime = super::anime_show::resolve(&app, &release).await;
        if !same_show(show, anime.as_ref().map_or(&release.ids, |anime| &anime.identity().ids)) {
            continue;
        }
        let episode = match anime.filter(|anime| anime.lists_release_episodes()) {
            Some(anime) => anime.listed_release_episode(shown).map(|episode| episode.episode),
            None => placed_episode(entry, shown.episode, &offsets),
        };
        let Some(episode) = episode else {
            continue;
        };
        let mapped = Crosswalk {
            mal: entry.mal,
            anilist: entry.anilist,
            episode,
        };
        if found.replace(mapped).is_some() {
            return None;
        }
    }
    found
}

fn placed_episode(entry: &super::cross_ids::AnimeEntry, episode: u32, offsets: &[u32]) -> Option<u32> {
    entry.tvdb_season?;
    let start = entry.tvdb_offset?;
    let in_a_later_cour = offsets.iter().any(|offset| *offset > start && *offset < episode);
    (!in_a_later_cour && episode > start).then(|| episode - start)
}

fn agrees(ids: &[ExternalId], namespace: &str, value: Option<&str>) -> bool {
    match (id_str(ids, namespace), value) {
        (Some(known), Some(value)) => known == value,
        _ => true,
    }
}

fn same_show(show: &[ExternalId], resolved: &[ExternalId]) -> bool {
    let shared: Vec<bool> = SHOW_NAMESPACES
        .iter()
        .filter_map(|namespace| {
            Some(id_str(show, namespace)? == id_str(resolved, namespace)?)
        })
        .collect();
    !shared.is_empty() && shared.iter().all(|same| *same)
}

fn id_u64(ids: &[ExternalId], namespace: &str) -> Option<u64> {
    ids.iter()
        .find(|id| id.namespace == namespace)
        .and_then(|id| id.value.parse().ok())
}

fn id_str(ids: &[ExternalId], namespace: &str) -> Option<String> {
    ids.iter()
        .find(|id| id.namespace == namespace)
        .map(|id| id.value.clone())
}

pub(crate) fn empty() -> Value {
    json!({"segments":[]})
}

pub(crate) async fn answer(
    app: &App,
    lease: &ResourceLease,
    card: Option<&Card>,
    length_ms: Option<u64>,
) -> Result<Value, Unfinished> {
    let deadline = tokio::time::Instant::now() + BUDGET;
    let Some(card) = card else {
        return Ok(empty());
    };
    let Some(target) = target(app, lease, card).await else {
        return Ok(empty());
    };
    let segments: Vec<Segment> = app
        .segments
        .lookup_until(deadline, &target, length_ms)
        .await?
        .into_iter()
        .map(|segment| segment.ending_with(length_ms))
        .collect();
    Ok(json!({"segments": segments}))
}