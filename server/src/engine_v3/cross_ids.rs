use super::*;
use viptv_engine::identity::ExternalId;

const BASE: &str = concat!(
    "https://raw.githubusercontent.com/Fribb/anime-lists/",
    "c6012439e4d3ac1914e5624a953d01f079841693",
    "/anime-list-full.json"
);
const BASE_VARIABLE: &str = "VIPTV_FRIBB_BASE";
const WAIT: Duration = Duration::from_secs(3);
const STALLED: Duration = Duration::from_secs(10);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(120);
const REFRESH: Duration = Duration::from_secs(24 * 60 * 60);
const RETRY: Duration = Duration::from_secs(15);
const MAX_RESPONSE: usize = 32 * 1024 * 1024;
const SHOW_NAMESPACES: [&str; 3] = ["tvdb", "tmdb", "imdb"];
const ANIME_NAMESPACES: [&str; 5] = ["anidb", "mal", "anilist", "kitsu", "simkl"];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CrossIds {
    pub(crate) mal: Option<u64>,
    pub(crate) anilist: Option<u64>,
    pub(crate) anidb: Option<u64>,
    pub(crate) tvdb: Option<u64>,
    pub(crate) tmdb: Option<u64>,
    pub(crate) imdb: Option<String>,
    pub(crate) season: Option<u32>,
    pub(crate) episode_offset: Option<u32>,
}

