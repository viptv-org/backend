use super::*;

type Title = (String, String);

struct Row {
    title: Title,
    saved: Saved<PlaybackRecord>,
}

fn own_id(kind: &str, id: &str) -> bool {
    let title = match id.rsplitn(3, ':').collect::<Vec<_>>()[..] {
        [episode, season, title] if episode.parse::<u32>().is_ok() && season.parse::<u32>().is_ok() => title,
        _ => id,
    };
    shared_title(kind, title).is_none() && !id.starts_with("simkl:")
}

fn rows_db(db: &Connection, profile: i64) -> Result<Vec<Row>, ApiError> {
    let mut query = db
        .prepare(&format!("SELECT * FROM ({PROGRESS_ROW} WHERE p.profile_id=?1 AND p.type IN ('movie','series') AND json_extract(p.context,'$.progress_corrected')=1) WHERE (type,title) IN (SELECT kind,COALESCE(json_extract(value,'$.parent_identity.id'),json_extract(value,'$.identity.id')) FROM engine_scoped_records WHERE profile_id=?1 AND record_kind='playback')"))
        .map_err(db_error)?;
    let rows = query
        .query_map([profile], |r| {
            let title: Title = (r.get(2)?, r.get(3)?);
            Ok((title, r.get::<_, String>(4)?, r.get::<_, String>(0)?, r.get::<_, Option<u64>>(1)?))
        })
        .map_err(db_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(db_error)?;
    Ok(rows
        .into_iter()
        .filter(|(title, id, ..)| own_id(&title.0, id))
        .filter_map(|(title, id, raw, count)| {
            let (value, _) = progress_row(&raw, count).ok()?;
            let key = Key("legacy".into(), title.0.clone(), id);
            Some(Row { title, saved: Saved { key, added: None, updated: value.updated_at_millis, value, verified: false } })
        })
        .collect())
}

pub(crate) fn adopted_db(db: &Connection, profile: i64) -> Result<HashSet<Title>, ApiError> {
    Ok(rows_db(db, profile)?.into_iter().map(|row| (row.saved.key.1, row.saved.key.2)).collect())
}

pub(super) fn adopt_db(
    db: &Connection,
    profile: i64,
    records: &mut Vec<Saved<PlaybackRecord>>,
) -> Result<(), ApiError> {
    let rows = rows_db(db, profile)?;
    if rows.is_empty() {
        return Ok(());
    }
    let mut titles: HashMap<Title, Vec<&Saved<PlaybackRecord>>> = HashMap::new();
    for saved in records.iter() {
        let origins = titles
            .entry((saved.key.1.clone(), title_identity(saved).id.clone()))
            .or_default();
        match origins.iter_mut().find(|held| held.value.metadata_origin == saved.value.metadata_origin) {
            Some(held) if held.updated < saved.updated => *held = saved,
            Some(_) => {}
            None => origins.push(saved),
        }
    }
    let known: HashMap<&Key, u64> = records.iter().map(|saved| (&saved.key, saved.updated)).collect();
    let mut adopted = Vec::new();
    for row in &rows {
        for played in titles.get(&row.title).into_iter().flatten() {
            let saved = adopt(db, profile, row, played)?;
            if known.get(&saved.key).is_none_or(|updated| *updated < saved.updated) {
                adopted.push(saved);
            }
        }
    }
    records.extend(adopted);
    Ok(())
}

fn adopt(
    db: &Connection,
    profile: i64,
    row: &Row,
    played: &Saved<PlaybackRecord>,
) -> Result<Saved<PlaybackRecord>, ApiError> {
    let mut value = row.saved.value.clone();
    value.metadata_origin = played.value.metadata_origin.clone();
    value.provider_id = played.value.provider_id.clone();
    value.poster = value.poster.or_else(|| played.value.poster.clone());
    if value.identity.id == played.value.identity.id {
        value.identity = played.value.identity.clone();
    }
    if value.identity.id != row.title.1 {
        value.parent_identity = played.value.parent_identity.clone();
        if let Some(series) = played.value.series_title() {
            value.presentation = Some(clean(value.card()));
            value.title = series.to_owned();
        }
    }
    let card = value.card();
    let own = raw_key(&card)?;
    let key = if played.key.0 == "shared" {
        stored_key_db(db, profile, &card).unwrap_or(own)
    } else {
        own
    };
    Ok(Saved { key, value, verified: played.verified, ..row.saved.clone() })
}
