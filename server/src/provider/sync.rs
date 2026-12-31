use super::*;

#[derive(Clone)]
enum SyncGuard {
    Account(refresh_v2::Guard),
}
impl SyncGuard {
    fn validate(&self, db: &Connection) -> Result<(), String> {
        match self {
            Self::Account(g) => g.validate(db),
        }
    }
}

fn category_map(categories: &[Value]) -> HashMap<String, (String, bool)> {
    categories
        .iter()
        .filter_map(|value| {
            let id = scalar(value.get("category_id")?)?;
            let name = text(value, "category_name").unwrap_or_else(|| id.clone());
            let adult = super::adult_filter::is_adult_flag(value)
                || super::adult_filter::is_adult_category(&name);
            Some((id, (name, adult)))
        })
        .collect()
}

fn category_for(
    categories: &HashMap<String, (String, bool)>,
    id: Option<&str>,
    fallback_name: Option<&str>,
) -> (Option<String>, bool) {
    let name = id
        .and_then(|id| categories.get(id))
        .map(|(name, _)| name.clone())
        .or_else(|| fallback_name.map(str::to_owned))
        .or_else(|| id.map(str::to_owned));
    let adult = id
        .and_then(|id| categories.get(id))
        .is_some_and(|(_, adult)| *adult)
        || fallback_name.is_some_and(super::adult_filter::is_adult_category);
    (name, adult)
}

fn category_adult(
    categories: &HashMap<String, (String, bool)>,
    id: Option<&str>,
    fallback_name: Option<&str>,
) -> bool {
    category_for(categories, id, fallback_name).1
}

fn candidate_from_entry(provider_id: i64, kind: &str, value: &Value) -> Option<Candidate> {
    let mut candidate = candidate_from_json(provider_id, kind, value)?;
    if candidate.year.is_none() {
        candidate.year = value.get("releasedate").and_then(valid_year);
    }
    Some(candidate)
}

fn live_entries(live: &[Value]) -> impl Iterator<Item = (usize, &Value, String, String)> {
    let mut seen = HashSet::new();
    live.iter().enumerate().filter_map(move |(index, value)| {
        let stream = stream_id(value, "stream_id")?;
        let name = text(value, "name")?;
        seen.insert(stream.clone())
            .then_some((index, value, stream, name))
    })
}

fn replay_category(name: &str) -> bool {
    name.split(|c: char| !c.is_alphanumeric())
        .any(|word| word.eq_ignore_ascii_case("replay") || word.eq_ignore_ascii_case("replays"))
}

fn guide_id(entry: &Value) -> Option<String> {
    let id = entry.get("epg_channel_id")?;
    if id.is_string() || id.as_u64().is_some_and(|number| number > 0) {
        scalar(id)
    } else {
        None
    }
}

fn archive_number(value: Option<&Value>, max_digits: usize) -> Result<u32, &'static str> {
    let value = value.ok_or("missing")?;
    if let Some(n) = value.as_i64() {
        return if n < 0 {
            Err("negative")
        } else {
            u32::try_from(n).map_err(|_| "malformed")
        };
    }
    let text = value.as_str().ok_or("malformed")?.trim();
    let digits = text.strip_prefix('-').unwrap_or(text);
    if digits.is_empty() || digits.len() > max_digits || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err("malformed");
    }
    if text.starts_with('-') {
        return Err("negative");
    }
    digits.parse().map_err(|_| "malformed")
}

fn archive_declaration(entry: &Value) -> (&'static str, Option<u32>) {
    let flag = archive_number(entry.get("tv_archive"), 1);
    let days = archive_number(entry.get("tv_archive_duration"), 10);
    let status = match (flag, days) {
        (Ok(1), Ok(0)) => "zero",
        (Ok(1), Ok(n)) => return ("declared", Some(n)),
        (Ok(0), Ok(1..)) => "conflict",
        (Ok(0), _) => "disabled",
        (Err(reason), _) | (Ok(1), Err(reason)) => reason,
        _ => "malformed",
    };
    (status, None)
}

