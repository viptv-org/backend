use super::*;
use viptv_engine::{
    capabilities::Capability,
    continuation::EpisodeAvailability,
    identity::ExternalId,
    origin::MetadataOrigin,
    presentation::{CatalogPage, Card, DetailSnapshot},
    registry::Registry,
};

pub(crate) const PAGE_SIZE: usize = 48;
const SEARCH_LIMIT: usize = 24;
const INFO_BUDGET: Duration = Duration::from_secs(4);
const ENRICH_BUDGET: Duration = Duration::from_secs(4);
const MAX_CATEGORIES: usize = 500;
const EPISODE_STREAM_NAMESPACE: &str = "xtream_episode";

#[derive(Clone, Debug)]
pub(crate) struct Provider {
    pub(crate) id: i64,
    pub(crate) name: String,
    pub(crate) movies: bool,
    pub(crate) series: bool,
    pub(crate) filter_adult: bool,
}
impl Provider {
    pub(crate) fn kinds(&self) -> impl Iterator<Item = &'static str> + '_ {
        [("movie", self.movies), ("series", self.series)]
            .into_iter()
            .filter_map(|(kind, enabled)| enabled.then_some(kind))
    }
    pub(crate) fn serves(&self, kind: &str) -> bool {
        self.kinds().any(|served| served == kind)
    }
    pub(crate) fn row_title(&self, kind: &str) -> String {
        format!("{} {}", self.name, kind_label(kind))
    }
}

pub(crate) fn capabilities(live: bool, vod: bool) -> Vec<Capability> {
    let mut capabilities = Vec::new();
    if live {
        capabilities.push(Capability::LiveTv);
    }
    capabilities.push(Capability::Sources);
    if vod {
        capabilities.extend([Capability::Search, Capability::Discovery]);
    }
    capabilities
}

const CATALOG_CAPABILITIES_MIGRATION: i64 = 5;

pub(crate) fn migrate_catalog_capabilities(db: &Connection) -> rusqlite::Result<()> {
    let tx = db.unchecked_transaction()?;
    let done: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version=?1)",
        [CATALOG_CAPABILITIES_MIGRATION],
        |row| row.get(0),
    )?;
    if done {
        return Ok(());
    }
    let serving = tx
        .prepare(
            "SELECT o.account_id,'iptv:'||p.id FROM providers p JOIN provider_ownership o ON o.provider_id=p.id
            WHERE p.enable_movies=1 OR p.enable_series=1",
        )?
        .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<HashSet<_>>>()?;
    let profiles = tx
        .prepare("SELECT profile_id,account_id,revision,value FROM engine_profile_configuration")?
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (profile, account, revision, value) in profiles {
        let Ok(mut configuration) =
            serde_json::from_str::<viptv_engine::profile::ProfileConfiguration>(&value)
        else {
            continue;
        };
        let mut changed = false;
        for assignment in &mut configuration.assignments {
            if !serving.contains(&(account, assignment.connection_id.clone())) {
                continue;
            }
            for capability in [Capability::Search, Capability::Discovery] {
                if !assignment.enabled.contains(&capability) {
                    assignment.enabled.push(capability);
                    changed = true;
                }
            }
        }
        if !changed {
            continue;
        }
        configuration.scope.revision = (revision as u64).saturating_add(1);
        let value = serde_json::to_string(&configuration)
            .map_err(|_| rusqlite::Error::InvalidParameterName("profile_configuration".into()))?;
        tx.execute(
            "UPDATE engine_profile_configuration SET revision=?3,value=?4 WHERE profile_id=?1 AND account_id=?2",
            params![profile, account, configuration.scope.revision as i64, value],
        )?;
    }
    tx.execute(
        "INSERT INTO schema_migrations(version,applied_at) VALUES(?1,?2)",
        params![CATALOG_CAPABILITIES_MIGRATION, util::now()],
    )?;
    tx.commit()
}

pub(crate) fn kind_label(kind: &str) -> &'static str {
    if kind == "series" {
        "Series"
    } else {
        "Movies"
    }
}

pub(crate) fn connection_provider(id: &str) -> Option<i64> {
    let provider = id.strip_prefix("iptv:")?.parse::<i64>().ok().filter(|id| *id > 0)?;
    (id == format!("iptv:{provider}")).then_some(provider)
}

pub(crate) fn origin(provider: i64) -> MetadataOrigin {
    MetadataOrigin {
        provider_id: "iptv".into(),
        connection_id: Some(format!("iptv:{provider}")),
        incarnation: None,
    }
}

pub(crate) fn owned(db: &Connection, account: i64, provider: i64) -> Result<bool, ApiError> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM providers p JOIN provider_ownership o ON o.provider_id=p.id WHERE p.id=?1 AND o.account_id=?2 AND p.enabled=1)",
        params![provider, account],
        |row| row.get(0),
    )
    .map_err(db_error)
}

pub(crate) fn providers(
    db: &Connection,
    account: i64,
    connection_ids: impl IntoIterator<Item = i64>,
) -> Result<Vec<Provider>, ApiError> {
    let mut statement = db
        .prepare(
            "SELECT p.id,p.name,p.enable_movies,p.enable_series,p.filter_adult FROM providers p
            JOIN provider_ownership o ON o.provider_id=p.id
            WHERE p.id=?1 AND o.account_id=?2 AND p.enabled=1",
        )
        .map_err(db_error)?;
    let mut found = Vec::new();
    for id in connection_ids {
        let provider = statement
            .query_row(params![id, account], |row| {
                Ok(Provider {
                    id: row.get(0)?,
                    name: row
                        .get::<_, String>(1)?
                        .chars()
                        .filter(|c| !c.is_control())
                        .take(128)
                        .collect(),
                    movies: row.get(2)?,
                    series: row.get(3)?,
                    filter_adult: row.get(4)?,
                })
            })
            .optional()
            .map_err(db_error)?;
        found.extend(provider.filter(|provider| provider.movies || provider.series));
    }
    Ok(found)
}

