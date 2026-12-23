use crate::*;
use chrono::{DateTime, NaiveDate};
use serde::Serialize;
use viptv_engine::presentation::Card;

const MAX_WINDOW_DAYS: i64 = 45;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CalendarQuery {
    #[serde(rename = "type")]
    kind: Option<String>,
    month: Option<String>,
    start: Option<String>,
    end: Option<String>,
    from: Option<String>,
    to: Option<String>,
    #[serde(default)]
    skip: usize,
    limit: Option<usize>,
}

#[derive(Clone, Serialize)]
pub(crate) struct Entry {
    id: String,
    card: Card,
    date: String,
    episode_title: Option<String>,
    season: Option<u32>,
    episode: Option<u32>,
    source: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    episode_card: Option<Card>,
    item_id: String,
    media_type: String,
    title: String,
    poster: Option<String>,
    video_id: Option<String>,
    released: String,
    watched: bool,
    #[serde(skip)]
    keys: Vec<String>,
}

fn parse_month(raw: &str) -> Result<(NaiveDate, NaiveDate), ApiError> {
    if raw.len() != 7 || raw.as_bytes()[4] != b'-' {
        return Err("Invalid calendar date".into());
    }
    let year: i32 = raw[..4]
        .parse()
        .map_err(|_| ApiError::from("Invalid calendar date"))?;
    let month: u32 = raw[5..]
        .parse()
        .map_err(|_| ApiError::from("Invalid calendar date"))?;
    let start = NaiveDate::from_ymd_opt(year, month, 1)
        .ok_or_else(|| ApiError::from("Invalid calendar date"))?;
    let (next_year, next_month) = if month == 12 {
        (year.checked_add(1).ok_or("Invalid calendar date")?, 1)
    } else {
        (year, month + 1)
    };
    let end = NaiveDate::from_ymd_opt(next_year, next_month, 1)
        .and_then(|d| d.pred_opt())
        .ok_or_else(|| ApiError::from("Invalid calendar date"))?;
    Ok((start, end))
}

