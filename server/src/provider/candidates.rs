use super::*;
pub(super) use viptv_provider::candidate::*;

fn candidate_row(
    r: &rusqlite::Row<'_>,
    override_id: Option<String>,
) -> rusqlite::Result<Candidate> {
    let stored_alternates: Vec<String> = r
        .get::<_, Option<String>>(11)?
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    Ok(Candidate {
        id: r.get(0)?,
        provider_id: r.get(1)?,
        stream_id: r.get(2)?,
        kind: r.get(3)?,
        name: r.get(4)?,
        normalized: r.get(5)?,
        year: r.get(6)?,
        imdb_id: r.get(7)?,
        tmdb_id: r.get(8)?,
        extension: r.get(9)?,
        poster: r.get(10)?,
        override_id,
        alternate_normalized: stored_alternates,
        languages: Vec::new(),
        subtitled: false,
        quality_height: None,
        hdr: false,
    })
}

impl ProviderService {
    pub(super) fn candidates(&self, kind: Option<&str>) -> Result<Vec<Candidate>, String> {
        self.candidates_filtered(kind, None)
    }

    pub(super) fn candidates_filtered(
        &self,
        kind: Option<&str>,
        request: Option<&MatchRequest>,
    ) -> Result<Vec<Candidate>, String> {
        let db = self.lock()?;
        let ids = request.map(|r| json!(r.ids).to_string());
        let title = request.and_then(|r| r.normalized.as_deref());
        let year = request.and_then(|r| r.year);
        let owner = self.ownership_predicate();
        let mut stmt = db.prepare(&format!("SELECT v.id,v.provider_id,v.stream_id,v.kind,v.name,v.normalized,v.year,v.imdb_id,v.tmdb_id,v.extension,v.poster,v.alternates,m.metadata_id
            FROM provider_vod v JOIN providers p ON p.id=v.provider_id
            LEFT JOIN provider_matches m ON m.vod_id=v.id AND m.kind=v.kind
            WHERE p.enabled=1 AND (p.filter_adult=0 OR v.is_adult=0) AND ((v.kind='movie' AND p.enable_movies=1) OR (v.kind='series' AND p.enable_series=1)) AND (?1 IS NULL OR v.kind=?1) AND (?2 IS NULL OR v.id IN (
                SELECT id FROM provider_vod WHERE imdb_id IN (SELECT value FROM json_each(?2))
                UNION SELECT id FROM provider_vod WHERE tmdb_id IN (SELECT value FROM json_each(?2))
                UNION SELECT vod_id FROM provider_matches WHERE metadata_id IN (SELECT value FROM json_each(?2))
                UNION SELECT id FROM provider_vod WHERE kind=?1 AND normalized=?3 AND year BETWEEN ?4-1 AND ?4+1
                UNION SELECT id FROM provider_vod WHERE kind=?1 AND ?3 IS NOT NULL AND alternates LIKE '%\"' || ?3 || '\"%'
            )) {owner} ORDER BY v.provider_id,v.id")).map_err(db_error)?;
        let rows = stmt
            .query_map(params![kind, ids, title, year], |r| {
                candidate_row(r, r.get(12)?)
            })
            .map_err(db_error)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db_error)
    }

    pub(super) fn sparse_candidates(
        &self,
        kind: &str,
        request: &MatchRequest,
        only_provider: Option<i64>,
    ) -> Result<Vec<Candidate>, String> {
        let Some(title) = request.normalized.as_deref() else {
            return Ok(Vec::new());
        };
        let db = self.lock()?;
        let owner = self.ownership_predicate();
        let mut stmt = db.prepare(&format!("SELECT v.id,v.provider_id,v.stream_id,v.kind,v.name,v.normalized,v.year,v.imdb_id,v.tmdb_id,v.extension,v.poster,v.alternates
            FROM provider_vod v JOIN providers p ON p.id=v.provider_id
            WHERE v.kind=?1 AND (v.normalized=?2 OR alternates LIKE '%\"' || ?2 || '\"%') AND p.enabled=1 AND (p.filter_adult=0 OR v.is_adult=0) AND ((v.kind='movie' AND p.enable_movies=1) OR (v.kind='series' AND p.enable_series=1))
            AND (v.year IS NULL OR (?3 IS NULL AND (v.imdb_id IS NULL OR v.tmdb_id IS NULL)))
            AND NOT EXISTS(SELECT 1 FROM provider_matches m WHERE m.vod_id=v.id)
            AND (?5 IS NULL OR v.provider_id=?5)
            {owner} ORDER BY v.provider_id,v.id LIMIT ?4")).map_err(db_error)?;
        let rows = stmt
            .query_map(
                params![
                    kind,
                    title,
                    request.year,
                    MAX_LAZY_DETAILS as i64,
                    only_provider
                ],
                |r| candidate_row(r, None),
            )
            .map_err(db_error)?;
        Ok(rows
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db_error)?
            .into_iter()
            .filter(|c| !evidence_conflicts(c, request))
            .collect())
    }

    pub(crate) async fn title_info(
        &self,
        provider_id: i64,
        kind: &str,
        stream_id: &str,
    ) -> Result<Value, String> {
        let action = match kind {
            "movie" => "get_vod_info",
            "series" => "get_series_info",
            _ => return Err("Unsupported provider title kind".into()),
        };
        let owned_kind = kind.to_owned();
        let provider = self
            .blocking(move |s| s.provider_for_kind(provider_id, &owned_kind))
            .await?;
        self.cached_api(&provider, action, stream_id).await
    }

    pub(crate) fn cached_title_info(
        &self,
        provider_id: i64,
        kind: &str,
        stream_id: &str,
    ) -> Option<Value> {
        let action = match kind {
            "movie" => "get_vod_info",
            "series" => "get_series_info",
            _ => return None,
        };
        let db = self.lock().ok()?;
        self.require_owner(&db, provider_id).ok()?;
        let raw: String = db
            .query_row(
                "SELECT payload FROM provider_cache WHERE provider_id=?1 AND cache_key=?2 AND expires_at>?3",
                params![provider_id, format!("{action}:{stream_id}"), crate::util::now()],
                |r| r.get(0),
            )
            .optional()
            .ok()??;
        serde_json::from_str(&raw).ok()
    }

    pub(crate) async fn direct_movie_stream(
        &self,
        provider_id: i64,
        vod_id: &str,
    ) -> Result<Value, String> {
        let vod_id = vod_id.to_owned();
        self.blocking(move |s| {
            let provider = s.provider_for_kind(provider_id, "movie")?;
            let candidate = s.direct_candidate(provider_id, "movie", &vod_id)?;
            movie_stream(&provider, &candidate, format!("iptv:{provider_id}"))
        })
        .await
    }

    pub(crate) async fn direct_series_episode_stream(
        &self,
        provider_id: i64,
        vod_id: &str,
        season: u32,
        episode: u32,
        expected_episode_id: Option<String>,
        info: Value,
    ) -> Result<Value, String> {
        let vod_id = vod_id.to_owned();
        self.blocking(move |s| {
            let provider = s.provider_for_kind(provider_id, "series")?;
            let candidate = s.direct_candidate(provider_id, "series", &vod_id)?;
            let (row, id) =
                find_exact_episode(&info, season, episode, expected_episode_id.as_deref())
                    .ok_or_else(|| "direct_item_not_found".to_string())?;
            let ext = episode_extension(row.get("container_extension"));
            let facts = episode_facts(row, &candidate_facts(&candidate));
            let label = format!("{} · {} S{:02}E{:02}", provider.name, candidate.name, season, episode);
            let source = format!("iptv:{}", provider.id);
            Ok(stream_json(
                media_url(
                    &provider.url,
                    &provider.username,
                    &provider.password,
                    "series",
                    &id,
                    &ext,
                )?,
                &label,
                &facts,
                &provider.name,
                &source,
            ))
        })
        .await
    }

    fn direct_candidate(
        &self,
        provider_id: i64,
        kind: &str,
        vod_id: &str,
    ) -> Result<Candidate, String> {
        let db = self.lock()?;
        self.require_owner(&db, provider_id)?;
        let row = db
            .query_row(
                "SELECT v.id,v.provider_id,v.stream_id,v.kind,v.name,v.normalized,v.year,v.imdb_id,v.tmdb_id,v.extension,v.poster,v.alternates,
                        (v.is_adult=1 OR COALESCE(c.is_adult,0)=1),p.filter_adult
                 FROM provider_vod v
                 JOIN providers p ON p.id=v.provider_id
                 LEFT JOIN provider_vod_categories_v2 c ON c.provider_id=v.provider_id AND c.kind=v.kind AND c.id=v.category_id
                 WHERE v.id=?1 AND v.provider_id=?2 AND v.kind=?3 AND p.enabled=1
                 AND ((v.kind='movie' AND p.enable_movies=1) OR (v.kind='series' AND p.enable_series=1))",
                params![vod_id, provider_id, kind],
                |r| Ok((candidate_row(r, None)?, r.get::<_, bool>(12)?, r.get::<_, bool>(13)?)),
            )
            .optional()
            .map_err(db_error)?;
        let Some((candidate, is_adult, filter_adult)) = row else {
            return Err("direct_item_not_found".into());
        };
        if filter_adult && is_adult {
            return Err("direct_item_not_found".into());
        }
        Ok(candidate)
    }

    pub(super) async fn enrich_candidate(&self, c: Candidate) -> Result<Option<Candidate>, String> {
        let provider_id = c.provider_id;
        let kind = c.kind.clone();
        let provider = self
            .blocking(move |s| s.provider_for_kind(provider_id, &kind))
            .await?;
        let action = if c.kind == "movie" {
            "get_vod_info"
        } else {
            "get_series_info"
        };
        let details = self.cached_api(&provider, action, &c.stream_id).await?;
        let Some(enriched) = validated_details(&c, &details) else {
            return Ok(None);
        };
        self.blocking(move |s| {
            let db = s.lock()?;
            s.require_owner(&db, provider_id)?;
            let changed = db
                .execute(
                    "UPDATE provider_vod SET year=?1,imdb_id=?2,tmdb_id=?3
                WHERE id=?4 AND normalized=?5 AND year IS ?6 AND imdb_id IS ?7 AND tmdb_id IS ?8
                AND EXISTS(SELECT 1 FROM providers p WHERE p.id=provider_id AND p.enabled=1 AND ((provider_vod.kind='movie' AND p.enable_movies=1) OR (provider_vod.kind='series' AND p.enable_series=1)))
                AND NOT EXISTS(SELECT 1 FROM provider_matches m WHERE m.vod_id=provider_vod.id)",
                    params![
                        enriched.year,
                        enriched.imdb_id,
                        enriched.tmdb_id,
                        c.id,
                        c.normalized,
                        c.year,
                        c.imdb_id,
                        c.tmdb_id
                    ],
                )
                .map_err(db_error)?;
            Ok((changed == 1).then_some(enriched))
        })
        .await
    }

    pub fn matches(&self) -> Result<Value, String> {
        Ok(Value::Array(self.candidates(None)?.into_iter()
            .filter(|c| c.override_id.is_none() && c.imdb_id.is_none() && c.tmdb_id.is_none())
            .map(|c| json!({"vod_id":c.id,"provider_id":c.provider_id,"type":c.kind,"name":c.name,"year":c.year,"poster":c.poster})).collect()))
    }

    pub fn override_match(&self, value: Value) -> Result<(), String> {
        let vod_id = required_string(&value, "vod_id", 256)?;
        let metadata_id = required_string(&value, "metadata_id", 256)?;
        if metadata_id.chars().any(char::is_whitespace) {
            return Err("Invalid metadata ID".into());
        }
        let kind = required_string(&value, "type", 16)?;
        if kind != "movie" && kind != "series" {
            return Err("Match type must be movie or series".into());
        }
        let db = self.lock()?;
        let valid: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM provider_vod WHERE id=?1 AND kind=?2)",
                params![vod_id, kind],
                |r| r.get(0),
            )
            .map_err(db_error)?;
        if !valid {
            return Err("Stream candidate not found for this type".into());
        }
        db.execute(
            "INSERT INTO provider_matches(vod_id,metadata_id,kind) VALUES(?1,?2,?3)
            ON CONFLICT(vod_id) DO UPDATE SET metadata_id=excluded.metadata_id,kind=excluded.kind",
            params![vod_id, canonical_id(&metadata_id), kind],
        )
        .map_err(db_error)?;
        Ok(())
    }