pub(crate) fn assigned(
    app: &App,
    lease: &ResourceLease,
    profile: i64,
    capability: Capability,
) -> Result<(Vec<Provider>, u64), ApiError> {
    let (configuration, connections) = configuration::read(app, lease, profile)?;
    let selected = Registry::builtin()
        .connections_for(&configuration, &connections, capability)
        .map_err(|_| ApiError::from("Integration unavailable"))?;
    let ids = selected
        .iter()
        .filter(|connection| connection.plugin_id == "xtream")
        .filter_map(|connection| connection_provider(&connection.id))
        .collect::<Vec<_>>();
    let account = lease.principal.account_id().ok_or_else(auth::forbidden)?;
    let db = app
        .db
        .lock()
        .map_err(|_| ApiError::from("Database unavailable"))?;
    if kids::restricted(&db, &lease.principal)? {
        return Ok((vec![], configuration.scope.revision));
    }
    Ok((providers(&db, account, ids)?, configuration.scope.revision))
}

struct VodRow {
    id: String,
    stream_id: String,
    name: String,
    year: Option<u32>,
    poster: Option<String>,
    imdb_id: Option<String>,
    tmdb_id: Option<String>,
    details: Value,
    is_adult: bool,
}

const VOD_COLUMNS: &str = "v.id,v.stream_id,v.name,v.year,v.poster,v.imdb_id,v.tmdb_id,v.details,(v.is_adult=1 OR COALESCE(c.is_adult,0)=1)";

fn vod_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<VodRow> {
    Ok(VodRow {
        id: row.get(0)?,
        stream_id: row.get(1)?,
        name: row.get(2)?,
        year: row.get(3)?,
        poster: row.get(4)?,
        imdb_id: row.get(5)?,
        tmdb_id: row.get(6)?,
        details: row
            .get::<_, String>(7)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_else(|| json!({})),
        is_adult: row.get(8)?,
    })
}

fn fts_query(query: &str) -> Option<String> {
    let terms = query
        .split(|c: char| !c.is_alphanumeric())
        .filter(|term| !term.is_empty())
        .take(16)
        .map(|term| format!("\"{term}\"*"))
        .collect::<Vec<_>>();
    (!terms.is_empty()).then(|| terms.join(" "))
}

pub(crate) fn search(
    db: &Connection,
    provider: &Provider,
    kind: &str,
    query: &str,
) -> Result<Vec<Card>, ApiError> {
    if !provider.serves(kind) {
        return Ok(vec![]);
    }
    let Some(matcher) = fts_query(query) else {
        return Ok(vec![]);
    };
    let sql = format!(
        "SELECT {VOD_COLUMNS} FROM provider_vod_search_v2 s
        JOIN provider_vod v ON v.rowid=s.rowid
        LEFT JOIN provider_vod_categories_v2 c ON c.provider_id=v.provider_id AND c.kind=v.kind AND c.id=v.category_id
        WHERE provider_vod_search_v2 MATCH ?1 AND v.provider_id=?2 AND v.kind=?3
        AND (?4=0 OR (v.is_adult=0 AND COALESCE(c.is_adult,0)=0))
        ORDER BY bm25(provider_vod_search_v2),v.id LIMIT ?5"
    );
    let rows = db
        .prepare(&sql)
        .map_err(db_error)?
        .query_map(
            params![matcher, provider.id, kind, provider.filter_adult, SEARCH_LIMIT],
            vod_row,
        )
        .map_err(db_error)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(db_error)?;
    let mut cards = cards(provider.id, kind, &rows)?;
    viptv_engine::search::rank(&mut cards, query);
    Ok(cards)
}

pub(crate) struct Catalog {
    pub(crate) provider: Provider,
    pub(crate) kind: &'static str,
    pub(crate) categories: Vec<(String, String)>,
}
impl Catalog {
    pub(crate) fn id(&self) -> String {
        format!("iptv:{}:{}", self.provider.id, self.kind)
    }
}

pub(crate) fn catalogs(db: &Connection, providers: Vec<Provider>) -> Result<Vec<Catalog>, ApiError> {
    let mut statement = db
        .prepare(
            "SELECT id,name FROM provider_vod_categories_v2 WHERE provider_id=?1 AND kind=?2 AND (?3=0 OR is_adult=0)
            ORDER BY ordinal,id LIMIT ?4",
        )
        .map_err(db_error)?;
    let mut catalogs = Vec::new();
    for provider in providers {
        for kind in provider.kinds().collect::<Vec<_>>() {
            let categories = statement
                .query_map(
                    params![provider.id, kind, provider.filter_adult, MAX_CATEGORIES],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
                .map_err(db_error)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(db_error)?;
            catalogs.push(Catalog {
                provider: provider.clone(),
                kind,
                categories,
            });
        }
    }
    Ok(catalogs)
}

pub(crate) fn parse_catalog(id: &str) -> Option<(i64, &str)> {
    let (connection, kind) = id.rsplit_once(':')?;
    let provider = connection_provider(connection)?;
    matches!(kind, "movie" | "series").then_some((provider, kind))
}

pub(crate) async fn discover(
    app: App,
    lease: ResourceLease,
    provider: i64,
    q: crate::handlers_catalog::Discover,
) -> ApiResult {
    let auth::Principal::Account { profile_id, .. } = &lease.principal;
    let profile = profile_id.ok_or_else(auth::forbidden)?;
    let kind = q.kind.clone();
    let category = category_selection(&q)?;
    if q.is_search()
        || q.addon_id.is_some()
        || q.skip > 100_000
        || q.extras.as_deref().is_some_and(|extras| extras != "{}")
    {
        return Err("Unsupported IPTV catalog query".into());
    }
    let app = app.with_lease(lease.clone());
    let (providers, revision) = assigned(&app, &lease, profile, Capability::Discovery)?;
    let provider = providers
        .into_iter()
        .find(|candidate| candidate.id == provider && candidate.serves(&kind))
        .ok_or_else(auth::forbidden)?;
    let rows = {
        let db = app
            .db
            .lock()
            .map_err(|_| ApiError::from("Database unavailable"))?;
        let sql = format!(
            "SELECT {VOD_COLUMNS} FROM provider_vod v
            LEFT JOIN provider_vod_categories_v2 c ON c.provider_id=v.provider_id AND c.kind=v.kind AND c.id=v.category_id
            WHERE v.provider_id=?1 AND v.kind=?2 AND (?3 IS NULL OR v.category_id=?3)
            AND (?4=0 OR (v.is_adult=0 AND COALESCE(c.is_adult,0)=0))
            ORDER BY v.normalized,v.id LIMIT ?5 OFFSET ?6"
        );
        let rows = db
            .prepare(&sql)
            .map_err(db_error)?
            .query_map(
                params![
                    provider.id,
                    kind,
                    category,
                    provider.filter_adult,
                    PAGE_SIZE + 1,
                    q.skip
                ],
                vod_row,
            )
            .map_err(db_error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db_error)?;
        rows
    };
    let more = rows.len() > PAGE_SIZE;
    let rows = &rows[..rows.len().min(PAGE_SIZE)];
    let mut cards = cards(provider.id, &kind, rows)?;
    super::origins::stamp(&app, &mut cards, &format!("iptv:{}", provider.id))?;
    configuration::validate_revision(&app, profile, revision)?;
    Ok(axum::Json(
        serde_json::to_value(CatalogPage {
            next_cursor: more.then(|| (q.skip + rows.len()).to_string()),
            complete: !more,
            cards,
            failures: vec![],
        })
        .map_err(|_| ApiError::from("Catalog unavailable"))?,
    ))
}

fn category_selection(q: &crate::handlers_catalog::Discover) -> Result<Option<String>, ApiError> {
    let selections = q.selections()?;
    let selected = match selections.as_slice() {
        [] => None,
        [selection] if selection.id == "genre" && selection.values.len() == 1 => {
            Some(selection.values[0].clone())
        }
        _ => return Err("Unsupported IPTV catalog query".into()),
    };
    if selected.is_some() && q.genre.is_some() {
        return Err("Unsupported IPTV catalog query".into());
    }
    let category = selected.or_else(|| q.genre.clone());
    if category.as_ref().is_some_and(|id| id.is_empty() || id.len() > 256) {
        return Err("Unsupported IPTV catalog query".into());
    }
    Ok(category)
}

fn text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.trim().to_owned()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
    .filter(|text| !text.is_empty() && text.len() <= 16_384)
}