pub(crate) async fn get(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Query(q): Query<CalendarQuery>,
) -> ApiResult {
    use super::continuation::calendar as your_shows;
    let auth::Principal::Account {
        profile_id: Some(profile),
        ..
    } = lease.principal
    else {
        return Err(auth::forbidden());
    };
    let app = app.with_lease(lease.clone());
    let (configuration, _) = super::configuration::read(&app, &lease, profile)?;
    let library_series = {
        let db = app
            .db
            .lock()
            .map_err(|_| ApiError::from("Database unavailable"))?;
        lease.validate(&db)?;
        !crate::kids::restricted(&db, &lease.principal)? && your_shows::has_series_db(&db, profile)?
    };
    if !library_series {
        return Err(ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Calendar needs series in the library".into(),
        ));
    }
    let kind = match q.kind.as_deref() {
        Some(kind) => kind,
        None if q.month.is_some() || q.from.is_some() || q.to.is_some() => "all",
        None => "series",
    };
    let categories: &[(&str, &str)] = match kind {
        "movie" => &[("movie", "movie_release")],
        "series" => &[("tv", "tv")],
        "anime" => &[("anime", "anime")],
        "all" => &[("tv", "tv"), ("anime", "anime"), ("movie", "movie_release")],
        _ => return Err("Invalid calendar type".into()),
    };
    let today = DateTime::from_timestamp(util::now(), 0)
        .ok_or("Invalid server clock")?
        .date_naive();
    let date = |raw: Option<&str>, default: NaiveDate| -> Result<NaiveDate, ApiError> {
        match raw {
            Some(raw) if raw.len() == 10 => NaiveDate::parse_from_str(raw, "%Y-%m-%d")
                .map_err(|_| ApiError::from("Invalid calendar date")),
            None => Ok(default),
            _ => Err("Invalid calendar date".into()),
        }
    };
    if (q.start.is_some() && q.from.is_some()) || (q.end.is_some() && q.to.is_some()) {
        return Err("Invalid calendar window".into());
    }
    let start_raw = q.from.as_deref().or(q.start.as_deref());
    let end_raw = q.to.as_deref().or(q.end.as_deref());
    let (start, end) = if let Some(month) = q.month.as_deref() {
        if start_raw.is_some() || end_raw.is_some() {
            return Err("Invalid calendar window".into());
        }
        parse_month(month)?
    } else {
        (
            date(start_raw, today - chrono::Duration::days(3))?,
            date(end_raw, today + chrono::Duration::days(3))?,
        )
    };
    if end < start || (end - start).num_days() > MAX_WINDOW_DAYS || q.skip > 10_000 {
        return Err("Invalid calendar window".into());
    }
    let limit = q.limit.unwrap_or(100);
    if !(1..=500).contains(&limit) {
        return Err("Invalid calendar page size".into());
    }
    let mut library = Vec::new();
    let mut pending = false;
    if categories.iter().any(|(category, _)| *category != "movie") {
        let found = your_shows::episodes(&app, &lease, profile, start, end).await?;
        pending = found.pending;
        for episode in &found.episodes {
            if let Some(entry) = library_entry(episode, start, end)? {
                library.push(entry);
            }
        }
    }
    let mut entries = Vec::new();
    for (category, _) in categories {
        let matching: Vec<&Entry> = if *category == "movie" {
            Vec::new()
        } else {
            library
                .iter()
                .filter(|entry| is_anime(&entry.card) == (*category == "anime"))
                .collect()
        };
        entries.extend(matching.into_iter().cloned());
    }
    let mut seen = std::collections::HashSet::new();
    entries.retain(|entry| seen.insert(entry.id.clone()));
    if categories.len() > 1 {
        entries = distinct_releases(entries);
    }
    entries.sort_by(|a, b| a.date.cmp(&b.date).then(a.id.cmp(&b.id)));
    let total = entries.len();
    let mut entries: Vec<_> = entries.into_iter().skip(q.skip).take(limit).collect();
    let next = q.skip + entries.len();
    super::configuration::validate_revision(&app, profile, configuration.scope.revision)?;
    {
        let db = app
            .db
            .lock()
            .map_err(|_| ApiError::from("Database unavailable"))?;
        lease.validate(&db)?;
        let watched = super::watched::CalendarWatched::load(&db, profile)?;
        let mut places = super::anime_show::Places::new(&db, profile);
        for entry in &mut entries {
            entry.watched = watched.is_watched(
                &mut places,
                &entry.card,
                entry.episode_card.as_ref(),
                &entry.keys,
                entry.season,
                entry.episode,
            );
        }
    }
    let sources = vec!["library"];
    let mut page = json!({"entries":entries,"next_cursor":(next<total).then(||next.to_string()),"complete":next>=total,"sources":sources});
    if pending {
        page["refresh_after_millis"] = json!(your_shows::PARTIAL_TTL.as_millis() as u64);
    }
    Ok(axum::Json(page))
}

fn distinct_releases(entries: Vec<Entry>) -> Vec<Entry> {
    let mut seen = std::collections::HashSet::new();
    entries
        .into_iter()
        .filter(|entry| {
            seen.insert((
                entry.card.identity.kind.clone(),
                entry.card.identity.id.clone(),
                entry.date.clone(),
                entry.season,
                entry.episode,
            ))
        })
        .collect()
}

