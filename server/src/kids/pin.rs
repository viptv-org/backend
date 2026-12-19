use super::*;
use argon2::{
    password_hash::{rand_core::OsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
    Argon2,
};
pub(crate) const PIN_CPU_PERMITS: usize = 2;

pub(super) fn pin_text(value: &Value, key: &str) -> Result<String, ApiError> {
    let pin = value[key].as_str().ok_or("PIN required")?;
    if !(4..=8).contains(&pin.len()) || !pin.bytes().all(|b| b.is_ascii_digit()) {
        return Err("PIN must contain 4 to 8 digits".into());
    }
    Ok(pin.into())
}
pub(super) async fn pin_cpu<T: Send + 'static>(
    app: &App,
    work: impl FnOnce() -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError> {
    let permit = tokio::time::timeout(
        Duration::from_secs(2),
        app.pin_cpu_gate.clone().acquire_owned(),
    )
    .await
    .map_err(|_| {
        ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "Try the parent PIN again shortly".into(),
        )
    })?
    .map_err(|_| "PIN service unavailable")?;
    blocking(move || {
        let _permit = permit;
        work()
    })
    .await
}
pub(super) fn verify_hash(pin: &str, hash: &str) -> bool {
    PasswordHash::new(hash).ok().is_some_and(|hash| {
        Argon2::default()
            .verify_password(pin.as_bytes(), &hash)
            .is_ok()
    })
}
pub(super) fn new_hash(pin: &str) -> Result<String, ApiError> {
    Argon2::default()
        .hash_password(pin.as_bytes(), &SaltString::generate(&mut OsRng))
        .map(|value| value.to_string())
        .map_err(|_| ApiError::from("PIN could not be saved"))
}
const PIN_LOCK_SECS: i64 = 300;
const PIN_MAX_FAILURES: i64 = 5;
#[derive(Clone, Copy)]
pub(crate) enum PinCounter {
    Parent(i64),
    Leave(i64),
}
impl PinCounter {
    fn row(self) -> (&'static str, &'static str, i64) {
        match self {
            Self::Parent(account) => (
                "SELECT failures,blocked_until FROM parent_controls WHERE account_id=?1",
                "UPDATE parent_controls SET failures=?1,blocked_until=?2 WHERE account_id=?3",
                account,
            ),
            Self::Leave(profile) => (
                "SELECT leave_failures,leave_blocked_until FROM kids_profiles WHERE profile_id=?1",
                "UPDATE kids_profiles SET leave_failures=?1,leave_blocked_until=?2 WHERE profile_id=?3",
                profile,
            ),
        }
    }
    fn state(self, db: &Connection) -> Result<Option<(i64, i64)>, ApiError> {
        let (select, _, key) = self.row();
        db.query_row(select, [key], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()
            .map_err(db_error)
    }
    fn write(self, db: &Connection, failures: i64, blocked_until: i64) -> Result<(), ApiError> {
        let (_, update, key) = self.row();
        db.execute(update, params![failures, blocked_until, key])
            .map_err(db_error)?;
        Ok(())
    }
    pub(crate) fn check(self, db: &Connection) -> Result<(), PinRejection> {
        let blocked = self.state(db)?.map_or(0, |(_, blocked)| blocked);
        let now = util::now();
        if blocked > now {
            return Err(PinRejection::locked(blocked - now));
        }
        Ok(())
    }
    pub(crate) fn record_failure(self, db: &Connection) -> Result<(), ApiError> {
        let Some((failures, blocked)) = self.state(db)? else {
            return Ok(());
        };
        let attempts = if blocked > 0 { 1 } else { failures + 1 };
        let until = if attempts >= PIN_MAX_FAILURES {
            util::now() + PIN_LOCK_SECS
        } else {
            0
        };
        self.write(db, attempts, until)
    }
    pub(crate) fn clear(self, db: &Connection) -> Result<(), ApiError> {
        self.write(db, 0, 0)
    }
    pub(crate) fn charge(self, db: &Connection) -> Result<(), PinRejection> {
        self.check(db)?;
        self.record_failure(db)?;
        Ok(())
    }
}
pub(crate) struct PinRejection(pub(crate) ApiError, pub(crate) Option<i64>);
impl PinRejection {
    fn locked(retry_after: i64) -> Self {
        Self(
            ApiError(StatusCode::TOO_MANY_REQUESTS, MSG_PIN_LOCKED.into()),
            Some(retry_after.max(1)),
        )
    }
}
impl<E: Into<ApiError>> From<E> for PinRejection {
    fn from(error: E) -> Self {
        Self(error.into(), None)
    }
}
impl From<PinRejection> for (ApiError, Option<i64>) {
    fn from(rejection: PinRejection) -> Self {
        (rejection.0, rejection.1)
    }
}
impl IntoResponse for PinRejection {
    fn into_response(self) -> Response {
        let mut response = self.0.into_response();
        if let Some(seconds) = self.1 {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, header::HeaderValue::from(seconds));
        }
        response
    }
}
pub(crate) type PinResult = Result<axum::Json<Value>, PinRejection>;
async fn verify_pin(app: &App, pin: String) -> Result<String, PinRejection> {
    let p = app.identity();
    let account = p.account_id().ok_or("Account required")?;
    let snapshot = {
        let db = app.db.lock().unwrap();
        app.request_lease().validate(&db)?;
        let hash = stored_pin(&db, account)?.ok_or_else(parent_required)?;
        PinCounter::Parent(account).charge(&db)?;
        hash
    };
    let hash = snapshot.clone();
    let valid = pin_cpu(app, move || Ok(verify_hash(&pin, &hash))).await?;
    let db = app.db.lock().unwrap();
    app.request_lease().validate(&db)?;
    let current = stored_pin(&db, account)?;
    if !valid || current.as_deref() != Some(snapshot.as_str()) {
        return Err(ApiError(StatusCode::FORBIDDEN, MSG_PARENT_PIN_INVALID.into()).into());
    }
    PinCounter::Parent(account).clear(&db)?;
    Ok(snapshot)
}
pub(crate) async fn unlock(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    axum::Json(value): axum::Json<Value>,
) -> PinResult {
    let app = app.with_lease(lease);
    let verified = verify_pin(&app, pin_text(&value, "pin")?).await?;
    let db = app.db.lock().unwrap();
    app.request_lease().validate(&db)?;
    let current = stored_pin(&db, app.identity().account_id())?;
    if current.as_deref() != Some(verified.as_str()) {
        return Err(parent_required().into());
    }
    db.execute("INSERT INTO parent_grants(session_id,expires) VALUES(?1,?2) ON CONFLICT(session_id) DO UPDATE SET expires=excluded.expires",params![app.identity().session_id(),util::now()+120]).map_err(db_error)?;
    Ok(axum::Json(json!({"unlocked":true})))
}
pub(crate) async fn set_pin(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    axum::Json(value): axum::Json<Value>,
) -> PinResult {
    let app = app.with_lease(lease);
    let (account, existing) = {
        let db = app.db.lock().unwrap();
        app.request_lease().validate(&db)?;
        require_parent(&db, &app.identity())?;
        let account = app.identity().account_id().ok_or("Account required")?;
        let existing = stored_pin(&db, account)?;
        (account, existing)
    };
    if existing.is_some() {
        verify_pin(&app, pin_text(&value, "current_pin")?).await?;
    }
    let removing = value["pin"].as_str() == Some("");
    let next = if removing {
        None
    } else {
        let pin = pin_text(&value, "pin")?;
        Some(pin_cpu(&app, move || new_hash(&pin)).await?)
    };
    let mut db = app.db.lock().unwrap();
    let tx = db.transaction().map_err(db_error)?;
    app.request_lease().validate(&tx)?;
    let current = stored_pin(&tx, account)?;
    if current != existing {
        return Err(ApiError(StatusCode::CONFLICT, "PIN changed. Try again".into()).into());
    }
    if let Some(hash) = next {
        tx.execute("INSERT INTO parent_controls(account_id,pin_hash) VALUES(?1,?2) ON CONFLICT(account_id) DO UPDATE SET pin_hash=excluded.pin_hash,failures=0,blocked_until=0",params![account,hash]).map_err(db_error)?;
    } else {
        let active:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM kids_profiles k JOIN profile_owners o ON o.profile_id=k.profile_id WHERE o.account_id=?1 AND k.enabled=1)",[account],|r|r.get(0)).map_err(db_error)?;
        if active {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "Disable kids profiles before removing the PIN".into(),
            )
            .into());
        }
        tx.execute("DELETE FROM parent_controls WHERE account_id=?1", [account])
            .map_err(db_error)?;
    }
    tx.execute("DELETE FROM parent_grants WHERE session_id IN(SELECT id FROM auth_sessions WHERE account_id=?1)",[account]).map_err(db_error)?;
    tx.commit().map_err(db_error)?;
    Ok(axum::Json(json!({"pin_configured":!removing})))
}