fn first_text(value: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| text(&value[*key]))
}

fn image(value: &Value) -> Option<String> {
    let url = match value {
        Value::Array(values) => values.iter().find_map(text),
        other => text(other),
    }?;
    (url.starts_with("https://") || url.starts_with("http://")).then_some(url)
}

fn list(value: &Value) -> Vec<String> {
    match value {
        Value::Array(values) => values.iter().filter_map(text).collect(),
        Value::String(raw) => raw
            .split([',', '/', '|'])
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .map(str::to_owned)
            .collect(),
        _ => vec![],
    }
}

fn rating(value: &Value) -> Option<f64> {
    text(value)
        .and_then(|raw| raw.parse::<f64>().ok())
        .filter(|rating| rating.is_finite() && *rating > 0.0 && *rating <= 10.0)
}

fn runtime_minutes(value: &Value) -> Option<u64> {
    if let Some(seconds) = text(&value["duration_secs"]).and_then(|s| s.parse::<u64>().ok()) {
        return (seconds >= 60).then_some(seconds / 60);
    }
    text(&value["episode_run_time"])
        .or_else(|| text(&value["duration"]).filter(|d| !d.contains(':')))
        .and_then(|raw| raw.split_whitespace().next()?.parse::<u64>().ok())
        .filter(|minutes| *minutes > 0)
}

pub(crate) fn list_details(entry: &Value) -> Value {
    let mut details = serde_json::Map::new();
    let mut put = |key: &str, value: Option<Value>| {
        if let Some(value) = value {
            details.insert(key.into(), value);
        }
    };
    put("plot", first_text(entry, &["plot", "description"]).map(Value::from));
    put("genre", text(&entry["genre"]).map(Value::from));
    put("cast", first_text(entry, &["cast", "actors"]).map(Value::from));
    put("director", text(&entry["director"]).map(Value::from));
    put("rating", rating(&entry["rating"]).map(Value::from));
    put("backdrop", image(&entry["backdrop_path"]).map(Value::from));
    put("runtime", runtime_minutes(entry).map(Value::from));
    put("added", text(&entry["added"]).map(Value::from));
    Value::Object(details)
}

fn meta(kind: &str, row: &VodRow, info: Option<&Value>) -> Value {
    let info = info.map(|info| &info["info"]).filter(|info| info.is_object());
    let pick = |keys: &[&str]| info.and_then(|info| first_text(info, keys));
    let details = &row.details;
    let genres = info
        .map(|info| list(&info["genre"]))
        .filter(|genres| !genres.is_empty())
        .unwrap_or_else(|| list(&details["genre"]));
    let cast = info
        .map(|info| list(info.get("cast").or_else(|| info.get("actors")).unwrap_or(&Value::Null)))
        .filter(|cast| !cast.is_empty())
        .unwrap_or_else(|| list(&details["cast"]));
    let year = row.year.or_else(|| {
        pick(&["releasedate", "releaseDate", "release_date"])
            .and_then(|date| date.get(..4)?.parse::<u32>().ok())
            .filter(|year| (1870..=2200).contains(year))
    });
    let mut meta = json!({
        "id": row.id,
        "type": kind,
        "name": row.name,
        "poster": row.poster.clone().filter(|p| p.starts_with("http")).or_else(|| info.and_then(|info| ["cover_big", "cover", "movie_image"].iter().find_map(|key| image(&info[*key])))),
        "background": info.and_then(|info| image(&info["backdrop_path"])).or_else(|| text(&details["backdrop"])),
        "description": pick(&["plot", "description"]).or_else(|| text(&details["plot"])),
        "genres": genres,
        "cast": cast,
    });
    if let Some(year) = year {
        meta["releaseInfo"] = json!(year.to_string());
    }
    if let Some(rating) = info.and_then(|info| rating(&info["rating"])).or_else(|| details["rating"].as_f64()) {
        meta["imdbRating"] = json!(rating);
    }
    if let Some(runtime) = info.and_then(runtime_minutes).or_else(|| details["runtime"].as_u64()) {
        meta["runtime"] = json!(format!("{runtime} min"));
    }
    if let Some(imdb) = imdb(row, info) {
        meta["imdb_id"] = json!(imdb);
    }
    if let Some(tmdb) = tmdb(row, info) {
        meta["tmdb_id"] = json!(tmdb);
    }
    meta
}