fn stable_id(value: impl Serialize) -> Result<String, ApiError> {
    let stable = serde_json::to_vec(&value).map_err(|_| ApiError::from("Calendar unavailable"))?;
    Ok(Sha256::digest(stable)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

fn is_anime_kind(kind: &str) -> bool {
    kind.eq_ignore_ascii_case("anime") || kind.to_ascii_lowercase().starts_with("anime.")
}

fn is_anime(card: &Card) -> bool {
    card.category.as_deref().is_some_and(is_anime_kind)
        || is_anime_kind(&card.identity.kind)
        || card.identity.id.starts_with("simkl:anime:")
        || ["mal:", "kitsu:", "anilist:", "anidb:"]
            .iter()
            .any(|prefix| card.identity.id.starts_with(prefix))
        || card.metadata.as_ref().is_some_and(|metadata| {
            metadata
                .genres
                .iter()
                .any(|genre| genre.eq_ignore_ascii_case("anime"))
        })
}

fn library_media_type(card: &Card) -> String {
    if card.identity.kind != "series" {
        card.identity.kind.clone()
    } else if is_anime(card) {
        "anime".into()
    } else {
        "series".into()
    }
}

fn library_entry(
    found: &super::continuation::calendar::Episode,
    start: NaiveDate,
    end: NaiveDate,
) -> Result<Option<Entry>, ApiError> {
    let Some(timestamp) = DateTime::from_timestamp_millis(found.released_at_millis as i64) else {
        return Ok(None);
    };
    let date = match &found.released_at_date {
        Some(date) => date.clone(),
        None => timestamp.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    };
    let day = match &found.released_at_date {
        Some(date) => NaiveDate::parse_from_str(date, "%Y-%m-%d")
            .map_err(|_| ApiError::from("Calendar unavailable"))?,
        None => timestamp.date_naive(),
    };
    if day < start || day > end {
        return Ok(None);
    }
    let coordinates = found.episode.identity.episode.as_ref();
    let title = found.episode.title.as_str();
    let episode_title = (!title.is_empty()
        && title != found.episode.identity.id
        && title != found.series.title
        && title.len() <= 512
        && !title.chars().any(char::is_control))
    .then(|| title.to_owned());
    let released = date.clone();
    Ok(Some(Entry {
        id: stable_id((
            "library",
            &found.series.identity.id,
            &found.episode.identity.id,
            &date,
        ))?,
        item_id: found.series.identity.id.clone(),
        media_type: library_media_type(&found.series),
        title: found.series.title.clone(),
        poster: found.series.poster.clone(),
        video_id: Some(found.episode.identity.id.clone()),
        released,
        watched: false,
        card: found.series.clone(),
        date,
        episode_title,
        season: coordinates.and_then(|c| c.season),
        episode: coordinates.map(|c| c.episode),
        source: "library",
        episode_card: Some(found.episode.clone()),
        keys: found.keys.clone(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(
        id: &str,
        source: &'static str,
        date: &str,
        season: Option<u32>,
        episode: Option<u32>,
    ) -> Entry {
        let card = crate::simkl::projection::card(
            &json!({"title":"Shared title","ids":{"simkl_id":20}}),
            "tv",
        )
        .unwrap();
        Entry {
            id: id.into(),
            item_id: card.identity.id.clone(),
            media_type: "series".into(),
            title: card.title.clone(),
            poster: card.poster.clone(),
            video_id: None,
            released: date.into(),
            watched: false,
            card,
            date: date.into(),
            episode_title: None,
            season,
            episode,
            source,
            episode_card: None,
            keys: Vec::new(),
        }
    }

    #[test]
    fn a_release_listed_under_more_than_one_type_appears_once() {
        let releases = distinct_releases(vec![
            entry("series", "library", "2026-10-13T04:00:00Z", Some(2), Some(3)),
            entry("anime", "library", "2026-10-13T04:00:00Z", Some(2), Some(3)),
            entry("other", "library", "2026-10-13T04:00:00Z", Some(2), Some(4)),
            entry("day", "library", "2026-10-14T04:00:00Z", Some(2), Some(3)),
        ]);
        assert_eq!(
            releases
                .iter()
                .map(|entry| entry.id.as_str())
                .collect::<Vec<_>>(),
            ["series", "other", "day"]
        );
        assert_eq!(releases[0].source, "library");
    }
}