fn archive_conflicts(live: &[Value]) -> HashSet<String> {
    let mut first = HashMap::<String, &Value>::new();
    let mut conflicts = HashSet::new();
    for row in live {
        let Some(stream) = stream_id(row, "stream_id") else { continue };
        let Some(prior) = first.get(&stream) else {
            first.insert(stream, row);
            continue;
        };
        if archive_declaration(prior) != archive_declaration(row)
            || guide_id(prior) != guide_id(row)
            || ["name", "direct_source", "is_adult", "category_id"]
                .iter()
                .any(|key| prior.get(*key) != row.get(*key))
        {
            conflicts.insert(stream);
        }
    }
    conflicts
}

fn incomplete_live_catalog(live: &[Value], categories: &HashMap<String, (String, bool)>) -> bool {
    const MAX_REPLAY_STREAMS: usize = 6;
    const MIN_OTHER_CATEGORIES: usize = 100;
    if categories.len() <= MIN_OTHER_CATEGORIES {
        return false;
    }
    let mut group = None;
    for (ordinal, (_, entry, ..)) in live_entries(live).enumerate() {
        if ordinal >= MAX_REPLAY_STREAMS
            || guide_id(entry).is_some_and(|id| !is_placeholder_str(&id))
        {
            return false;
        }
        let Some(id) = entry.get("category_id").and_then(scalar) else {
            return false;
        };
        if group.as_ref().is_some_and(|previous| previous != &id) {
            return false;
        }
        group = Some(id);
    }
    let Some(id) = group else { return false };
    // Unnamed categories use their ID as the display name.
    if !categories
        .get(&id)
        .is_some_and(|(name, _)| name != &id && replay_category(name))
    {
        return false;
    }
    let other_groups = categories.iter().filter(|(id, (name, _))| {
        *id != name && !is_placeholder_str(name) && !replay_category(name)
    });
    other_groups.take(MIN_OTHER_CATEGORIES).count() == MIN_OTHER_CATEGORIES
}