fn valid_imdb(value: &str) -> bool {
    value
        .strip_prefix("tt")
        .is_some_and(|digits| !digits.is_empty() && digits.len() <= 16 && digits.bytes().all(|b| b.is_ascii_digit()))
}

fn valid_tmdb(value: &str) -> bool {
    value.parse::<u64>().is_ok_and(|n| n > 0 && n.to_string() == value)
}

fn imdb(row: &VodRow, info: Option<&Value>) -> Option<String> {
    row.imdb_id
        .clone()
        .or_else(|| info.and_then(|info| first_text(info, &["imdb_id", "imdb"])))
        .filter(|id| valid_imdb(id))
}

fn tmdb(row: &VodRow, info: Option<&Value>) -> Option<String> {
    row.tmdb_id
        .clone()
        .or_else(|| info.and_then(|info| first_text(info, &["tmdb_id", "tmdb"])))
        .filter(|id| valid_tmdb(id))
}

fn external_ids(row: &VodRow) -> Vec<ExternalId> {
    let mut ids = Vec::new();
    if let Some(imdb) = imdb(row, None) {
        ids.push(ExternalId {
            namespace: "imdb".into(),
            value: imdb,
        });
    }
    if let Some(tmdb) = tmdb(row, None) {
        ids.push(ExternalId {
            namespace: "tmdb".into(),
            value: tmdb,
        });
    }
    ids
}

fn cards(provider: i64, kind: &str, rows: &[VodRow]) -> Result<Vec<Card>, ApiError> {
    let connection = format!("iptv:{provider}");
    let mut cards = Vec::new();
    for batch in rows.chunks(24) {
        let metas = batch.iter().map(|row| meta(kind, row, None)).collect::<Vec<_>>();
        let projected = viptv_engine::stremio::cards(&json!({"metas":metas}).to_string(), &connection)
            .map_err(|_| ApiError::from("Catalog unavailable"))?;
        for mut card in projected {
            if let Some(row) = batch.iter().find(|row| row.id == card.identity.id) {
                card.identity.ids = external_ids(row);
            }
            card.metadata_origin = Some(origin(provider));
            card.direct_play = true;
            cards.push(card);
        }
    }
    Ok(cards)
}

pub(crate) fn detail_parent(id: &str) -> Option<(i64, &str, &str, &str)> {
    let mut parts = id.splitn(5, ':');
    let (Some("iptv"), Some(provider), Some(kind), Some(stream)) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    let provider = provider.parse::<i64>().ok().filter(|id| *id > 0)?;
    let stream = stream.split(':').next()?;
    let valid_stream = !stream.is_empty()
        && stream.len() <= 64
        && stream.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    let parent = format!("iptv:{provider}:{kind}:{stream}");
    let parent = id.get(..parent.len()).filter(|prefix| *prefix == parent)?;
    let rest = &id[parent.len()..];
    let episode = rest.is_empty()
        || (kind == "series"
            && rest
                .strip_prefix(':')
                .and_then(|rest| rest.split_once(':'))
                .is_some_and(|(season, episode)| season.parse::<u32>().is_ok() && episode.parse::<u32>().is_ok()));
    (valid_stream && episode && matches!(kind, "movie" | "series")).then_some((provider, kind, stream, parent))
}

fn episodes(info: &Value, parent: &str) -> (Vec<Value>, Vec<(u32, u32, String)>) {
    let groups: Vec<(Option<u32>, &Vec<Value>)> = match &info["episodes"] {
        Value::Object(seasons) => seasons
            .iter()
            .filter_map(|(season, list)| Some((season.parse().ok(), list.as_array()?)))
            .collect(),
        Value::Array(seasons) => seasons
            .iter()
            .filter_map(|list| Some((None, list.as_array()?)))
            .collect(),
        _ => vec![],
    };
    let mut videos = Vec::new();
    let mut streams = Vec::new();
    for (season_key, list) in groups {
        for episode in list.iter().take(2000) {
            let number = |value: &Value| text(value).and_then(|raw| raw.parse::<u32>().ok());
            let Some(season) = number(&episode["season"]).or(season_key) else {
                continue;
            };
            let Some(number) = number(&episode["episode_num"]).or_else(|| number(&episode["episode"])) else {
                continue;
            };
            let Some(stream) = text(&episode["id"]).filter(|id| id.len() <= 64) else {
                continue;
            };
            let details = &episode["info"];
            let mut video = json!({
                "id": format!("{parent}:{season}:{number}"),
                "title": first_text(episode, &["title"]).or_else(|| first_text(details, &["name", "title"])).unwrap_or_else(|| format!("Episode {number}")),
                "season": season,
                "episode": number,
            });
            if let Some(still) = image(&details["movie_image"]).or_else(|| image(&details["cover_big"])) {
                video["thumbnail"] = json!(still);
            }
            if let Some(plot) = first_text(details, &["plot", "overview", "description"]) {
                video["overview"] = json!(plot);
            }
            if let Some(released) = first_text(details, &["releasedate", "release_date", "air_date"]) {
                video["released"] = json!(released);
            }
            if let Some(runtime) = runtime_minutes(details) {
                video["runtime"] = json!(format!("{runtime} min"));
            }
            streams.push((season, number, stream));
            videos.push(video);
        }
    }
    (videos, streams)
}

fn blank(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::String(text) => text.trim().is_empty(),
        Value::Array(values) => values.is_empty(),
        _ => false,
    }
}

