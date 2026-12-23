use super::*;

pub(crate) fn init_progress_context(db: &Connection) -> rusqlite::Result<()> {
    let mut query = db.prepare("PRAGMA table_info(progress)")?;
    let columns = query
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if !columns.iter().any(|column| column == "context") {
        db.execute_batch("ALTER TABLE progress ADD COLUMN context TEXT NOT NULL DEFAULT '{}'")?;
    }
    Ok(())
}

pub(crate) const CONTEXT_FIELDS: [&str; 15] = [
    "series_id",
    "season",
    "episode",
    "year",
    "releaseInfo",
    "imdb_id",
    "tmdb_id",
    "source_addon_id",
    "source_name",
    "source_fingerprint",
    "source_binge_group",
    "source_release_group",
    "source_quality",
    "source_audio",
    "audio_language",
];

pub(crate) fn matching_context(value: &Value) -> Result<Value, ApiError> {
    let mut context = serde_json::Map::new();
    for key in CONTEXT_FIELDS {
        let field = &value[key];
        if field.is_null() {
            continue;
        }
        let invalid = || ApiError::from(format!("Invalid {key}"));
        let clean = match key {
            "season" | "episode" | "year" => {
                let number = field.as_i64().ok_or_else(invalid)?;
                let range = if key == "year" {
                    1870..=2200
                } else {
                    0..=100_000
                };
                if !range.contains(&number) {
                    return Err(invalid());
                }
                json!(number)
            }
            "tmdb_id" => {
                let text = if let Some(text) = field.as_str() {
                    text.trim().to_owned()
                } else if let Some(n) = field.as_u64() {
                    n.to_string()
                } else if let Some(n) = field.as_f64().filter(|n| {
                    n.is_finite() && n.fract() == 0.0 && *n > 0.0 && *n <= 2_147_483_647.0
                }) {
                    (n as u64).to_string()
                } else {
                    return Err(invalid());
                };
                let digits = text.strip_prefix("tmdb:").unwrap_or(&text);
                if digits.is_empty()
                    || digits.len() > 12
                    || !digits.bytes().all(|b| b.is_ascii_digit())
                {
                    return Err(invalid());
                }
                let number = digits.parse::<u64>().map_err(|_| invalid())?;
                if number == 0 || number > 2_147_483_647 {
                    return Err(invalid());
                }
                json!(number.to_string())
            }
            _ => {
                let text = field.as_str().ok_or_else(invalid)?.trim();
                let limit = match key {
                    "releaseInfo" | "source_addon_id" => 128,
                    "source_name" => 256,
                    "source_fingerprint" => 64,
                    _ => 512,
                };
                if text.is_empty() || text.len() > limit || text.chars().any(char::is_control) {
                    return Err(invalid());
                }
                if key == "imdb_id" && text.chars().any(char::is_whitespace) {
                    return Err(invalid());
                }
                if key == "imdb_id" {
                    let text = text.to_ascii_lowercase();
                    let digits = text
                        .strip_prefix("imdb:")
                        .unwrap_or(&text)
                        .strip_prefix("tt")
                        .ok_or_else(invalid)?;
                    if !(5..=12).contains(&digits.len())
                        || !digits.bytes().all(|b| b.is_ascii_digit())
                    {
                        return Err(invalid());
                    }
                    json!(format!("tt{digits}"))
                } else {
                    json!(text)
                }
            }
        };
        context.insert(key.to_owned(), clean);
    }
    Ok(Value::Object(context))
}

pub(crate) fn blank_name(value: &Value) -> bool {
    value["name"]
        .as_str()
        .is_none_or(|name| name.trim().is_empty())
}

pub(crate) fn enrichment_id(value: &Value, kind: &str, id: &str) -> String {
    if kind == "series" {
        if let Some(parent) = value["series_id"].as_str() {
            return parent.to_owned();
        }
        let parts = id.rsplitn(3, ':').collect::<Vec<_>>();
        if parts.len() == 3 && parts[0].parse::<u32>().is_ok() && parts[1].parse::<u32>().is_ok() {
            return parts[2].to_owned();
        }
    }
    id.to_owned()
}

pub(crate) fn release_year(value: &Value) -> Option<Value> {
    let year = value.as_str()?.get(..4)?.parse::<i64>().ok()?;
    (1870..=2200).contains(&year).then(|| json!(year))
}