impl CrossIds {
    pub(crate) fn external_ids(&self) -> Vec<ExternalId> {
        let mut ids = Vec::new();
        for (namespace, value) in [
            ("anidb", self.anidb.map(|v| v.to_string())),
            ("tvdb", self.tvdb.map(|v| v.to_string())),
            ("tmdb", self.tmdb.map(|v| v.to_string())),
            ("imdb", self.imdb.clone()),
            ("mal", self.mal.map(|v| v.to_string())),
        ] {
            let Some(value) = value else {
                continue;
            };
            let id = ExternalId {
                namespace: namespace.into(),
                value,
            };
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        ids
    }

    fn add(&mut self, id: &ExternalId) {
        let parsed = match id.namespace.as_str() {
            "anidb" => id.value.parse().ok().map(|value| (1, value, None)),
            "tvdb" => id.value.parse().ok().map(|value| (2, value, None)),
            "tmdb" => id.value.parse().ok().map(|value| (3, value, None)),
            "imdb" => Some((4, 0, Some(id.value.clone()))),
            "mal" => id.value.parse().ok().map(|value| (5, value, None)),
            "anilist" => id.value.parse().ok().map(|value| (6, value, None)),
            _ => None,
        };
        let Some((namespace, value, imdb)) = parsed else {
            return;
        };
        match namespace {
            1 => self.anidb = self.anidb.or(Some(value)),
            2 => self.tvdb = self.tvdb.or(Some(value)),
            3 => self.tmdb = self.tmdb.or(Some(value)),
            4 => {
                if self.imdb.is_none() {
                    self.imdb = imdb;
                }
            }
            5 => self.mal = self.mal.or(Some(value)),
            _ => {}
        }
    }

    fn merge(&mut self, entry: &Entry) {
        self.anidb = self.anidb.or(entry.anidb);
        self.tvdb = self.tvdb.or(entry.tvdb);
        self.tmdb = self.tmdb.or(entry.tmdb);
        if self.imdb.is_none() {
            self.imdb = entry.imdb.clone();
        }
        self.mal = self.mal.or(entry.mal);
        self.anilist = self.anilist.or(entry.anilist);
        self.season = self.season.or(entry.season.filter(|season| *season > 0));
        self.episode_offset = self
            .episode_offset
            .or(entry.offset().filter(|offset| *offset > 0));
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AnimeEntry {
    pub(crate) mal: u64,
    pub(crate) anilist: Option<u64>,
    pub(crate) simkl: Option<u64>,
    pub(crate) tvdb: Option<u64>,
    pub(crate) tmdb: Option<u64>,
    pub(crate) imdb: Option<String>,
    pub(crate) tvdb_season: Option<u32>,
    pub(crate) tvdb_offset: Option<u32>,
}

#[derive(Clone, Debug)]
struct Entry {
    keys: Vec<String>,
    mal: Option<u64>,
    anilist: Option<u64>,
    anidb: Option<u64>,
    simkl: Option<u64>,
    tvdb: Option<u64>,
    tmdb: Option<u64>,
    imdb: Option<String>,
    season: Option<u32>,
    episode_offset: Option<i64>,
}

impl Entry {
    fn from(raw: RawEntry) -> Option<Self> {
        let tmdb = raw.themoviedb_id.and_then(|value| value.tv);
        let imdb = raw.imdb_id.into_iter().next();
        let mut keys = Vec::new();
        for (namespace, value) in [
            ("anidb", raw.anidb_id),
            ("mal", raw.mal_id),
            ("anilist", raw.anilist_id),
            ("kitsu", raw.kitsu_id),
            ("simkl", raw.simkl_id),
            ("tvdb", raw.tvdb_id),
            ("tmdb", tmdb),
        ] {
            if let Some(value) = value {
                keys.push(format!("{namespace}:{value}"));
            }
        }
        if let Some(imdb) = &imdb {
            keys.push(format!("imdb:{imdb}"));
        }
        if keys.is_empty() {
            return None;
        }
        Some(Self {
            keys,
            mal: raw.mal_id,
            anilist: raw.anilist_id,
            anidb: raw.anidb_id,
            simkl: raw.simkl_id,
            tvdb: raw.tvdb_id,
            tmdb,
            imdb,
            season: raw.season.and_then(|season| season.tvdb),
            episode_offset: raw.episode_offset.and_then(|offset| offset.tvdb),
        })
    }

    fn offset(&self) -> Option<u32> {
        u32::try_from(self.episode_offset.unwrap_or(0)).ok()
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RawEntry {
    anidb_id: Option<u64>,
    mal_id: Option<u64>,
    anilist_id: Option<u64>,
    kitsu_id: Option<u64>,
    simkl_id: Option<u64>,
    tvdb_id: Option<u64>,
    themoviedb_id: Option<RawTmdb>,
    imdb_id: Vec<String>,
    season: Option<RawSeason>,
    episode_offset: Option<RawOffset>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RawSeason {
    tvdb: Option<u32>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RawOffset {
    tvdb: Option<i64>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RawTmdb {
    tv: Option<u64>,
}

struct Mapping {
    entries: Vec<Entry>,
    index: HashMap<String, Vec<usize>>,
}

impl Mapping {
    fn parse(bytes: &[u8]) -> Option<Self> {
        let mut output = None;
        let mut deserializer = serde_json::Deserializer::from_slice(bytes);
        let visitor = MappingVisitor(&mut output);
        if serde::de::Deserializer::deserialize_seq(&mut deserializer, visitor).is_err() {
            return None;
        }
        output
    }

    fn lookup(&self, id: &ExternalId) -> Option<&Entry> {
        self.index
            .get(&format!("{}:{}", id.namespace, id.value))
            .and_then(|positions| positions.first())
            .map(|position| &self.entries[*position])
    }

    fn anime_entries(&self, ids: &[ExternalId]) -> Vec<AnimeEntry> {
        let mut positions: Vec<usize> = ids
            .iter()
            .filter(|id| SHOW_NAMESPACES.contains(&id.namespace.as_str()))
            .filter_map(|id| self.index.get(&format!("{}:{}", id.namespace, id.value)))
            .flatten()
            .copied()
            .collect();
        positions.sort_unstable();
        positions.dedup();
        positions
            .into_iter()
            .filter_map(|position| {
                let entry = &self.entries[position];
                Some(AnimeEntry {
                    mal: entry.mal?,
                    anilist: entry.anilist,
                    simkl: entry.simkl,
                    tvdb: entry.tvdb,
                    tmdb: entry.tmdb,
                    imdb: entry.imdb.clone(),
                    tvdb_season: entry.season,
                    tvdb_offset: entry.offset(),
                })
            })
            .collect()
    }
}

struct MappingVisitor<'a>(&'a mut Option<Mapping>);

impl<'de> serde::de::Visitor<'de> for MappingVisitor<'_> {
    type Value = ();

    fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        formatter.write_str("an array of anime id mappings")
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        let mut entries = Vec::new();
        let mut index = HashMap::new();
        while let Some(row) = seq.next_element::<Value>()? {
            let Some(entry) = serde_json::from_value(row).ok().and_then(Entry::from) else {
                continue;
            };
            let position = entries.len();
            for key in entry.keys.iter().cloned() {
                let positions: &mut Vec<usize> = index.entry(key).or_default();
                if !positions.contains(&position) {
                    positions.push(position);
                }
            }
            entries.push(entry);
        }
        if !entries.is_empty() {
            *self.0 = Some(Mapping { entries, index });
        }
        Ok(())
    }
}

pub(crate) struct Known(Option<Arc<Mapping>>);

impl Known {
    pub(crate) fn resolve(&self, ids: &[ExternalId]) -> CrossIds {
        let mut cross = CrossIds::default();
        for id in ids {
            cross.add(id);
        }
        let Some(mapping) = &self.0 else {
            return cross;
        };
        for id in ids {
            if let Some(entry) = mapping.lookup(id) {
                cross.merge(entry);
            }
        }
        cross
    }

    pub(crate) fn is_missing_for(&self, ids: &[ExternalId]) -> bool {
        self.0.is_none()
            && ids.iter().any(|id| {
                let namespace = id.namespace.as_str();
                SHOW_NAMESPACES.contains(&namespace) || ANIME_NAMESPACES.contains(&namespace)
            })
    }

    pub(crate) fn anime_entries(&self, ids: &[ExternalId]) -> Vec<AnimeEntry> {
        self.0
            .as_ref()
            .map(|mapping| mapping.anime_entries(ids))
            .unwrap_or_default()
    }
}

#[derive(Default)]
struct Latest {
    mapping: Option<Arc<Mapping>>,
    downloading: bool,
    next: Option<tokio::time::Instant>,
}

pub(crate) struct Service {
    client: reqwest::Client,
    base: String,
    latest: tokio::sync::watch::Sender<Latest>,
}

impl Service {
    pub(crate) fn from_env() -> Result<Self, String> {
        Self::new(std::env::var(BASE_VARIABLE).unwrap_or_else(|_| BASE.into()))
    }

    fn new(base: String) -> Result<Self, String> {
        Ok(Self {
            client: reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(3))
                .read_timeout(STALLED)
                .timeout(DOWNLOAD_TIMEOUT)
                .user_agent(concat!("VIPTV/", env!("CARGO_PKG_VERSION")))
                .build()
                .map_err(|_| "Fribb mapping HTTP client unavailable")?,
            base,
            latest: tokio::sync::watch::Sender::new(Latest::default()),
        })
    }

    #[cfg(test)]
    pub(crate) fn fixture(base: &str) -> Self {
        Self::new(base.into()).unwrap()
    }

    pub(crate) fn is_loopback_fixture(&self) -> bool {
        url::Url::parse(&self.base).ok().is_some_and(|url| {
            url.host_str().is_some_and(|host| host == "localhost")
                || matches!(url.host(), Some(url::Host::Ipv4(ip)) if ip.is_loopback())
        })
    }

    pub(crate) async fn resolve(self: &Arc<Self>, ids: &[ExternalId]) -> CrossIds {
        self.known().await.resolve(ids)
    }

    pub(crate) async fn known(self: &Arc<Self>) -> Known {
        self.refresh();
        let mut latest = self.latest.subscribe();
        let settled = latest.wait_for(|latest| latest.mapping.is_some() || !latest.downloading);
        let mapping = match tokio::time::timeout(WAIT, settled).await {
            Ok(Ok(latest)) => latest.mapping.clone(),
            _ => None,
        };
        Known(mapping)
    }

    fn refresh(self: &Arc<Self>) {
        let due = self.latest.send_if_modified(|latest| {
            let due = !latest.downloading && latest.next.is_none_or(|next| next <= tokio::time::Instant::now());
            latest.downloading |= due;
            due
        });
        if !due {
            return;
        }
        let service = self.clone();
        tokio::spawn(async move {
            let mapping = service.fetch().await;
            let pause = if mapping.is_some() { REFRESH } else { RETRY };
            service.latest.send_modify(|latest| {
                *latest = Latest {
                    mapping: mapping.map(Arc::new).or(latest.mapping.take()),
                    downloading: false,
                    next: Some(tokio::time::Instant::now() + pause),
                };
            });
        });
    }

    async fn fetch(&self) -> Option<Mapping> {
        let mut response = self.client.get(&self.base).send().await.ok()?;
        if response.status().as_u16() != 200 {
            return None;
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            if body.len() + chunk.len() > MAX_RESPONSE {
                return None;
            }
            body.extend_from_slice(&chunk);
        }
        Mapping::parse(&body)
    }
}