pub(crate) fn enrich(meta: &mut Value, external: &Value) {
    for key in ["description", "poster", "background", "logo", "genres", "cast", "releaseInfo", "imdbRating", "runtime"] {
        if blank(&meta[key]) && !blank(&external[key]) {
            meta[key] = external[key].clone();
        }
    }
    let Some(sources) = external["videos"].as_array() else {
        return;
    };
    let Some(videos) = meta["videos"].as_array_mut() else {
        return;
    };
    for video in videos {
        let Some(source) = sources.iter().find(|source| {
            source["season"].as_u64() == video["season"].as_u64()
                && source["episode"].as_u64().or_else(|| source["number"].as_u64()) == video["episode"].as_u64()
        }) else {
            continue;
        };
        for (key, from) in [("thumbnail", "thumbnail"), ("overview", "overview"), ("overview", "description"), ("released", "released")] {
            if blank(&video[key]) && !blank(&source[from]) {
                video[key] = source[from].clone();
            }
        }
    }
}

async fn external_meta(
    app: &App,
    lease: &ResourceLease,
    profile: i64,
    kind: &str,
    meta: &Value,
) -> Option<Value> {
    let lookup = meta["imdb_id"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| meta["tmdb_id"].as_str().map(|id| format!("tmdb:{id}")))?;
    let (scoped, _) = configuration::apply(app.clone(), lease, profile, Capability::Metadata).ok()?;
    let (value, _, _) = tokio::time::timeout(ENRICH_BUDGET, scoped.addons.meta_with_failures(kind, &lookup, false))
        .await
        .ok()?
        .ok()?;
    let external = if value["meta"].is_object() { value["meta"].clone() } else { value };
    (external["type"].as_str().is_none_or(|actual| actual == kind)
        && provider_identity::same_title(&external, &lookup))
    .then_some(external)
}

fn load_vod_row(
    db: &Connection,
    provider_id: i64,
    kind: &str,
    parent: &str,
) -> Result<Option<VodRow>, ApiError> {
    let sql = format!(
        "SELECT {VOD_COLUMNS} FROM provider_vod v
        LEFT JOIN provider_vod_categories_v2 c ON c.provider_id=v.provider_id AND c.kind=v.kind AND c.id=v.category_id
        WHERE v.id=?1 AND v.provider_id=?2 AND v.kind=?3"
    );
    let mut row = db
        .query_row(&sql, params![parent, provider_id, kind], vod_row)
        .optional()
        .map_err(db_error)?;
    if let Some(row) = row.as_mut() {
        let matched: Option<String> = db
            .query_row(
                "SELECT metadata_id FROM provider_matches WHERE vod_id=?1 AND kind=?2",
                params![parent, kind],
                |r| r.get(0),
            )
            .optional()
            .map_err(db_error)?;
        match matched {
            Some(id) if valid_imdb(&id) => row.imdb_id = Some(id),
            Some(id) => {
                if let Some(tmdb) = id.strip_prefix("tmdb:").filter(|id| valid_tmdb(id)) {
                    row.tmdb_id = Some(tmdb.to_owned());
                }
            }
            None => {}
        }
    }
    Ok(row)
}

fn project_detail(
    provider_id: i64,
    kind: &str,
    parent: &str,
    document: &Value,
    episode_streams: &[(u32, u32, String)],
    offset: usize,
    limit: usize,
) -> Result<DetailSnapshot, ApiError> {
    let connection = format!("iptv:{provider_id}");
    let mut projected = viptv_engine::stremio::detail_page(
        &json!({"meta":document}).to_string(),
        &connection,
        kind,
        parent,
        offset,
        limit,
    )
    .map_err(|_| ApiError::from("Invalid episode metadata"))?;
    projected.item.metadata_origin = Some(origin(provider_id));
    projected.item.direct_play = true;
    for episode in &mut projected.episodes {
        episode.metadata_origin = Some(origin(provider_id));
        episode.direct_play = true;
        episode.parent_identity = Some(projected.item.identity.clone());
        if let Some(coordinates) = &episode.identity.episode {
            if let Some((_, _, stream)) = episode_streams
                .iter()
                .find(|(season, number, _)| {
                    Some(*season) == coordinates.season && *number == coordinates.episode
                })
            {
                episode.identity.ids.push(ExternalId {
                    namespace: EPISODE_STREAM_NAMESPACE.into(),
                    value: stream.clone(),
                });
            }
        }
    }
    Ok(projected)
}

pub(crate) async fn detail(
    app: App,
    lease: ResourceLease,
    profile: i64,
    kind: String,
    id: String,
    page: &super::catalog::DetailPage,
    enrich_external: bool,
) -> ApiResult {
    let (provider, id_kind, _, parent) = detail_parent(&id).ok_or("Invalid metadata request")?;
    if id_kind != kind {
        return Err("Metadata expectation does not match lookup".into());
    }
    let expected = super::origins::parse_card(page.card.as_deref())?;
    if expected
        .as_ref()
        .is_some_and(|card| card.identity.kind != kind || card.identity.id != parent)
    {
        return Err("Metadata expectation does not match lookup".into());
    }
    let requested = super::origins::parse_origin(page.metadata_origin.as_deref())?;
    if requested
        .as_ref()
        .zip(expected.as_ref().and_then(|card| card.metadata_origin.as_ref()))
        .is_some_and(|(a, b)| a != b)
    {
        return Err("Conflicting metadata origin".into());
    }
    let requested = requested.or_else(|| {
        expected
            .as_ref()
            .and_then(|card| card.metadata_origin.clone())
    });
    if requested.as_ref().is_some_and(|requested| *requested != origin(provider))
        || page.provider_id.as_deref().is_some_and(|selected| selected != "iptv")
        || page.addon_id.is_some()
    {
        return Err("Conflicting metadata origin".into());
    }
    let app = app.with_lease(lease.clone());
    let (search, revision) = assigned(&app, &lease, profile, Capability::Search)?;
    let (discovery, _) = assigned(&app, &lease, profile, Capability::Discovery)?;
    let sources = if !enrich_external {
        assigned(&app, &lease, profile, Capability::Sources)?.0
    } else {
        vec![]
    };
    let provider = search
        .into_iter()
        .chain(discovery)
        .chain(sources)
        .find(|candidate| candidate.id == provider && candidate.serves(&kind))
        .ok_or_else(auth::forbidden)?;
    let row = {
        let db = app
            .db
            .lock()
            .map_err(|_| ApiError::from("Database unavailable"))?;
        app.require_media(&db)?;
        load_vod_row(&db, provider.id, &kind, parent)?
    };
    let row = row
        .filter(|row| !(provider.filter_adult && row.is_adult))
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "This title is no longer available.".into()))?;
    let account = lease.principal.account_id().ok_or_else(auth::forbidden)?;
    let info = tokio::time::timeout(
        INFO_BUDGET,
        app.providers.for_account(account).title_info(provider.id, &kind, &row.stream_id),
    )
    .await
    .ok()
    .and_then(Result::ok);
    let mut document = meta(&kind, &row, info.as_ref());
    let mut episode_streams = Vec::new();
    if kind == "series" {
        let (videos, streams) = info.as_ref().map(|info| episodes(info, parent)).unwrap_or_default();
        document["videos"] = json!(videos);
        episode_streams = streams;
    }
    if enrich_external {
        if let Some(external) = external_meta(&app, &lease, profile, &kind, &document).await {
            enrich(&mut document, &external);
        }
    }
    let projected = project_detail(
        provider.id,
        &kind,
        parent,
        &document,
        &episode_streams,
        page.offset,
        page.limit.unwrap_or(24),
    )?;
    super::origins::check_expected_at(&app, expected.as_ref(), &projected.item)?;
    configuration::validate_revision(&app, profile, revision)?;
    let mut value = serde_json::to_value(DetailSnapshot {
        item: projected.item,
        recommendations: vec![],
        episodes: projected.episodes,
        next_cursor: projected.next_cursor,
        seasons: projected.seasons,
        failures: vec![],
    })
    .map_err(|_| ApiError::from("Title unavailable"))?;
    super::episode_progress::mark(&app, profile, &mut value);
    Ok(axum::Json(value))
}