pub(crate) fn enrich_matching(request: &mut Value, meta: &Value) {
    if blank_name(request) {
        if let Some(name) = meta["name"].as_str().map(str::trim).filter(|name| {
            !name.is_empty() && name.len() <= 512 && !name.chars().any(char::is_control)
        }) {
            request["name"] = json!(name);
        }
    }
    if request["year"].is_null() {
        if let Some(year) = release_year(&request["releaseInfo"]) {
            request["year"] = year;
        }
    }
    for key in ["year", "releaseInfo", "imdb_id", "tmdb_id"] {
        if request[key].is_null() && !meta[key].is_null() {
            if let Ok(clean) = matching_context(&json!({key:meta[key]})) {
                request[key] = clean[key].clone();
            }
        }
    }
    if request["year"].is_null() {
        if let Some(year) = release_year(&request["releaseInfo"]) {
            request["year"] = year;
        }
    }
}

pub(crate) fn season_episode(value: &Value) -> Option<(i64, i64)> {
    let season = value["season"].as_i64()?;
    let episode = value["episode"].as_i64()?;
    (season >= 0 && episode >= 0).then_some((season, episode))
}

/// Series episodes carry their own air year in provider and metadata payloads.
/// The series premiere year is the only year the title matcher may see.
pub(crate) fn enrich_episode_context(request: &mut Value, meta: &Value) {
    let Some((season, episode)) = season_episode(request) else {
        return;
    };
    let series_year = ["year", "releaseInfo"].iter().find_map(|key| {
        let value = meta.get(*key)?;
        match value {
            Value::Number(number) => number.as_i64(),
            Value::String(text) => text
                .get(..4)
                .and_then(|year| year.parse::<i64>().ok()),
            _ => None,
        }
    });
    if let Some(year) = series_year.filter(|year| (1870..=2200).contains(year)) {
        request["year"] = json!(year);
    }
    let Some(video) = meta
        .get("videos")
        .and_then(Value::as_array)
        .and_then(|videos| {
            videos.iter().find(|video| {
                video["season"].as_i64() == Some(season)
                    && video["episode"].as_i64() == Some(episode)
            })
        })
    else {
        return;
    };
    if let Some(title) = ["name", "title"].iter().find_map(|key| {
        video
            .get(*key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|title| {
                !title.is_empty() && title.len() <= 512 && !title.chars().any(char::is_control)
            })
    }) {
        request["episode_title"] = json!(title);
    }
    if let Some(date) = ["released", "date"]
        .iter()
        .find_map(|key| video.get(*key).and_then(Value::as_str))
        .and_then(viptv_provider::normalize::parse_iso_date)
    {
        request["episode_air_date"] = json!(date);
    }
}

const LOOKUP_TIMEOUT: Duration = Duration::from_secs(2);
const LOOKUP_CACHE_TTL: Duration = Duration::from_secs(6 * 60 * 60);
const LOOKUP_CACHE_CAP: usize = 2048;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ResolvedIds {
    pub(crate) tmdb: Option<String>,
    pub(crate) tvdb: Option<String>,
}

struct LookupEntry {
    at: Instant,
    ids: ResolvedIds,
}

fn lookup_cache() -> &'static Mutex<HashMap<String, LookupEntry>> {
    static CACHE: std::sync::OnceLock<Mutex<HashMap<String, LookupEntry>>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cached_ids(imdb: &str) -> Option<ResolvedIds> {
    let mut cache = lookup_cache().lock().ok()?;
    let entry = cache.get(imdb)?;
    if entry.at.elapsed() > LOOKUP_CACHE_TTL {
        cache.remove(imdb);
        return None;
    }
    Some(entry.ids.clone())
}

fn store_ids(imdb: &str, ids: &ResolvedIds) {
    if let Ok(mut cache) = lookup_cache().lock() {
        if cache.len() >= LOOKUP_CACHE_CAP {
            cache.clear();
        }
        cache.insert(
            imdb.to_owned(),
            LookupEntry {
                at: Instant::now(),
                ids: ids.clone(),
            },
        );
    }
}

fn lookup_client() -> &'static reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(LOOKUP_TIMEOUT)
            .timeout(LOOKUP_TIMEOUT)
            .user_agent(concat!("VIPTV/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("lookup HTTP client")
    })
}

