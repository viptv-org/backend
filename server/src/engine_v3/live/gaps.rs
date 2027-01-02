use super::*;
use axum::extract::rejection::JsonRejection;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use ring::hmac;

mod catalog;
mod edits;
mod suggestions;
pub(super) use suggestions::conflicting_group;
use catalog::{Candidate, Context};
pub(crate) use edits::{apply, undo};

pub(super) fn init(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS live_lineup_gap_batch(
            account_id INTEGER PRIMARY KEY REFERENCES auth_accounts(id) ON DELETE CASCADE,
            epoch TEXT NOT NULL,
            additions TEXT
         );",
    )
}

fn unavailable() -> ApiError {
    ApiError(StatusCode::NOT_FOUND, "Lineup review unavailable".into())
}

fn stale() -> ApiError {
    ApiError(StatusCode::CONFLICT, "Lineup review changed".into())
}

fn invalid() -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, "Invalid lineup review".into())
}

fn token(key: &hmac::Key, value: Value) -> String {
    URL_SAFE_NO_PAD.encode(hmac::sign(key, value.to_string().as_bytes()).as_ref())
}

fn key(app: &App, lease: &ResourceLease) -> Result<hmac::Key, ApiError> {
    Ok(app
        .secret_vault
        .as_ref()
        .ok_or_else(unavailable)?
        .derived_key(&format!("lineup-gap-review:{}", lease.principal.key())))
}

const PRESET: &str = "US_Combined";

pub(super) fn available(
    db: &Connection,
    app: &App,
    lease: &ResourceLease,
    account: i64,
) -> Result<bool, ApiError> {
    let settings = categories::get_settings(db, account)?;
    Ok(organize_http::can_write(lease)
        && lease.principal.profile_id().is_some()
        && app.secret_vault.is_some()
        && settings.mode == "lineup"
        && settings.active_lineup_id.as_deref() == Some(PRESET)
        && lineup_presets::find_preset(PRESET).is_some_and(|preset| preset.channel_count <= 463))
}

struct Review {
    context: Context,
    private_snapshot: String,
    candidates: Vec<Candidate>,
    gaps: Vec<suggestions::Gap>,
    revision: String,
}

impl Review {
    fn build(app: &App, lease: &ResourceLease) -> Result<Self, ApiError> {
        let (context, mut candidates) = app.read_pool.with(|db| {
            let tx = db.unchecked_transaction().map_err(db_error)?;
            let context = catalog::authorize(&tx, app, lease)?;
            let candidates = context.providers(&tx, None)?;
            Ok::<_, ApiError>((context, candidates))
        })??;
        let private_snapshot =
            context.private_snapshot(context.caches(app)?.as_deref(), &mut candidates)?;
        let key = key(app, lease)?;
        let gaps = suggestions::select(&context, &candidates, &key)?;
        let choices = gaps
            .iter()
            .flat_map(|g| g.choices.iter().map(|c| c.id.as_str()))
            .collect::<Vec<_>>();
        let revision = token(
            &key,
            json!([
                "review",
                PRESET,
                lease.principal.key(),
                lease.policy_revision,
                context.epoch,
                context.revision,
                context.generations,
                private_snapshot,
                context.saved.fingerprint,
                choices,
            ]),
        );
        Ok(Self {
            context,
            private_snapshot,
            candidates,
            gaps,
            revision,
        })
    }

    fn checked_caches<'a>(
        &self,
        app: &'a App,
    ) -> Result<Option<tokio::sync::MutexGuard<'a, HashMap<String, Cache>>>, ApiError> {
        let caches = self.context.caches(app)?;
        if self
            .context
            .private_snapshot(caches.as_deref(), &mut Vec::new())?
            != self.private_snapshot
        {
            return Err(stale());
        }
        Ok(caches)
    }

    fn listing_now(&self, db: &Connection) -> Result<HashSet<usize>, ApiError> {
        let inputs = self
            .gaps
            .iter()
            .flat_map(|g| &g.choices)
            .map(|c| {
                let s = &self.candidates[c.index].stream;
                let provider = s
                    .source_id
                    .strip_prefix("iptv:")
                    .and_then(|p| p.parse::<i64>().ok());
                json!([c.index, s.source_id, provider, s.raw_channel_id, s.epg_id])
            })
            .collect::<Vec<_>>();
        let mut statement = db.prepare(
            "WITH selected AS (
                SELECT value->>0 idx,value->>1 source,value->>2 provider,value->>3 raw_id,lower(value->>4) epg
                FROM json_each(?1)
             )
             SELECT idx FROM selected s WHERE
              (s.provider IS NOT NULL AND EXISTS(
                SELECT 1 FROM provider_schedule_v1 p WHERE p.provider_id=s.provider
                AND p.epg_id=s.epg AND p.start<=?2 AND p.stop>?2))
              OR (s.provider IS NULL AND EXISTS(
                SELECT 1 FROM live_source_schedule_v1 p WHERE p.source=s.source
                AND p.epg_id=s.epg AND p.start<=?2 AND p.stop>?2))
              OR EXISTS(
                SELECT 1 FROM public_guide_match_v2 m JOIN public_guide_programme_v1 p
                ON p.feed=m.feed AND p.guide_id=m.guide_id
                WHERE m.live_id=s.raw_id AND m.source=COALESCE('provider:'||s.provider,s.source)
                AND p.start<=?2-m.shift_seconds AND p.stop>?2-m.shift_seconds)"
        ).map_err(db_error)?;
        let rows = statement
            .query_map(
                params![Value::Array(inputs).to_string(), util::now()],
                |r| r.get(0),
            )
            .map_err(db_error)?;
        rows.collect::<rusqlite::Result<_>>().map_err(db_error)
    }

    fn response(self, app: &App, lease: &ResourceLease) -> ApiResult {
        let caches = self.checked_caches(app)?;
        let listed = app.read_pool.with(|db| {
            let tx = db.unchecked_transaction().map_err(db_error)?;
            if self.context != catalog::authorize(&tx, app, lease)? {
                return Err(stale());
            }
            self.listing_now(&tx)
        })??;
        drop(caches);
        let mut gaps = Vec::with_capacity(self.gaps.len());
        for gap in self.gaps {
            let mut choices = Vec::with_capacity(gap.choices.len());
            for choice in gap.choices {
                choices.push(json!({
                    "id": choice.id,
                    "stream": choice.stream,
                    "source": choice.source,
                    "evidence": choice.evidence,
                    "listing_now": listed.contains(&choice.index),
                }));
            }
            gaps.push(json!({
                "number": gap.number, "name": gap.name, "category": gap.category,
                "conflict": gap.conflict, "choices": choices,
            }));
        }
        Ok(axum::Json(
            json!({"lineup_id":PRESET, "revision":self.revision, "gaps":gaps}),
        ))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReviewRequest {
    lineup_id: String,
}

pub(crate) async fn review(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    body: Result<axum::Json<ReviewRequest>, JsonRejection>,
) -> ApiResult {
    let axum::Json(req) = body.map_err(|_| invalid())?;
    if req.lineup_id != PRESET {
        return Err(unavailable());
    }
    blocking(move || Review::build(&app, &lease)?.response(&app, &lease)).await
}
