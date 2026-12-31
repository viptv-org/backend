use super::*;
use std::collections::BTreeMap;

const MAX_ADDITIONS: usize = 50;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ApplyRequest {
    lineup_id: String,
    revision: String,
    choices: Vec<Selection>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    number: u32,
    id: String,
}

fn opaque(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

pub(crate) async fn apply(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    body: Result<axum::Json<ApplyRequest>, JsonRejection>,
) -> ApiResult {
    let axum::Json(req) = body.map_err(|_| invalid())?;
    if req.lineup_id != PRESET {
        return Err(unavailable());
    }
    let mut numbers = HashSet::new();
    let mut ids = HashSet::new();
    if !opaque(&req.revision)
        || !(1..=MAX_ADDITIONS).contains(&req.choices.len())
        || req.choices.iter().any(|choice| {
            choice.number == 0
                || !opaque(&choice.id)
                || !numbers.insert(choice.number)
                || !ids.insert(&choice.id)
        })
    {
        return Err(invalid());
    }
    blocking(move || {
        let review = Review::build(&app, &lease)?;
        if req.revision != review.revision {
            return Err(stale());
        }
        let (rows, expected) = review.selections(&req.choices)?;
        let mut db = app.db.lock().map_err(|_| ApiError::from("Database unavailable"))?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(db_error)?;
        let context = catalog::authorize(&tx, &app, &lease)?;
        if review.context != context {
            return Err(stale());
        }
        let caches = context.has_private().then(|| app.live_cache.try_lock())
            .transpose().map_err(|_| stale())?;
        let ids = insert(&tx, context.account, rows)?;
        let epoch = Uuid::new_v4().simple().to_string();
        let undo = undo_token(&tx, &app, &lease, &context, caches.as_deref(), &ids, &epoch, Some(expected))?;
        tx.execute(
            "INSERT INTO live_lineup_gap_batch(account_id,epoch,additions) VALUES(?1,?2,?3)
             ON CONFLICT(account_id) DO UPDATE SET epoch=excluded.epoch,additions=excluded.additions",
            params![context.account, epoch, json!(ids).to_string()],
        ).map_err(db_error)?;
        tx.commit().map_err(db_error)?;
        Ok(axum::Json(json!({"added":ids.len(), "undo":undo})))
    }).await
}

impl Review {
    fn selections(
        &self,
        choices: &[Selection],
    ) -> Result<(Vec<Value>, HashMap<&str, &Candidate>), ApiError> {
        let mut rows = Vec::new();
        let mut expected = HashMap::new();
        let numbers = &self.context.saved.numbers;
        for selected in choices {
            let gap = self
                .gaps
                .iter()
                .find(|g| g.number == selected.number)
                .ok_or_else(stale)?;
            let choice = gap
                .choices
                .iter()
                .find(|c| c.id == selected.id)
                .ok_or_else(stale)?;
            let candidate = &self.candidates[choice.index];
            let stream = &candidate.stream;
            if expected
                .insert(stream.raw_channel_id.as_str(), candidate)
                .is_some()
            {
                return Err(invalid());
            }
            // Equal sort orders are resolved by channel number in the live directory.
            let order = numbers
                .range(gap.number..)
                .next()
                .or_else(|| numbers.last_key_value())
                .map_or(0, |(_, order)| *order);
            rows.push(json!({
                "number":gap.number, "name":gap.name, "category":gap.category, "sort":order,
                "epg":stream.epg_id, "source":stream.source_id, "raw":stream.raw_channel_id,
                "label":stream.name, "evidence":choice.evidence,
                "quality":matcher::extract_quality(&stream.name).as_i32()
            }));
        }
        Ok((rows, expected))
    }
}

fn insert(db: &Connection, account: i64, rows: Vec<Value>) -> Result<Vec<i64>, ApiError> {
    let count = rows.len();
    let body = Value::Array(rows).to_string();
    let inserted = db.prepare(
        "INSERT INTO live_lineup_channels(
            account_id,lineup_id,category_name,channel_name,channel_number,epg_id,sort_order
         )
         SELECT ?1,?2,value->>'category',value->>'name',value->>'number',value->>'epg',value->>'sort'
         FROM json_each(?3) ORDER BY value->>'number' RETURNING id"
    ).map_err(db_error)?.query_map(params![account, PRESET, body], |row| row.get(0))
        .map_err(db_error)?.collect::<rusqlite::Result<Vec<i64>>>().map_err(db_error)?;
    let linked = db.execute(
        "INSERT INTO live_lineup_channel_streams(
            channel_id,source_id,raw_channel_id,stream_name,match_method,match_score,quality_rank,priority
         )
         SELECT c.id,input.value->>'source',input.value->>'raw',input.value->>'label',
                input.value->>'evidence',100,input.value->>'quality',1
         FROM json_each(?1) input JOIN live_lineup_channels c ON c.channel_number=input.value->>'number'
         WHERE c.id IN (SELECT value FROM json_each(?2))",
        params![body, json!(inserted).to_string()],
    ).map_err(db_error)?;
    if inserted.len() != count || linked != count {
        return Err(stale());
    }
    Ok(inserted)
}