fn external_imdb(value: &Value) -> Option<String> {
    viptv_provider::normalize::imdb_id(value.get("imdb_id")).or_else(|| {
        let id = value["id"].as_str()?.split(':').next()?;
        let id = Value::String(id.to_owned());
        viptv_provider::normalize::imdb_id(Some(&id))
    })
}

fn has_tmdb(value: &Value) -> bool {
    viptv_provider::normalize::tmdb_id(value.get("tmdb_id"))
        .or_else(|| viptv_provider::normalize::tmdb_id(value.get("tmdb")))
        .is_some()
}

fn apply_ids(value: &mut Value, ids: &ResolvedIds) {
    if let Some(tmdb) = &ids.tmdb {
        if !has_tmdb(value) {
            value["tmdb_id"] = json!(tmdb);
        }
    }
    if let Some(tvdb) = &ids.tvdb {
        if value["tvdb_id"].is_null() {
            value["tvdb_id"] = json!(tvdb);
        }
    }
}

const FRIBB_RETRY: Duration = Duration::from_secs(10 * 60);

fn fribb_next() -> &'static Mutex<Option<Instant>> {
    static NEXT: std::sync::OnceLock<Mutex<Option<Instant>>> = std::sync::OnceLock::new();
    NEXT.get_or_init(|| Mutex::new(None))
}

fn fribb_allowed() -> bool {
    fribb_next()
        .lock()
        .ok()
        .and_then(|next| *next)
        .is_none_or(|next| Instant::now() >= next)
}

fn fribb_defer() {
    if let Ok(mut next) = fribb_next().lock() {
        *next = Some(Instant::now() + FRIBB_RETRY);
    }
}

fn tmdb_find_result(body: &Value) -> Option<String> {
    ["tv_results", "movie_results"]
        .iter()
        .find_map(|key| body.get(*key)?.as_array()?.first()?.get("id")?.as_u64())
        .map(|id| id.to_string())
}

fn tmdb_base() -> String {
    std::env::var("VIPTV_TMDB_BASE")
        .ok()
        .or_else(|| std::env::var("TMDB_API_BASE").ok())
        .unwrap_or_else(|| "https://api.themoviedb.org/3".into())
}

fn tmdb_key() -> Option<String> {
    std::env::var("VIPTV_TMDB_API_KEY")
        .ok()
        .or_else(|| std::env::var("TMDB_API_KEY").ok())
        .map(|key| key.trim().to_owned())
        .filter(|key| !key.is_empty())
}

async fn tmdb_lookup(imdb: &str) -> Option<String> {
    let key = tmdb_key()?;
    let response = lookup_client()
        .get(format!("{}/find/{imdb}", tmdb_base().trim_end_matches('/')))
        .query(&[("external_source", "imdb_id"), ("api_key", key.as_str())])
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let body: Value = response.json().await.ok()?;
    tmdb_find_result(&body)
}

async fn simkl_lookup(app: &App, imdb: &str) -> Option<ResolvedIds> {
    let ids = tokio::time::timeout(
        LOOKUP_TIMEOUT,
        app.simkl.resolve_ids_by_imdb(&app.db, imdb),
    )
    .await
    .ok()??;
    Some(ResolvedIds {
        tmdb: ids.tmdb_id.map(|id| id.to_string()),
        tvdb: ids.tvdb_id.map(|id| id.to_string()),
    })
}

/// Bounded, cached IMDb to TMDB/TVDB resolution. Discovery must never wait on a
/// metadata directory, so every directory call shares a two second budget.
pub(crate) async fn resolve_external_ids(app: &App, value: &mut Value) {
    if has_tmdb(value) {
        return;
    }
    let Some(imdb) = external_imdb(value) else {
        return;
    };
    if let Some(ids) = cached_ids(&imdb) {
        apply_ids(value, &ids);
        return;
    }
    let mut ids = ResolvedIds::default();
    let identity = [viptv_engine::identity::ExternalId {
        namespace: "imdb".into(),
        value: imdb.clone(),
    }];
    // The Fribb table is a large, anime-focused download. A stalled fetch must
    // not tax every discovery request, so defer it after one slow attempt.
    if fribb_allowed() {
        match tokio::time::timeout(LOOKUP_TIMEOUT, app.cross_ids.resolve(&identity)).await {
            Ok(cross) => {
                ids.tmdb = cross.tmdb.map(|id| id.to_string());
                ids.tvdb = cross.tvdb.map(|id| id.to_string());
            }
            Err(_) => fribb_defer(),
        }
    }
    if ids.tmdb.is_none() {
        if let Some(tmdb) = tmdb_lookup(&imdb).await {
            ids.tmdb = Some(tmdb);
        }
    }
    if ids.tmdb.is_none() || ids.tvdb.is_none() {
        if let Some(simkl) = simkl_lookup(app, &imdb).await {
            ids.tmdb = ids.tmdb.or(simkl.tmdb);
            ids.tvdb = ids.tvdb.or(simkl.tvdb);
        }
    }
    store_ids(&imdb, &ids);
    apply_ids(value, &ids);
}