impl ProviderService {
    #[cfg(test)]
    pub async fn sync(&self, id: i64) -> Result<Value, String> {
        self.sync_with_guard(id, None).await
    }
    pub(super) async fn sync_account(
        &self,
        id: i64,
        guard: refresh_v2::Guard,
    ) -> Result<Value, String> {
        self.sync_with_guard(id, Some(SyncGuard::Account(guard)))
            .await
    }
    async fn sync_with_guard(&self, id: i64, guard: Option<SyncGuard>) -> Result<Value, String> {
        let access = guard.clone();
        let provider = self
            .blocking(move |s| {
                if let Some(guard) = access {
                    guard.validate(&*s.lock()?)?;
                }
                s.provider(id)
            })
            .await?;
        if provider.sealed.is_some() && !matches!(guard.as_ref(), Some(SyncGuard::Account(_))) {
            return Err("client_update_required".into());
        }
        if matches!(guard.as_ref(), Some(SyncGuard::Account(_))) {
            let credentials = credentials_v2::Credentials {
                url: provider.url.clone(),
                username: provider.username.clone(),
                password: provider.password.clone(),
            };
            let info = connections_v2::login(self, &credentials)
                .await
                .map_err(|error| match error {
                    crate::account_api::Error::Code(code) => code.to_owned(),
                    crate::account_api::Error::Auth(_) => "provider_refresh_cancelled".to_owned(),
                })?;
            self.blocking(move |s| {
                let db = s.lock()?;
                let current: bool = db
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM providers WHERE id=?1 AND enabled=1)",
                        [id],
                        |row| row.get(0),
                    )
                    .map_err(db_error)?;
                if current {
                    connections_v2::persist_account_info(&db, id, &info)
                        .map_err(|error| match error {
                            crate::account_api::Error::Code(code) => code.to_owned(),
                            crate::account_api::Error::Auth(_) => {
                                "provider_refresh_cancelled".to_owned()
                            }
                        })?;
                }
                Ok(())
            })
            .await?;
        }
        let scopes = self.blocking(move |s| s.scopes(id)).await?;
        let actions = [
            "get_live_categories",
            "get_live_streams",
            "get_vod_categories",
            "get_vod_streams",
            "get_series_categories",
            "get_series",
        ];
        let enabled = [
            scopes[0],
            scopes[0],
            scopes[1],
            scopes[1],
            scopes[2],
            scopes[2],
        ];
        let automated = guard.is_some();
        let fetch = |i: usize| {
            let provider = &provider;
            let access = guard.clone();
            async move {
                if !enabled[i] {
                    return Ok(Value::Null);
                }
                self.blocking(move |s| {
                    if let Some(guard) = access {
                        guard.validate(&*s.lock()?)?;
                    }
                    Ok(())
                })
                .await?;
                let value = self
                    .api_bounded(provider, actions[i], &[], MAX_RESPONSE)
                    .await?;
                if matches!(actions[i], "get_vod_categories" | "get_series_categories")
                    && !value.is_array()
                {
                    return Ok(Value::Array(Vec::new()));
                }
                array(&value)?;
                Ok::<_, String>(value)
            }
        };
        let index = if automated {
            [
                fetch(0).await?,
                fetch(1).await?,
                fetch(2).await?,
                fetch(3).await?,
                fetch(4).await?,
                fetch(5).await?,
            ]
        } else {
            let (a, b, c, d, e, f) = tokio::try_join!(
                fetch(0),
                fetch(1),
                fetch(2),
                fetch(3),
                fetch(4),
                fetch(5)
            )?;
            [a, b, c, d, e, f]
        };
        let snapshot = provider.clone();
        let counts = self
            .blocking(move |s| s.store_index_guarded(id, index, Some(&provider), guard.as_ref()))
            .await?;
        if scopes[0] {
            self.refresh_schedule_if_due(&snapshot);
            self.rematch_public_guide(Some(format!("provider:{id}")));
        }
        Ok(counts)
    }

    fn store_index_guarded(
        &self,
        id: i64,
        index: [Value; 6],
        expected: Option<&Provider>,
        guard: Option<&SyncGuard>,
    ) -> Result<Value, String> {
        let [live_categories, live, vod_categories, movies, series_categories, series] = index;
        let fetched = [!live.is_null(), !movies.is_null(), !series.is_null()];
        let empty = json!([]);
        let live_categories = array(if live_categories.is_null() {
            &empty
        } else {
            &live_categories
        })?;
        let live = array(if live.is_null() { &empty } else { &live })?;
        let vod_categories = array(if vod_categories.is_null() {
            &empty
        } else {
            &vod_categories
        })?;
        let movies = array(if movies.is_null() { &empty } else { &movies })?;
        let series_categories = array(if series_categories.is_null() {
            &empty
        } else {
            &series_categories
        })?;
        let series = array(if series.is_null() { &empty } else { &series })?;
        let live_category_map = category_map(live_categories);
        let incomplete_live = incomplete_live_catalog(live, &live_category_map);
        let archive_conflicts = archive_conflicts(live);
        let movie_category_map = category_map(vod_categories);
        let series_category_map = category_map(series_categories);
        let mut candidates = Vec::new();
        for (items, kind, categories) in [
            (movies, "movie", &movie_category_map),
            (series, "series", &series_category_map),
        ] {
            for value in items {
                let Some(candidate) = candidate_from_entry(id, kind, value) else {
                    continue;
                };
                let category_id = value.get("category_id").and_then(scalar);
                let category_adult = category_adult(
                    categories,
                    category_id.as_deref(),
                    value.get("category").and_then(Value::as_str),
                );
                let is_adult = super::adult_filter::is_adult_vod_item(
                    &candidate.name,
                    category_adult,
                    super::adult_filter::is_adult_flag(value),
                );
                let details = crate::engine_v3::iptv_catalog::list_details(value).to_string();
                candidates.push((candidate, category_id, is_adult, details));
            }
        }
        let mut db = self.lock()?;
        if let Some(expected) = expected {
            expected.ensure_current(&db)?;
        }
        if let Some(guard) = guard {
            guard.validate(&db)?;
        }
        let tx = db.transaction().map_err(db_error)?;
        let exists: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM providers WHERE id=?1 AND enabled=1)",
                [id],
                |r| r.get(0),
            )
            .map_err(db_error)?;
        if !exists {
            return Err("Provider was deleted or disabled during sync".into());
        }
        let scopes: [bool; 3] = tx
            .query_row(
                "SELECT enable_live,enable_movies,enable_series FROM providers WHERE id=?1",
                [id],
                |r| Ok([r.get(0)?, r.get(1)?, r.get(2)?]),
            )
            .map_err(db_error)?;
        let active = [
            fetched[0] && scopes[0],
            fetched[1] && scopes[1],
            fetched[2] && scopes[2],
        ];
        if active[0] && incomplete_live {
            return Err("provider_refresh_incomplete".into());
        }
        tx.execute("DELETE FROM provider_cache WHERE provider_id=?1 AND ((?2 AND cache_key LIKE 'get_short_epg:%') OR (?3 AND cache_key LIKE 'get_vod_info:%') OR (?4 AND cache_key LIKE 'get_series_info:%'))", params![id,active[0],active[1],active[2]]).map_err(db_error)?;
        let mut live_count = 0;
        if active[0] {
            tx.execute("DELETE FROM provider_live WHERE provider_id=?1", [id])
                .map_err(db_error)?;
            let mut stmt = tx.prepare(
                "INSERT INTO provider_live(id,provider_id,stream_id,name,logo,category,category_id,
                    epg_channel_id,ordinal,provider_number,number,is_adult,archive_status,archive_days)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14) ON CONFLICT(id) DO NOTHING",
            ).map_err(db_error)?;
            let provider_numbers: Vec<_> = live
                .iter()
                .map(|value| {
                    viptv_engine::live::provider_channel_number(
                        value.get("num").and_then(scalar).as_deref(),
                    )
                })
                .collect();
            let numbers = viptv_engine::live::channel_numbers(provider_numbers.iter().copied());
            let mut ordinal = 0i64;
            for (index, value, stream, name) in live_entries(live) {
                let category_id = value.get("category_id").and_then(scalar);
                let (category, category_adult) = category_for(
                    &live_category_map,
                    category_id.as_deref(),
                    value.get("category").and_then(Value::as_str),
                );
                let is_adult = super::adult_filter::is_adult_live_channel(
                    &name,
                    category_adult,
                    super::adult_filter::is_adult_flag(value),
                );
                let (archive_status, archive_days) = if archive_conflicts.contains(&stream) {
                    ("conflict", None)
                } else {
                    archive_declaration(value)
                };
                stmt.execute(params![
                    format!("iptv:{id}:{stream}"),
                    id,
                    stream,
                    name,
                    text(value, "stream_icon"),
                    category,
                    category_id,
                    guide_id(value),
                    ordinal,
                    provider_numbers[index],
                    numbers[index],
                    is_adult,
                    archive_status,
                    archive_days
                ])
                .map_err(db_error)?;
                ordinal += 1;
                live_count += 1;
            }
            catalog_v2::replace_categories(&tx, id, live_categories).map_err(db_error)?;
            tx.execute("INSERT INTO provider_live_generations(provider_id,generation) VALUES(?1,1) ON CONFLICT(provider_id) DO UPDATE SET generation=generation+1", [id]).map_err(db_error)?;
        }
        catalog_v2::replace_vod_categories(&tx, id, "movie", vod_categories).map_err(db_error)?;
        catalog_v2::replace_vod_categories(&tx, id, "series", series_categories).map_err(db_error)?;
        let mut current = HashSet::new();
        let mut vod_count = 0;
        let mut series_count = 0;
        {
            let mut stmt = tx.prepare("INSERT INTO provider_vod(id,provider_id,stream_id,kind,name,normalized,year,imdb_id,tmdb_id,extension,poster,category_id,is_adult,alternates,details)
                VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)
                ON CONFLICT(id) DO UPDATE SET name=excluded.name,normalized=excluded.normalized,
                year=excluded.year,imdb_id=excluded.imdb_id,tmdb_id=excluded.tmdb_id,
                extension=excluded.extension,poster=excluded.poster,category_id=excluded.category_id,is_adult=excluded.is_adult,alternates=excluded.alternates,details=excluded.details").map_err(db_error)?;
            for (c, category_id, is_adult, details) in &candidates {
                if !(if c.kind == "movie" {
                    active[1]
                } else {
                    active[2]
                }) {
                    continue;
                }
                current.insert(c.id.clone());
                stmt.execute(params![
                    c.id,
                    c.provider_id,
                    c.stream_id,
                    c.kind,
                    c.name,
                    c.normalized,
                    c.year,
                    c.imdb_id,
                    c.tmdb_id,
                    c.extension,
                    c.poster,
                    category_id,
                    is_adult,
                    serde_json::to_string(&c.alternate_normalized).unwrap_or_else(|_| "[]".into()),
                    details
                ])
                .map_err(db_error)?;
                if c.kind == "movie" {
                    vod_count += 1;
                } else {
                    series_count += 1;
                }
            }
        }
        let stale: Vec<String> = {
            let mut stmt = tx
                .prepare("SELECT id FROM provider_vod WHERE provider_id=?1 AND ((kind='movie' AND ?2) OR (kind='series' AND ?3))")
                .map_err(db_error)?;
            let ids = stmt
                .query_map(params![id, active[1], active[2]], |r| r.get::<_, String>(0))
                .map_err(db_error)?;
            ids.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(db_error)?
                .into_iter()
                .filter(|s| !current.contains(s))
                .collect()
        };
        for stale_id in stale {
            tx.execute("DELETE FROM provider_matches WHERE vod_id=?1", [&stale_id])
                .map_err(db_error)?;
            tx.execute("DELETE FROM provider_vod WHERE id=?1", [&stale_id])
                .map_err(db_error)?;
        }
        if let Some(guard) = guard {
            guard.validate(&tx)?;
        }
        let counts = json!({"provider_id":id,"live":if active[0] {live_count} else {0},"vod":if active[1] {vod_count} else {0},"series":if active[2] {series_count} else {0}});
        if let Some(SyncGuard::Account(guard)) = guard {
            guard.complete(&tx, &counts, active[0])?;
        }
        tx.commit().map_err(db_error)?;
        Ok(counts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service() -> ProviderService {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "PRAGMA foreign_keys=ON;
             CREATE TABLE auth_accounts(id INTEGER PRIMARY KEY,disabled INTEGER NOT NULL);",
        )
        .unwrap();
        crate::provider::init(&db).unwrap();
        db.execute(
            "INSERT INTO providers(id,name,url,username,password,enabled) VALUES(1,'Fixture','http://fixture.invalid','user','password',1)",
            [],
        )
        .unwrap();
        ProviderService::new(
            Arc::new(Mutex::new(db)),
            reqwest::Client::builder().no_proxy().build().unwrap(),
        )
    }

    fn live_index(rows: Value) -> [Value; 6] {
        [json!([]), rows, Value::Null, Value::Null, Value::Null, Value::Null]
    }

    fn declarations(service: &ProviderService, provider: i64) -> Vec<(String, String, Option<u32>)> {
        let db = service.lock().unwrap();
        let mut stmt = db.prepare(
            "SELECT stream_id,archive_status,archive_days FROM provider_live
             WHERE provider_id=?1 ORDER BY ordinal",
        ).unwrap();
        stmt.query_map([provider], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    #[test]
    fn archive_declarations_belong_to_the_exact_live_stream() {
        let service = service();
        let index = live_index(json!([
            {"stream_id":"0042","name":"East","epg_channel_id":"shared","tv_archive":" 1 ","tv_archive_duration":" 05 "},
            {"stream_id":42,"name":"West","epg_channel_id":"shared","tv_archive":1,"tv_archive_duration":2},
            {"stream_id":43,"name":"Live only","epg_channel_id":"shared","tv_archive":0,"tv_archive_duration":0}
        ]));
        let counts = service.store_index_guarded(1, index, None, None).unwrap();
        assert_eq!(counts, json!({"provider_id":1,"live":3,"vod":0,"series":0}));
        let other = service.add(json!({})).unwrap()["id"].as_i64().unwrap();
        let denied = live_index(json!([
            {"stream_id":42,"name":"West","epg_channel_id":"shared","tv_archive":0,"tv_archive_duration":0}
        ]));
        service.store_index_guarded(other, denied, None, None).unwrap();
        assert_eq!(declarations(&service, other), [("42".into(), "disabled".into(), None)]);
        assert_eq!(declarations(&service, 1), [
            ("0042".into(), "declared".into(), Some(5)),
            ("42".into(), "declared".into(), Some(2)),
            ("43".into(), "disabled".into(), None),
        ]);
    }

    #[test]
    fn invalid_archive_metadata_never_grants_days_or_drops_live_channels() {
        let service = service();
        let mut cases = vec![
            (json!({}), "missing"),
            (json!({"tv_archive":1}), "missing"),
            (json!({"tv_archive_duration":4}), "missing"),
            (json!({"tv_archive":" 0 "}), "disabled"),
            (json!({"tv_archive":0,"tv_archive_duration":2}), "conflict"),
            (json!({"tv_archive":1,"tv_archive_duration":"0"}), "zero"),
            (json!({"tv_archive":1,"tv_archive_duration":-1}), "negative"),
            (json!({"tv_archive":1,"tv_archive_duration":"-3"}), "negative"),
            (json!({"tv_archive":-1,"tv_archive_duration":2}), "negative"),
        ];
        for value in json!([null,true,false,1.0,2.5,"1.0","1e2","+2","1 day","",[],{},
            4294967296u64,"4294967296","99999999999999999999999"]).as_array().unwrap()
        {
            cases.push((json!({"tv_archive":1,"tv_archive_duration":value}), "malformed"));
            cases.push((json!({"tv_archive":value,"tv_archive_duration":1}), "malformed"));
        }
        for value in [json!("01"), json!(2)] {
            cases.push((json!({"tv_archive":value,"tv_archive_duration":1}), "malformed"));
        }
        let rows = cases.iter().enumerate().map(|(i, (fields, _))| {
            let mut row = fields.clone();
            row["stream_id"] = json!(i + 1);
            row["name"] = json!("News");
            row
        }).collect();
        let index = live_index(Value::Array(rows));
        let counts = service.store_index_guarded(1, index, None, None).unwrap();
        assert_eq!(counts["live"], cases.len());
        let stored = declarations(&service, 1);
        assert_eq!(stored.len(), cases.len());
        for ((fields, expected), (_, status, days)) in cases.iter().zip(stored) {
            assert_eq!((status.as_str(), days), (*expected, None), "{fields}");
        }
    }

    #[test]
    fn conflicting_archive_rows_never_override_the_first_live_channel() {
        let service = service();
        let index = live_index(json!([
            {"stream_id":1,"name":"One","tv_archive":1,"tv_archive_duration":2},
            {"stream_id":"1","name":"One","tv_archive":0,"tv_archive_duration":0},
            {"stream_id":1,"name":"One","tv_archive":1,"tv_archive_duration":2},
            {"stream_id":2,"name":"Two","tv_archive":1,"tv_archive_duration":2},
            {"stream_id":2,"name":"Two","tv_archive":"1","tv_archive_duration":" 2 "},
            {"stream_id":3,"name":"Three","tv_archive":1,"tv_archive_duration":2},
            {"stream_id":3,"name":"Three","tv_archive":1,"tv_archive_duration":5},
            {"stream_id":4,"name":"East","tv_archive":1,"tv_archive_duration":2},
            {"stream_id":4,"name":"West","tv_archive":1,"tv_archive_duration":2},
            {"stream_id":5,"name":"Five","epg_channel_id":"East","tv_archive":1,"tv_archive_duration":2},
            {"stream_id":5,"name":"Five","epg_channel_id":"West","tv_archive":1,"tv_archive_duration":2},
            {"stream_id":6,"tv_archive":0},
            {"stream_id":6,"name":"Six","tv_archive":1,"tv_archive_duration":2}
        ]));
        let counts = service.store_index_guarded(1, index, None, None).unwrap();
        assert_eq!(counts["live"], 6);
        assert_eq!(declarations(&service, 1), [
            ("1".into(), "conflict".into(), None),
            ("2".into(), "declared".into(), Some(2)),
            ("3".into(), "conflict".into(), None),
            ("4".into(), "conflict".into(), None),
            ("5".into(), "conflict".into(), None),
            ("6".into(), "conflict".into(), None),
        ]);
        let db = service.lock().unwrap();
        v2::init(&db).unwrap();
        db.execute_batch(
            "INSERT INTO auth_accounts VALUES(1,0);
             INSERT INTO provider_ownership VALUES(1,1);",
        ).unwrap();
        let page = catalog_v2::page(
            &db, 1, catalog_v2::Kind::Channels, Default::default(), None, 10,
        ).unwrap();
        assert_eq!(page.items[3]["name"], "East");
        assert_eq!(page.items[4]["epg_channel_id"], "East");
        assert!(!serde_json::to_string(&page).unwrap().contains("archive"));
    }

    fn replay_index() -> [Value; 6] {
        let mut categories = vec![json!({"category_id":"1","category_name":"Sports | REPLAYS"})];
        categories.extend((2..=300).map(|id| {
            json!({"category_id":id,"category_name":format!("Group {id}")})
        }));
        [
            Value::Array(categories),
            json!([
                {"stream_id":1,"name":"First","category_id":1,"epg_channel_id":"  "},
                {"stream_id":2,"name":"Second","category_id":"1","epg_channel_id":null},
                {"stream_id":3,"name":"Third","category_id":1},
                {"stream_id":"1","name":"Duplicate","category_id":2,"epg_channel_id":"ignored"},
                {"stream_id":"3","name":"Duplicate","category_id":2},
                {"stream_id":"invalid","name":"Malformed","category_id":3},
                {"stream_id":4,"category_id":4}
            ]),
            json!([]),
            json!([]),
            json!([]),
            json!([]),
        ]
    }

    #[test]
    fn incomplete_live_catalog_counts_only_usable_distinct_streams() {
        let service = service();
        assert_eq!(
            service.store_index_guarded(1, replay_index(), None, None),
            Err("provider_refresh_incomplete".into())
        );
        let mut placeholders = replay_index();
        placeholders[1][0]["epg_channel_id"] = json!(0);
        placeholders[1][1]["epg_channel_id"] = json!(" Null ");
        placeholders[1][2]["epg_channel_id"] = json!("n/a");
        assert_eq!(
            service.store_index_guarded(1, placeholders, None, None),
            Err("provider_refresh_incomplete".into())
        );
    }

    #[test]
    fn numeric_guide_ids_must_survive_import_to_count_as_guide_coverage() {
        let service = service();
        let mut index = replay_index();
        index[1][0]["epg_channel_id"] = json!(0);
        index[1][1]["epg_channel_id"] = json!(-1);
        index[1][2]["epg_channel_id"] = json!(42);
        let stored = || {
            let db = service.lock().unwrap();
            let mut stmt = db
                .prepare("SELECT epg_channel_id FROM provider_live ORDER BY ordinal")
                .unwrap();
            let ids = stmt
                .query_map([], |row| row.get::<_, Option<String>>(0))
                .unwrap();
            ids.collect::<rusqlite::Result<Vec<_>>>().unwrap()
        };
        service
            .store_index_guarded(1, index.clone(), None, None)
            .unwrap();
        assert_eq!(stored(), [None, None, Some("42".to_owned())]);
        index[1][2]["epg_channel_id"] = json!(0);
        assert_eq!(
            service.store_index_guarded(1, index.clone(), None, None),
            Err("provider_refresh_incomplete".into())
        );
        index[0][0]["category_name"] = json!("News");
        index[1][0]["epg_channel_id"] = json!(" 0 ");
        index[1][2]["epg_channel_id"] = json!("0042");
        service.store_index_guarded(1, index, None, None).unwrap();
        assert_eq!(
            stored(),
            [Some("0".to_owned()), None, Some("0042".to_owned())]
        );
    }

    #[test]
    fn small_subscriptions_and_intentional_channel_removals_still_sync() {
        let service = service();
        let store = |index| {
            let counts = service.store_index_guarded(1, index, None, None).unwrap();
            counts["live"].as_u64().unwrap()
        };
        let mut large = replay_index();
        large[1] = Value::Array((1..=300).map(|id| {
            json!({"stream_id":id,"name":format!("Channel {id}"),"category_id":id})
        }).collect());
        assert_eq!(store(large), 300);

        for name in ["Sports", "ReplayTV"] {
            let mut regular = replay_index();
            regular[0][0]["category_name"] = json!(name);
            assert_eq!(store(regular), 3);
        }
        let mut mixed = replay_index();
        mixed[1][0]["category_id"] = json!(2);
        assert_eq!(store(mixed), 3);
        let mut guided = replay_index();
        guided[1][1]["epg_channel_id"] = json!("Sports.us");
        assert_eq!(store(guided), 3);
        let mut bundle = replay_index();
        for id in 4..=7 {
            bundle[1].as_array_mut().unwrap().push(
                json!({"stream_id":id,"name":format!("Match {id}"),"category_id":1}),
            );
        }
        assert_eq!(store(bundle), 7);
        let mut empty = replay_index();
        empty[1] = json!([]);
        assert_eq!(store(empty), 0);
    }

    #[test]
    fn small_replay_subscriptions_ignore_duplicate_and_malformed_categories() {
        let service = service();
        let mut index = replay_index();
        index[0].as_array_mut().unwrap().truncate(1);
        let counts = service
            .store_index_guarded(1, index.clone(), None, None)
            .unwrap();
        assert_eq!(counts["live"], 3);
        let groups = index[0].as_array_mut().unwrap();
        for id in 2..=300 {
            groups.push(json!({"category_id":2,"category_name":"Duplicate"}));
            groups.push(json!({"category_id":id,"category_name":" "}));
            groups.push(json!({"category_id":id + 500,"category_name":"N/A"}));
            groups.push(json!({"category_id":id + 1000,"category_name":"Event Replays"}));
            groups.push(json!({"category_id":null,"category_name":"Missing ID"}));
        }
        let counts = service.store_index_guarded(1, index, None, None).unwrap();
        assert_eq!(counts["live"], 3);
    }

    #[test]
    fn disabled_live_scope_allows_movie_refresh() {
        let service = service();
        service.update(1, json!({"enable_live":false})).unwrap();
        let mut index = replay_index();
        index[3] = json!([{"stream_id":21,"name":"Film"}]);
        let counts = service.store_index_guarded(1, index, None, None).unwrap();
        assert_eq!(counts["live"], 0);
        assert_eq!(counts["vod"], 1);
    }

    #[test]
    fn malformed_entries_are_skipped_and_lowercase_releasedate_is_parsed() {
        let service = service();
        let index = [
            json!([{"category_id":"1","category_name":"News"}]),
            json!([
                {"stream_id":1,"name":"Good channel","category_id":"1"},
                {"stream_id":"bad","name":"Malformed id"},
                {"stream_id":2}
            ]),
            json!([{"category_id":"10","category_name":"Movies"}]),
            json!([
                {"stream_id":10,"name":"Released movie","releasedate":"2020-05-01","category_id":"10"}
            ]),
            json!([]),
            json!([{"series_id":11,"name":"Show","category_id":"missing"}]),
        ];
        let counts = service.store_index_guarded(1, index, None, None).unwrap();
        assert_eq!(counts["live"], 1);
        assert_eq!(counts["vod"], 1);
        assert_eq!(counts["series"], 1);
        let db = service.lock().unwrap();
        assert_eq!(
            db.query_row("SELECT count(*) FROM provider_live", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            db.query_row(
                "SELECT year FROM provider_vod WHERE id='iptv:1:movie:10'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            2020
        );
        assert_eq!(
            db.query_row(
                "SELECT category_id FROM provider_vod WHERE id='iptv:1:movie:10'",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            "10"
        );
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM provider_vod_categories_v2 WHERE provider_id=1 AND kind='movie'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            1
        );
    }
}