fn undo_token(
    db: &Connection,
    app: &App,
    lease: &ResourceLease,
    context: &Context,
    private: Option<&HashMap<String, Cache>>,
    ids: &[i64],
    epoch: &str,
    expected: Option<HashMap<&str, &Candidate>>,
) -> Result<String, ApiError> {
    let mut statement = db
        .prepare(
            "SELECT c.id,s.raw_channel_id,s.source_id,
                json_array(c.id,c.channel_number,c.sort_order,c.channel_name,c.category_name,
                           c.logo_url,c.epg_id,c.pinned_epg_id,s.source_id,s.raw_channel_id,
                           s.stream_name,s.match_method,s.match_score,s.quality_rank,s.priority)
         FROM live_lineup_channels c JOIN live_lineup_channel_streams s ON s.channel_id=c.id
         WHERE c.account_id=?1 AND c.lineup_id=?2
           AND c.id IN (SELECT value FROM json_each(?3)) AND c.pinned_epg_id IS NULL
           AND NOT EXISTS (SELECT 1 FROM live_epg_pins p
                           WHERE p.account_id=c.account_id AND p.channel_id='lineup:'||c.id)
           AND NOT EXISTS (SELECT 1 FROM profile_owners o JOIN engine_live_favorites f
                           ON f.profile_id=o.profile_id AND f.channel_id='lineup:'||c.id
                           WHERE o.account_id=c.account_id)
         LIMIT ?4",
        )
        .map_err(db_error)?;
    let mut rows = statement
        .query(params![
            context.account,
            PRESET,
            json!(ids).to_string(),
            ids.len() + 1
        ])
        .map_err(db_error)?;
    let mut saved = BTreeMap::<String, (String, String)>::new();
    let mut channels = HashSet::<i64>::new();
    while let Some(row) = rows.next().map_err(db_error)? {
        let raw = row.get(1).map_err(db_error)?;
        let details = (row.get(2).map_err(db_error)?, row.get(3).map_err(db_error)?);
        if !channels.insert(row.get(0).map_err(db_error)?) || saved.insert(raw, details).is_some() {
            return Err(stale());
        }
    }
    if saved.len() != ids.len() {
        return Err(stale());
    }
    let wanted = saved.keys().map(String::as_str).collect();
    let current = context.streams(db, private, Some(&wanted))?;
    let mut proofs = BTreeMap::new();
    for candidate in &current {
        let s = &candidate.stream;
        let raw = s.raw_channel_id.as_str();
        if saved
            .get(raw)
            .is_none_or(|(source, _)| source != &s.source_id)
            || expected
                .as_ref()
                .is_some_and(|original| original.get(raw) != Some(&candidate))
        {
            return Err(stale());
        }
        proofs.insert(
            raw,
            json!([
                candidate.identity,
                s.name,
                s.category_name,
                s.epg_id,
                context.sources[&s.source_id].1
            ]),
        );
    }
    if proofs.len() != ids.len() || current.len() != ids.len() {
        return Err(stale());
    }
    Ok(token(
        &key(app, lease)?,
        json!([
            "undo",
            PRESET,
            lease.principal.key(),
            lease.policy_revision,
            epoch,
            saved,
            proofs,
        ]),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UndoRequest {
    lineup_id: String,
    undo: String,
}

pub(crate) async fn undo(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    body: Result<axum::Json<UndoRequest>, JsonRejection>,
) -> ApiResult {
    let axum::Json(req) = body.map_err(|_| invalid())?;
    if req.lineup_id != PRESET {
        return Err(unavailable());
    }
    if !opaque(&req.undo) {
        return Err(invalid());
    }
    blocking(move || {
        let mut db = app
            .db
            .lock()
            .map_err(|_| ApiError::from("Database unavailable"))?;
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(db_error)?;
        let context = catalog::authorize(&tx, &app, &lease)?;
        let epoch = context.epoch.as_deref().ok_or_else(stale)?;
        let batch: String = tx
            .query_row(
                "SELECT additions FROM live_lineup_gap_batch
             WHERE account_id=?1 AND epoch=?2 AND additions IS NOT NULL",
                params![context.account, epoch],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_error)?
            .ok_or_else(stale)?;
        let ids: Vec<i64> = serde_json::from_str(&batch).map_err(|_| stale())?;
        if !(1..=MAX_ADDITIONS).contains(&ids.len()) {
            return Err(stale());
        }
        let caches = context
            .has_private()
            .then(|| app.live_cache.try_lock())
            .transpose()
            .map_err(|_| stale())?;
        let expected = undo_token(
            &tx,
            &app,
            &lease,
            &context,
            caches.as_deref(),
            &ids,
            epoch,
            None,
        )?;
        if expected != req.undo {
            return Err(stale());
        }
        let removed = tx
            .execute(
                "DELETE FROM live_lineup_channels WHERE account_id=?1 AND lineup_id=?2
             AND id IN (SELECT value FROM json_each(?3))",
                params![context.account, PRESET, batch],
            )
            .map_err(db_error)?;
        if removed != ids.len() {
            return Err(stale());
        }
        tx.execute(
            "UPDATE live_lineup_gap_batch SET epoch=?2,additions=NULL WHERE account_id=?1",
            params![context.account, Uuid::new_v4().simple().to_string()],
        )
        .map_err(db_error)?;
        tx.commit().map_err(db_error)?;
        Ok(axum::Json(json!({"removed":removed})))
    })
    .await
}
