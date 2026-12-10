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
            connections_v2::login(self, &credentials)
                .await
                .map_err(|error| match error {
                    crate::account_api::Error::Code(code) => code.to_owned(),
                    crate::account_api::Error::Auth(_) => "provider_refresh_cancelled".to_owned(),
                })?;
        }
        let scopes = self.blocking(move |s| s.scopes(id)).await?;
        let actions = [
            "get_live_categories",
            "get_live_streams",
            "get_vod_streams",
            "get_series",
        ];
        let enabled = [scopes[0], scopes[0], scopes[1], scopes[2]];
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
            ]
        } else {
            let (a, b, c, d) = tokio::try_join!(fetch(0), fetch(1), fetch(2), fetch(3))?;
            [a, b, c, d]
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
        index: [Value; 4],
        expected: Option<&Provider>,
        guard: Option<&SyncGuard>,
    ) -> Result<Value, String> {
        let [categories, live, movies, series] = index;
        let fetched = [!live.is_null(), !movies.is_null(), !series.is_null()];
        let empty = json!([]);
        let categories = array(if categories.is_null() {
            &empty
        } else {
            &categories
        })?;
        let live = array(if live.is_null() { &empty } else { &live })?;
        let movies = array(if movies.is_null() { &empty } else { &movies })?;
        let series = array(if series.is_null() { &empty } else { &series })?;
        let category_names: HashMap<String, String> = categories
            .iter()
            .filter_map(|v| Some((scalar(v.get("category_id")?)?, text(v, "category_name")?)))
            .collect();
        let mut candidates = Vec::new();
        for (items, kind) in [(movies, "movie"), (series, "series")] {
            for value in items {
                if let Some(candidate) = candidate_from_json(id, kind, value) {
                    candidates.push(candidate);
                }
            }
        }
        if candidates.len() != movies.len() + series.len()
            || live
                .iter()
                .any(|v| stream_id(v, "stream_id").is_none() || text(v, "name").is_none())
        {
            return Err("Provider index contains invalid entries".into());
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
        tx.execute("DELETE FROM provider_cache WHERE provider_id=?1 AND ((?2 AND cache_key LIKE 'get_short_epg:%') OR (?3 AND cache_key LIKE 'get_vod_info:%') OR (?4 AND cache_key LIKE 'get_series_info:%'))", params![id,active[0],active[1],active[2]]).map_err(db_error)?;
        if active[0] {
            tx.execute("DELETE FROM provider_live WHERE provider_id=?1", [id])
                .map_err(db_error)?;
            let mut stmt = tx.prepare("INSERT INTO provider_live(id,provider_id,stream_id,name,logo,category,category_id,epg_channel_id,ordinal,provider_number,number) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)").map_err(db_error)?;
            let provider_numbers: Vec<_> = live
                .iter()
                .map(|value| {
                    viptv_engine::live::provider_channel_number(
                        value.get("num").and_then(scalar).as_deref(),
                    )
                })
                .collect();
            let numbers = viptv_engine::live::channel_numbers(provider_numbers.iter().copied());
            for (ordinal, value) in live.iter().enumerate() {
                let stream = stream_id(value, "stream_id").ok_or("Invalid live stream ID")?;
                let category_id = value.get("category_id").and_then(scalar);
                let category = category_id
                    .as_ref()
                    .and_then(|c| category_names.get(c))
                    .cloned()
                    .or_else(|| category_id.clone());
                stmt.execute(params![
                    format!("iptv:{id}:{stream}"),
                    id,
                    stream,
                    text(value, "name"),
                    text(value, "stream_icon"),
                    category,
                    category_id,
                    text(value, "epg_channel_id"),
                    ordinal as i64,
                    provider_numbers[ordinal],
                    numbers[ordinal]
                ])
                .map_err(db_error)?;
            }
            catalog_v2::replace_categories(&tx, id, categories).map_err(db_error)?;
            tx.execute("INSERT INTO provider_live_generations(provider_id,generation) VALUES(?1,1) ON CONFLICT(provider_id) DO UPDATE SET generation=generation+1", [id]).map_err(db_error)?;
        }
        let mut current = HashSet::new();
        {
            let mut stmt = tx.prepare("INSERT INTO provider_vod(id,provider_id,stream_id,kind,name,normalized,year,imdb_id,tmdb_id,extension,poster,alternates)
                VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)
                ON CONFLICT(id) DO UPDATE SET name=excluded.name,normalized=excluded.normalized,
                year=excluded.year,imdb_id=excluded.imdb_id,tmdb_id=excluded.tmdb_id,
                extension=excluded.extension,poster=excluded.poster,alternates=excluded.alternates").map_err(db_error)?;
            for c in &candidates {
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
                    serde_json::to_string(&c.alternate_normalized).unwrap_or_else(|_| "[]".into())
                ])
                .map_err(db_error)?;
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
        let counts = json!({"provider_id":id,"live":if active[0] {live.len()} else {0},"vod":if active[1] {movies.len()} else {0},"series":if active[2] {series.len()} else {0}});
        if let Some(SyncGuard::Account(guard)) = guard {
            guard.complete(&tx, &counts)?;
        }
        tx.commit().map_err(db_error)?;
        Ok(counts)
    }
}