pub(crate) async fn continuation_document(
    app: &App,
    lease: &ResourceLease,
    profile: i64,
    parent_id: &str,
    metadata_origin: Option<&MetadataOrigin>,
) -> Result<(Card, Vec<EpisodeAvailability>), ApiError> {
    let (provider_id, id_kind, _, parent) =
        detail_parent(parent_id).ok_or("Invalid metadata request")?;
    if id_kind != "series" || parent != parent_id {
        return Err("Invalid continuation parent".into());
    }
    if metadata_origin.is_some_and(|requested| *requested != origin(provider_id)) {
        return Err("Conflicting metadata origin".into());
    }
    let (search, revision) = assigned(app, lease, profile, Capability::Search)?;
    let (discovery, _) = assigned(app, lease, profile, Capability::Discovery)?;
    let (sources, _) = assigned(app, lease, profile, Capability::Sources)?;
    let provider = search
        .into_iter()
        .chain(discovery)
        .chain(sources)
        .find(|candidate| candidate.id == provider_id && candidate.serves("series"))
        .ok_or_else(auth::forbidden)?;
    let row = {
        let db = app
            .db
            .lock()
            .map_err(|_| ApiError::from("Database unavailable"))?;
        app.require_media(&db)?;
        load_vod_row(&db, provider.id, "series", parent)?
    };
    let row = row
        .filter(|row| !(provider.filter_adult && row.is_adult))
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "This title is no longer available.".into()))?;
    let account = lease.principal.account_id().ok_or_else(auth::forbidden)?;
    let info = tokio::time::timeout(
        INFO_BUDGET,
        app.providers
            .for_account(account)
            .title_info(provider.id, "series", &row.stream_id),
    )
    .await
    .map_err(|_| ApiError::from("Metadata unavailable"))?
    .map_err(|_| ApiError::from("Metadata unavailable"))?;
    let mut document = meta("series", &row, Some(&info));
    let (videos, episode_streams) = episodes(&info, parent);
    document["videos"] = json!(videos);
    let connection = format!("iptv:{}", provider.id);
    let mut detail = viptv_engine::stremio::detail_page(
        &json!({"meta":document}).to_string(),
        &connection,
        "series",
        parent,
        0,
        1,
    )
    .map_err(|_| ApiError::from("Parent metadata unavailable"))?;
    detail.item.metadata_origin = Some(origin(provider.id));
    detail.item.direct_play = true;
    let mut cards = viptv_engine::stremio::episode_cards(&document, &connection, &detail.item)
        .map_err(|_| ApiError::from("Episode metadata unavailable"))?;
    for card in &mut cards {
        card.metadata_origin = Some(origin(provider.id));
        card.direct_play = true;
        card.parent_identity = Some(detail.item.identity.clone());
        if let Some(coordinates) = &card.identity.episode {
            if let Some((_, _, stream)) = episode_streams.iter().find(|(season, number, _)| {
                Some(*season) == coordinates.season && *number == coordinates.episode
            }) {
                card.identity.ids.push(ExternalId {
                    namespace: EPISODE_STREAM_NAMESPACE.into(),
                    value: stream.clone(),
                });
            }
        }
    }
    configuration::validate_revision(app, profile, revision)?;
    let by_id = document["videos"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| Some((row["id"].as_str()?, row)))
        .collect::<HashMap<_, _>>();
    let entries = cards
        .into_iter()
        .filter_map(|mut card| {
            let row = by_id.get(card.identity.id.as_str())?;
            let released_at_millis = super::continuation::release_millis(&row["released"]);
            let released_at_date = super::continuation::release_date(&row["released"]);
            card.released_at_date = released_at_date.clone();
            Some(EpisodeAvailability {
                card,
                released_at_millis,
                released_at_date,
                aired: Some(true),
            })
        })
        .collect();
    Ok((detail.item, entries))
}

pub(crate) fn is_direct_stream_request(value: &Value) -> bool {
    if value["type"].as_str() == Some("live") {
        return false;
    }
    value["id"]
        .as_str()
        .is_some_and(|id| id.starts_with("iptv:"))
        || value["series_id"]
            .as_str()
            .is_some_and(|id| id.starts_with("iptv:"))
        || value["metadata_origin"]["provider_id"].as_str() == Some("iptv")
        || value["metadata_provider_id"].as_str() == Some("iptv")
}

fn parse_episode_suffix(id: &str, parent: &str) -> Option<(u32, u32)> {
    let rest = id.strip_prefix(parent)?.strip_prefix(':')?;
    let (season, episode) = rest.split_once(':')?;
    Some((season.parse().ok()?, episode.parse().ok()?))
}