    #[cfg(test)]
    pub(super) async fn resolve_candidate(
        &self,
        c: Candidate,
        season: i64,
        episode: i64,
    ) -> Result<Vec<Value>, String> {
        let target = EpisodeTarget {
            season,
            episode,
            ..Default::default()
        };
        self.resolve_candidate_target(c, target).await
    }

    pub(super) async fn resolve_candidate_target(
        &self,
        c: Candidate,
        target: EpisodeTarget,
    ) -> Result<Vec<Value>, String> {
        let provider_id = c.provider_id;
        let kind = c.kind.clone();
        let provider = self
            .blocking(move |s| s.provider_for_kind(provider_id, &kind))
            .await?;
        let source = format!("iptv:{}", provider.id);
        if c.kind == "movie" {
            return Ok(vec![movie_stream(&provider, &c, source)?]);
        }
        let info = self
            .cached_api(&provider, "get_series_info", &c.stream_id)
            .await?;
        let mut streams = Vec::new();
        let mut seen = HashSet::new();
        let base_facts = candidate_facts(&c);
        for resolved in resolve_episodes(&info, &target).into_iter().take(100) {
            let Some(id) = stream_id(resolved.row, "id") else {
                continue;
            };
            if !seen.insert(id.clone()) {
                continue;
            }
            let ext = episode_extension(resolved.row.get("container_extension"));
            let facts = episode_facts(resolved.row, &base_facts);
            let label = format!(
                "{} · {} S{:02}E{:02}",
                provider.name, c.name, target.season, target.episode
            );
            let stream = stream_json(
                media_url(
                    &provider.url,
                    &provider.username,
                    &provider.password,
                    "series",
                    &id,
                    &ext,
                )?,
                &label,
                &facts,
                &provider.name,
                &source,
            );
            streams.push(stream);
        }
        Ok(streams)
    }
}