pub(crate) fn legacy_series_id(id: &str) -> &str {
    let parts: Vec<_> = id.split(':').collect();
    if parts.len() == 3
        && parts[0]
            .strip_prefix("tt")
            .is_some_and(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
        && parts[1..]
            .iter()
            .all(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
    {
        parts[0]
    } else {
        id
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn episode_context_keeps_the_series_premiere_year() {
        let meta = json!({
            "name": "Kim Possible",
            "year": 2002,
            "videos": [
                {"season": 1, "episode": 1, "name": "Crush", "released": "2002-06-07"},
                {"season": 2, "episode": 1, "name": "Naked Genius", "released": "2003-07-18"}
            ]
        });
        let mut request = json!({"id":"tt0278866:2:1","type":"series","season":2,"episode":1,"year":2003});
        enrich_episode_context(&mut request, &meta);
        assert_eq!(request["year"], 2002);
        assert_eq!(request["episode_title"], "Naked Genius");
        assert_eq!(request["episode_air_date"], "2003-07-18");
    }

    #[test]
    fn episode_context_requires_coordinates_and_keeps_movies_untouched() {
        let meta = json!({"year": 2010, "videos": [{"season": 1, "episode": 1, "name": "Pilot"}]});
        let mut movie = json!({"id":"tt1375666","type":"movie"});
        enrich_episode_context(&mut movie, &meta);
        assert!(movie["year"].is_null());
        assert!(movie["episode_title"].is_null());

        let mut series = json!({"id":"tt1:3:4","type":"series","season":3,"episode":4});
        enrich_episode_context(&mut series, &meta);
        assert_eq!(series["year"], 2010);
        assert!(series["episode_title"].is_null());
    }

    #[test]
    fn provider_metadata_ids_normalize_consistently() {
        let value = json!({"id":"tt0278866:2:1"});
        assert_eq!(external_imdb(&value).as_deref(), Some("tt0278866"));
        let value = json!({"imdb_id":"imdb:tt0278866","tmdb_id":"tmdb:2345"});
        assert_eq!(external_imdb(&value).as_deref(), Some("tt0278866"));
        assert!(has_tmdb(&value));
        assert!(!has_tmdb(&json!({"tmdb_id": "0"})));
    }

    #[test]
    fn directory_responses_are_parsed_conservatively() {
        assert_eq!(
            tmdb_find_result(&json!({"tv_results":[{"id":2345}],"movie_results":[]})),
            Some("2345".into())
        );
        assert_eq!(tmdb_find_result(&json!({})), None);
    }

    #[tokio::test]
    async fn a_tmdb_id_from_simkl_reaches_source_matching() {
        let simkl = Router::new()
            .route("/redirect", get(|| async { crate::simkl::redirect::fixture::answer("movies/53536/terminator-3") }))
            .route(
                "/movies/53536",
                get(|| async {
                    axum::Json(json!({"title":"Terminator 3","ids":{"simkl":53536,"tmdb":"296","imdb":"tt0181852","tvdb":"663"}}))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = crate::test_support::spawn(async move { axum::serve(listener, simkl).await.unwrap() });
        let mut app = crate::test_support::app();
        app.simkl = Arc::new(crate::simkl::Service::fixture_public(&format!("http://{address}")));
        let ids = simkl_lookup(&app, "tt0181852").await.unwrap();
        task.abort();
        assert_eq!(ids, ResolvedIds { tmdb: Some("296".into()), tvdb: Some("663".into()) });
        let mut value = json!({"id":"tt0181852","type":"movie","name":"Terminator 3"});
        apply_ids(&mut value, &ids);
        let request = viptv_provider::candidate::MatchRequest::parse(&value, "movie").unwrap();
        assert!(request.ids.contains("tmdb:296"), "{:?}", request.ids);
    }
}