fn parse_u32_field(value: &Value, key: &str) -> Result<Option<u32>, ApiError> {
    match value.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .map(Some)
            .ok_or_else(|| ApiError::from("Invalid episode selection")),
    }
}

pub(crate) async fn start_direct_streams(
    app: &App,
    v: Value,
    only_provider: Option<i64>,
    only_addons: bool,
) -> ApiResult {
    let kind = media_type(&v)?.to_owned();
    if !matches!(kind.as_str(), "movie" | "series") {
        return Err("Unsupported IPTV stream type".into());
    }
    let id = crate::text(&v, "id", 512)?.to_owned();
    let (provider_id, id_kind, _, parent) =
        detail_parent(&id).ok_or_else(|| ApiError::from("Invalid IPTV stream identifier"))?;
    let parent = parent.to_owned();
    if id_kind != kind {
        return Err("Conflicting metadata expectation".into());
    }
    if only_addons || only_provider.is_some_and(|selected| selected != provider_id) {
        return Err("Conflicting discovery scopes".into());
    }
    if v.get("metadata_provider_id")
        .is_some_and(|p| p.as_str() != Some("iptv"))
        || v.get("metadata_addon_id").is_some_and(|a| !a.is_null())
    {
        return Err("Conflicting metadata origin".into());
    }
    let episode_coords = if kind == "movie" {
        if id != parent {
            return Err("Invalid IPTV stream identifier".into());
        }
        None
    } else {
        if let Some(series_id) = v.get("series_id").filter(|s| !s.is_null()) {
            if series_id.as_str() != Some(parent.as_str()) {
                return Err("Conflicting metadata expectation".into());
            }
        }
        let suffix = parse_episode_suffix(&id, &parent);
        let req_season = parse_u32_field(&v, "season")?;
        let req_episode = parse_u32_field(&v, "episode")?;
        match (suffix, req_season, req_episode) {
            (Some((ss, se)), Some(rs), Some(re)) if ss != rs || se != re => {
                return Err("Conflicting metadata expectation".into());
            }
            (Some((ss, _)), Some(rs), None) if ss != rs => {
                return Err("Conflicting metadata expectation".into());
            }
            (Some((_, se)), None, Some(re)) if se != re => {
                return Err("Conflicting metadata expectation".into());
            }
            (Some((s, e)), _, _) => Some((s, e)),
            (None, Some(s), Some(e)) => Some((s, e)),
            _ => return Err("Series streams require season and episode".into()),
        }
    };
    let expected_origin = origin(provider_id);
    let expected_card = if let Some(raw_origin) = v.get("metadata_origin") {
        let requested: MetadataOrigin = serde_json::from_value(raw_origin.clone())
            .map_err(|_| ApiError::from("Invalid metadata origin"))?;
        requested
            .validate()
            .map_err(|_| ApiError::from("Invalid metadata origin"))?;
        if requested != expected_origin {
            return Err("Conflicting metadata origin".into());
        }
        let expected: Card = serde_json::from_value(v["card"].clone())
            .map_err(|_| ApiError::from("A scoped title selection is required"))?;
        expected
            .validate_library()
            .map_err(|_| ApiError::from("Invalid metadata expectation"))?;
        if expected.metadata_origin.as_ref() != Some(&expected_origin)
            || expected.identity.kind != kind
            || expected.identity.id != id
        {
            return Err("Conflicting metadata expectation".into());
        }
        if let Some((season, episode)) = episode_coords {
            let matches_episode = expected
                .identity
                .episode
                .as_ref()
                .is_some_and(|e| e.season == Some(season) && e.episode == episode)
                && expected
                    .parent_identity
                    .as_ref()
                    .is_none_or(|p| p.kind == "series" && p.id == parent);
            if !matches_episode {
                return Err("Conflicting metadata expectation".into());
            }
        }
        Some(expected)
    } else {
        None
    };

    let lease = app.request_lease();
    let auth::Principal::Account {
        profile_id: Some(profile),
        ..
    } = lease.principal
    else {
        return Err(auth::forbidden());
    };
    let (providers, revision) = assigned(app, &lease, profile, Capability::Sources)?;
    let provider = providers
        .into_iter()
        .find(|candidate| candidate.id == provider_id && candidate.serves(&kind))
        .ok_or_else(auth::forbidden)?;
    let producer = format!("iptv:{}", provider.id);
    let (row, config_hash) = {
        let db = app
            .db
            .lock()
            .map_err(|_| ApiError::from("Database unavailable"))?;
        app.require_media(&db)?;
        if kids::restricted(&db, &lease.principal)? {
            return Err(auth::forbidden());
        }
        let routing = crate::provider::egress::headers(&db, provider.id)
            .map_err(|_| ApiError(StatusCode::CONFLICT, "source_route_migration_required".into()))?;
        if !routing.is_empty() {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "source_route_migration_required".into(),
            ));
        }
        let config_hash = crate::sources::source_configuration(&db, &producer)?
            .ok_or_else(auth::forbidden)?;
        let row = load_vod_row(&db, provider.id, &kind, &parent)?;
        (row, config_hash)
    };
    let row = row
        .filter(|row| !(provider.filter_adult && row.is_adult))
        .ok_or_else(|| {
            ApiError(
                StatusCode::NOT_FOUND,
                "This title is no longer available.".into(),
            )
        })?;
    let expected_episode_stream = expected_card.as_ref().and_then(|card| {
        card.identity
            .ids
            .iter()
            .find(|id| id.namespace == EPISODE_STREAM_NAMESPACE)
            .map(|id| id.value.clone())
    });

    let (actual_card, raw_stream, canonical_id, exact_vod) = if kind == "movie" {
        let cached_info = app
            .providers
            .cached_title_info(provider.id, "movie", &row.stream_id);
        let document = meta("movie", &row, cached_info.as_ref());
        let projected = project_detail(provider.id, "movie", &parent, &document, &[], 0, 1)?;
        let actual_card = projected.item;
        if let Some(expected) = &expected_card {
            if !viptv_engine::origin::metadata_assertions_match(expected, &actual_card) {
                return Err("Conflicting metadata expectation".into());
            }
        }
        let raw_stream = app
            .providers
            .direct_movie_stream(provider.id, &parent)
            .await
            .map_err(map_direct_stream_error)?;
        let exact = app_state::ExactVod {
            title: parent.clone(),
            series: None,
            season: None,
            episode: None,
        };
        (actual_card, raw_stream, parent.clone(), exact)
    } else {
        let (season, episode) = episode_coords.expect("series episode coordinates");
        let info = tokio::time::timeout(
            INFO_BUDGET,
            app.providers
                .title_info(provider.id, "series", &row.stream_id),
        )
        .await
        .map_err(|_| ApiError::from("provider_timeout"))?
        .map_err(map_direct_stream_error)?;
        let mut document = meta("series", &row, Some(&info));
        let (videos, episode_streams) = episodes(&info, &parent);
        document["videos"] = json!(videos);
        let connection = format!("iptv:{}", provider.id);
        let mut detail = viptv_engine::stremio::detail_page(
            &json!({"meta":document}).to_string(),
            &connection,
            "series",
            &parent,
            0,
            1,
        )
        .map_err(|_| ApiError::from("Invalid episode metadata"))?;
        detail.item.metadata_origin = Some(origin(provider.id));
        detail.item.direct_play = true;
        let all_episodes =
            viptv_engine::stremio::episode_cards(&document, &connection, &detail.item)
                .map_err(|_| ApiError::from("Invalid episode metadata"))?;
        let mut actual_card = all_episodes
            .into_iter()
            .find(|card| {
                card.identity
                    .episode
                    .as_ref()
                    .is_some_and(|e| e.season == Some(season) && e.episode == episode)
            })
            .ok_or_else(|| {
                ApiError(
                    StatusCode::NOT_FOUND,
                    "This episode is no longer available.".into(),
                )
            })?;
        actual_card.metadata_origin = Some(origin(provider.id));
        actual_card.direct_play = true;
        actual_card.parent_identity = Some(detail.item.identity.clone());
        if let Some((_, _, stream)) = episode_streams
            .iter()
            .find(|(s, e, _)| *s == season && *e == episode)
        {
            actual_card.identity.ids.push(ExternalId {
                namespace: EPISODE_STREAM_NAMESPACE.into(),
                value: stream.clone(),
            });
        }
        if let Some(expected) = &expected_card {
            if !viptv_engine::origin::metadata_assertions_match(expected, &actual_card) {
                return Err("Conflicting metadata expectation".into());
            }
        }
        let raw_stream = app
            .providers
            .direct_series_episode_stream(
                provider.id,
                &parent,
                season,
                episode,
                expected_episode_stream,
                info,
            )
            .await
            .map_err(map_direct_stream_error)?;
        let canonical = format!("{parent}:{season}:{episode}");
        let exact = app_state::ExactVod {
            title: canonical.clone(),
            series: Some(parent.clone()),
            season: Some(season),
            episode: Some(episode),
        };
        (actual_card, raw_stream, canonical, exact)
    };

    let proof = super::origins::MetadataProof::capture(app, actual_card)?;
    app.prune();
    let (mut cards, reg_error) =
        app.register_with_configuration(&producer, vec![raw_stream], &kind, Some(config_hash));
    if let Some(error) = reg_error {
        return Err(map_direct_stream_error(error));
    }
    let source_card = cards.pop().ok_or_else(|| {
        ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many discovery jobs; retry later".into(),
        )
    })?;
    let stream_id = source_card["id"]
        .as_str()
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "This title is no longer available.".into()))?
        .to_owned();
    {
        let db = app
            .db
            .lock()
            .map_err(|_| ApiError::from("Database unavailable"))?;
        app.require_media(&db)?;
        if kids::restricted(&db, &lease.principal)? {
            return Err(auth::forbidden());
        }
        if crate::sources::source_configuration(&db, &producer)? != Some(config_hash) {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "source_configuration_changed".into(),
            ));
        }
        proof.validate(&db, &lease)?;
    }
    configuration::validate_revision(app, profile, revision)?;
    {
        let mut entries = app.streams.lock().unwrap();
        let entry = entries.get_mut(&stream_id).ok_or_else(|| {
            ApiError(
                StatusCode::NOT_FOUND,
                "This title is no longer available.".into(),
            )
        })?;
        entry.profile_revision = Some((profile, revision));
        entry.metadata_proof = Some(proof.clone());
        entry.exact_vod = Some(exact_vod.clone());
        entry.media_id = Some(canonical_id.clone());
    }
    let job = Arc::new(Job {
        metadata_proof: Some(proof),
        source_slots: std::sync::atomic::AtomicUsize::new(1),
        cancelled: std::sync::atomic::AtomicBool::new(false),
        configuration_revision: Some((profile, revision)),
        media_id: Some(canonical_id),
        exact_vod: Some(exact_vod),
        kind,
        created: Instant::now(),
        state: Mutex::new(JobState {
            events: vec![json!({"seq":1,"source":producer,"streams":[source_card.clone()]})],
            pending: 0,
        }),
        notify: Notify::new(),
    });
    let jid = Uuid::new_v4().to_string();
    {
        let mut jobs = app.jobs.lock().unwrap();
        if jobs.len() >= 256 {
            return Err(ApiError(
                StatusCode::TOO_MANY_REQUESTS,
                "Too many discovery jobs; retry later".into(),
            ));
        }
        jobs.insert(jid.clone(), job);
        app.own_resource("job", &jid);
    }
    Ok(axum::Json(json!({
        "id": jid,
        "streams": [source_card],
        "done": true,
        "direct_play": true
    })))
}

fn map_direct_stream_error(error: String) -> ApiError {
    if error == "direct_item_not_found" {
        return ApiError(
            StatusCode::NOT_FOUND,
            "This title is no longer available.".into(),
        );
    }
    if error == "Provider unavailable in this account"
        || error == "Provider not found or disabled"
        || error == "Provider not found or content scope disabled"
    {
        return auth::forbidden();
    }
    if let Some(code) = crate::service_errors::provider(&error) {
        return ApiError::from(code);
    }
    ApiError::from("provider_discovery_failed")
}