fn find_exact_episode<'a>(
    info: &'a Value,
    target_season: u32,
    target_episode: u32,
    expected_id: Option<&str>,
) -> Option<(&'a Value, String)> {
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
    for (season_key, list) in groups {
        for row in list.iter().take(2000) {
            let number = |value: &Value| scalar(value).and_then(|raw| raw.parse::<u32>().ok());
            let Some(season) = number(&row["season"]).or(season_key) else {
                continue;
            };
            let Some(episode) = number(&row["episode_num"]).or_else(|| number(&row["episode"])) else {
                continue;
            };
            if season != target_season || episode != target_episode {
                continue;
            }
            let Some(id) = stream_id(row, "id") else {
                continue;
            };
            if expected_id.is_some_and(|expected| expected != id) {
                continue;
            }
            return Some((row, id));
        }
    }
    None
}

fn movie_stream(provider: &Provider, c: &Candidate, source: String) -> Result<Value, String> {
    let facts = candidate_facts(c);
    let label = format!("{} · {}", provider.name, c.name);
    Ok(stream_json(
        media_url(
            &provider.url,
            &provider.username,
            &provider.password,
            "movie",
            &c.stream_id,
            &c.extension,
        )?,
        &label,
        &facts,
        &provider.name,
        &source,
    ))
}

fn quality_label(height: Option<u32>) -> Option<String> {
    height.map(|height| {
        if height >= 2160 {
            "4K".to_string()
        } else {
            format!("{height}p")
        }
    })
}

fn stream_json(
    url: String,
    label: &str,
    facts: &EpisodeFacts,
    provider_name: &str,
    source: &str,
) -> Value {
    let quality = quality_label(facts.quality_height);
    let detail = [
        quality.clone(),
        facts.video_codec.clone(),
        facts.audio_codec.clone(),
        (!facts.audio_languages.is_empty()).then(|| facts.audio_languages.join(", ")),
        Some(facts.container.clone().unwrap_or_default()).filter(|value| !value.is_empty()),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ");
    let mut presentation = json!({"provider_name":provider_name});
    if let Some(quality) = &quality {
        presentation["quality"] = json!(quality);
    }
    if let Some(codec) = &facts.video_codec {
        presentation["video_codec"] = json!(codec);
    }
    if let Some(codec) = &facts.audio_codec {
        presentation["audio_codecs"] = json!([codec]);
    }
    if let Some(container) = &facts.container {
        presentation["container"] = json!(container);
    }
    let mut stream = json!({
        "url": url,
        "name": label,
        "title": detail,
        "source": source,
        "presentation": presentation,
    });
    if let Some(height) = facts.quality_height {
        stream["quality_height"] = json!(height);
    }
    if !facts.audio_languages.is_empty() {
        stream["audio_languages"] = json!(facts.audio_languages);
    }
    if facts.subtitled {
        stream["subbed"] = json!(true);
    }
    stream
}
