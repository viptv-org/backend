use super::lockout::{account_bucket, record_failure};
use super::passkeys::require_step_up;
use super::security::{transact, Reply};
use super::*;
use axum::{http::HeaderMap, Json};
use base64::Engine;
use rand_core::{OsRng, RngCore};
use ring::hmac;
use zeroize::Zeroizing;

pub(crate) const CHALLENGE_SECS: i64 = 300;
pub(crate) const SETUP_SECS: i64 = 600;
pub(crate) const MAX_CODE_FAILURES: i64 = 5;
const STEP_SECS: i64 = 30;
const SECRET_BYTES: usize = 20;
const ISSUER: &str = "VIPTV";
const PURPOSE: &str = "totp";
const MAX_CHALLENGES_PER_ACCOUNT: i64 = 8;
const MAX_CHALLENGES: i64 = 2_000;
const BASE32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

pub(crate) fn base32(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(5) * 8);
    let mut buffer = 0u64;
    let mut bits = 0u32;
    for byte in bytes {
        buffer = (buffer << 8) | u64::from(*byte);
        bits += 8;
        while bits >= 5 {
            out.push(BASE32[((buffer >> (bits - 5)) & 31) as usize] as char);
            bits -= 5;
        }
        buffer &= (1 << bits) - 1;
    }
    if bits > 0 {
        out.push(BASE32[((buffer << (5 - bits)) & 31) as usize] as char);
    }
    out
}

pub(crate) fn code_at(secret: &[u8], step: i64) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, secret);
    let tag = hmac::sign(&key, &(step as u64).to_be_bytes());
    let digest = tag.as_ref();
    let offset = usize::from(digest[digest.len() - 1] & 0x0f);
    let value = u32::from_be_bytes([
        digest[offset],
        digest[offset + 1],
        digest[offset + 2],
        digest[offset + 3],
    ]) & 0x7fff_ffff;
    format!("{:06}", value % 1_000_000)
}

pub(crate) fn accepted_step(secret: &[u8], code: &str, at: i64, last_step: i64) -> Option<i64> {
    let code: String = code.chars().filter(|c| !matches!(c, ' ' | '-')).collect();
    if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let current = at.div_euclid(STEP_SECS);
    let mut accepted = None;
    for step in [current - 1, current, current + 1] {
        let matches = constant_eq(&code_at(secret, step), &code);
        if matches && step > last_step && accepted.is_none() {
            accepted = Some(step);
        }
    }
    accepted
}

struct Active {
    secret: String,
    last_step: i64,
}

fn active(db: &Connection, account: i64) -> Result<Option<Active>, ApiError> {
    db.query_row(
        "SELECT secret,last_step FROM auth_totp WHERE account_id=?1 AND secret IS NOT NULL",
        [account],
        |row| {
            Ok(Active {
                secret: row.get(0)?,
                last_step: row.get(1)?,
            })
        },
    )
    .optional()
    .map_err(crate::db_error)
}

pub(crate) fn enabled(db: &Connection, account: i64) -> Result<bool, ApiError> {
    Ok(active(db, account)?.is_some())
}

enum Check {
    Accepted,
    Rejected,
    Unavailable(Reply),
}

fn check_active(db: &Connection, app: &App, account: i64, totp: &Active, code: &str) -> Result<Check, ApiError> {
    let Some(vault) = app.secret_vault.as_deref() else {
        return Ok(Check::Unavailable(Reply::secret_store_missing()));
    };
    let Ok(secret) = vault.open(account, PURPOSE, "active", &totp.secret) else {
        return Ok(Check::Unavailable(Reply::fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "secret_authentication_failed",
            "The server could not read your two-factor settings.",
        )));
    };
    match accepted_step(secret.expose(), code, now(), totp.last_step) {
        Some(step) => {
            db.execute(
                "UPDATE auth_totp SET last_step=?1 WHERE account_id=?2 AND last_step<?1",
                params![step, account],
            )
            .map_err(crate::db_error)?;
            Ok(Check::Accepted)
        }
        None => Ok(Check::Rejected),
    }
}

pub(crate) fn second_factor(db: &Connection, app: &App, account: i64, v: &Value) -> Result<Option<Reply>, ApiError> {
    let Some(totp) = active(db, account)? else {
        return Ok(None);
    };
    let Some(code) = v.get("code").and_then(Value::as_str).filter(|c| !c.trim().is_empty()) else {
        return Ok(Some(Reply::fail(
            StatusCode::BAD_REQUEST,
            "totp_required",
            "Enter the code from your authenticator app.",
        )));
    };
    match check_active(db, app, account, &totp, code)? {
        Check::Accepted => Ok(None),
        Check::Unavailable(reply) => Ok(Some(reply)),
        Check::Rejected => {
            event(db, "totp_rejected", Some(account))?;
            if let Some(retry) = record_failure(db, &account_bucket(account))? {
                return Ok(Some(Reply::locked(retry)));
            }
            Ok(Some(incorrect(StatusCode::BAD_REQUEST)))
        }
    }
}

fn incorrect(status: StatusCode) -> Reply {
    Reply::fail(status, "totp_incorrect", "That code is not correct. Try again.")
}

fn challenge_expired() -> Reply {
    Reply::fail(
        StatusCode::GONE,
        "challenge_expired",
        "This sign-in timed out. Enter your password again.",
    )
}

fn setup_expired() -> Reply {
    Reply::fail(
        StatusCode::GONE,
        "totp_setup_expired",
        "This setup expired. Start again.",
    )
}

/// Ends the sign-in with `401 totp_required`; the caller must commit so the challenge persists.
pub(crate) fn challenge(
    db: &Connection,
    account: i64,
    password_hash: &str,
    kind: &str,
    device_name: &str,
    installation: Option<&str>,
) -> Result<(), ApiError> {
    if !enabled(db, account)? {
        return Ok(());
    }
    db.execute("DELETE FROM auth_totp_challenges WHERE expires<=?1", [now()])
        .map_err(crate::db_error)?;
    db.execute(
        "DELETE FROM auth_totp_challenges WHERE token_hash IN(SELECT token_hash FROM auth_totp_challenges WHERE account_id=?1 ORDER BY created_at DESC,rowid DESC LIMIT -1 OFFSET ?2)",
        params![account, MAX_CHALLENGES_PER_ACCOUNT - 1],
    )
    .map_err(crate::db_error)?;
    db.execute(
        "DELETE FROM auth_totp_challenges WHERE token_hash IN(SELECT token_hash FROM auth_totp_challenges ORDER BY created_at DESC,rowid DESC LIMIT -1 OFFSET ?1)",
        [MAX_CHALLENGES - 1],
    )
    .map_err(crate::db_error)?;
    let raw = token();
    db.execute(
        "INSERT INTO auth_totp_challenges(token_hash,account_id,password_digest,kind,device_name,failures,expires,created_at,client_device_id) VALUES(?1,?2,?3,?4,?5,0,?6,?7,?8)",
        params![hash(&raw), account, hash(password_hash), kind, device_name, now() + CHALLENGE_SECS, now(), installation],
    )
    .map_err(crate::db_error)?;
    event(db, "totp_challenged", Some(account))?;
    Err(ApiError::structured(
        StatusCode::UNAUTHORIZED,
        json!({
            "error": "Enter the code from your authenticator app.",
            "error_code": "totp_required",
            "challenge_token": raw,
            "expires_in": CHALLENGE_SECS,
        }),
    ))
}

pub(crate) fn is_challenge(error: &ApiError) -> bool {
    error.0 == StatusCode::UNAUTHORIZED
        && error.is_structured()
        && error.1.contains("\"error_code\":\"totp_required\"")
}

pub(crate) fn clear(db: &Connection, account: i64) -> Result<(), ApiError> {
    let removed = db
        .execute(
            "DELETE FROM auth_totp WHERE account_id=?1 AND secret IS NOT NULL",
            [account],
        )
        .map_err(crate::db_error)?;
    db.execute("DELETE FROM auth_totp WHERE account_id=?1", [account])
        .map_err(crate::db_error)?;
    db.execute(
        "DELETE FROM auth_totp_challenges WHERE account_id=?1",
        [account],
    )
    .map_err(crate::db_error)?;
    if removed > 0 {
        event(db, "totp_disabled", Some(account))?;
    }
    Ok(())
}

fn own_write(db: &Connection, p: Principal, endpoint: &str) -> Result<(i64, Principal), ApiError> {
    p.validate_scope(db)?;
    crate::kids::require_parent(db, &p)?;
    let account = p.account_id().ok_or_else(unauthorized)?;
    rate(db, &format!("auth:global:{endpoint}"), 600)?;
    rate(
        db,
        &format!("auth:subject:{endpoint}:{}", hash(&format!("account-{account}"))),
        30,
    )?;
    Ok((account, p))
}

pub(crate) async fn status(State(app): State<App>, Extension(p): Extension<Principal>) -> Response {
    let admit = move |db: &Connection| {
        p.validate_scope(db)?;
        p.account_id().ok_or_else(unauthorized)
    };
    transact(app, admit, |db, _, account| {
        let enabled_at: Option<i64> = db
            .query_row(
                "SELECT enabled_at FROM auth_totp WHERE account_id=?1 AND secret IS NOT NULL",
                [account],
                |row| row.get(0),
            )
            .optional()
            .map_err(crate::db_error)?
            .flatten();
        Ok(Reply::ok(json!({
            "enabled": enabled_at.is_some(),
            "enabled_at": enabled_at,
        })))
    })
    .await
}

pub(crate) async fn setup(
    State(app): State<App>,
    Extension(p): Extension<Principal>,
    h: HeaderMap,
) -> Response {
    if let Err(error) = origin(&h) {
        return auth_error(error);
    }
    let admit = move |db: &Connection| own_write(db, p, "/auth/totp/setup");
    transact(app, admit, |db, app, (account, p)| {
        require_step_up(db, p.session_id().ok_or_else(unauthorized)?)?;
        if enabled(db, account)? {
            return Ok(Reply::fail(
                StatusCode::CONFLICT,
                "totp_already_enabled",
                "Two-factor authentication is already on.",
            ));
        }
        let Some(vault) = app.secret_vault.as_deref() else {
            return Ok(Reply::secret_store_missing());
        };
        let mut secret = Zeroizing::new([0u8; SECRET_BYTES]);
        OsRng.try_fill_bytes(&mut *secret).map_err(|_| {
            ApiError(StatusCode::INTERNAL_SERVER_ERROR, "secret_entropy_unavailable".into())
        })?;
        let sealed = vault
            .seal(account, PURPOSE, "pending", &*secret)
            .map_err(|error| ApiError(StatusCode::INTERNAL_SERVER_ERROR, error.into()))?;
        db.execute(
            "INSERT INTO auth_totp(account_id,pending_secret,pending_expires,pending_failures) VALUES(?1,?2,?3,0)
             ON CONFLICT(account_id) DO UPDATE SET pending_secret=excluded.pending_secret,pending_expires=excluded.pending_expires,pending_failures=0",
            params![account, sealed, now() + SETUP_SECS],
        )
        .map_err(crate::db_error)?;
        let username: String = db
            .query_row(
                "SELECT username FROM auth_accounts WHERE id=?1",
                [account],
                |row| row.get(0),
            )
            .map_err(crate::db_error)?;
        let key = Zeroizing::new(base32(&*secret));
        let uri = Zeroizing::new(format!(
            "otpauth://totp/{ISSUER}:{username}?secret={}&issuer={ISSUER}&algorithm=SHA1&digits=6&period=30",
            key.as_str()
        ));
        let png = super::device_pairing::qr_png(&uri)?;
        event(db, "totp_setup_started", Some(account))?;
        Ok(Reply::ok(json!({
            "secret_base32": key.as_str(),
            "otpauth_uri": uri.as_str(),
            "qr_png_base64": base64::engine::general_purpose::STANDARD.encode(png),
            "expires_in": SETUP_SECS,
        })))
    })
    .await
}

pub(crate) async fn verify(
    State(app): State<App>,
    Extension(p): Extension<Principal>,
    h: HeaderMap,
    Json(v): Json<Value>,
) -> Response {
    if let Err(error) = origin(&h) {
        return auth_error(error);
    }
    let admit = move |db: &Connection| own_write(db, p, "/auth/totp/verify");
    transact(app, admit, move |db, app, (account, _)| {
        let code = field(&v, "code", 32)?;
        if enabled(db, account)? {
            return Ok(Reply::fail(
                StatusCode::CONFLICT,
                "totp_already_enabled",
                "Two-factor authentication is already on.",
            ));
        }
        let pending: Option<(String, i64, i64)> = db
            .query_row(
                "SELECT pending_secret,pending_expires,pending_failures FROM auth_totp WHERE account_id=?1 AND pending_secret IS NOT NULL",
                [account],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(crate::db_error)?;
        let Some((sealed, expires, failures)) = pending else {
            return Ok(setup_expired());
        };
        if expires <= now() || failures >= MAX_CODE_FAILURES {
            db.execute("DELETE FROM auth_totp WHERE account_id=?1 AND secret IS NULL", [account])
                .map_err(crate::db_error)?;
            return Ok(setup_expired());
        }
        let Some(vault) = app.secret_vault.as_deref() else {
            return Ok(Reply::secret_store_missing());
        };
        let secret = vault
            .open(account, PURPOSE, "pending", &sealed)
            .map_err(|error| ApiError(StatusCode::INTERNAL_SERVER_ERROR, error.into()))?;
        let Some(step) = accepted_step(secret.expose(), code, now(), 0) else {
            if failures + 1 >= MAX_CODE_FAILURES {
                db.execute("DELETE FROM auth_totp WHERE account_id=?1 AND secret IS NULL", [account])
                    .map_err(crate::db_error)?;
                return Ok(setup_expired());
            }
            db.execute(
                "UPDATE auth_totp SET pending_failures=pending_failures+1 WHERE account_id=?1",
                [account],
            )
            .map_err(crate::db_error)?;
            return Ok(Reply::fail(
                StatusCode::BAD_REQUEST,
                "totp_incorrect",
                "That code is not correct. Check the time on your device and try again.",
            )
            .with("attempts_left", json!(MAX_CODE_FAILURES - failures - 1)));
        };
        let active = vault
            .seal(account, PURPOSE, "active", secret.expose())
            .map_err(|error| ApiError(StatusCode::INTERNAL_SERVER_ERROR, error.into()))?;
        let enabled_at = now();
        db.execute(
            "UPDATE auth_totp SET secret=?1,enabled_at=?2,last_step=?3,pending_secret=NULL,pending_expires=NULL,pending_failures=0 WHERE account_id=?4",
            params![active, enabled_at, step, account],
        )
        .map_err(crate::db_error)?;
        event(db, "totp_enabled", Some(account))?;
        Ok(Reply::ok(json!({"enabled": true, "enabled_at": enabled_at})))
    })
    .await
}

pub(crate) async fn disable(
    State(app): State<App>,
    Extension(p): Extension<Principal>,
    h: HeaderMap,
) -> Response {
    if let Err(error) = origin(&h) {
        return auth_error(error);
    }
    let admit = move |db: &Connection| own_write(db, p, "/auth/totp");
    transact(app, admit, |db, _, (account, p)| {
        require_step_up(db, p.session_id().ok_or_else(unauthorized)?)?;
        clear(db, account)?;
        Ok(Reply::ok(json!({"enabled": false})))
    })
    .await
}

pub(crate) async fn login(State(app): State<App>, h: HeaderMap, Json(v): Json<Value>) -> Response {
    if !h.contains_key(header::ORIGIN) {
        return auth_error(forbidden());
    }
    if let Err(error) = device_origin(&h) {
        return auth_error(error);
    }
    let admit = move |db: &Connection| {
        rate(db, "auth:global:/auth/login/totp", 600)?;
        let token_hash = hash(field(&v, "challenge_token", 256)?);
        let code = field(&v, "code", 32)?.to_owned();
        rate(db, &format!("auth:subject:/auth/login/totp:{token_hash}"), 30)?;
        Ok::<_, ApiError>((token_hash, code))
    };
    transact(app, admit, move |db, app, (token_hash, code)| {
        let row: Option<(i64, String, String, String, i64, i64, Option<String>)> = db
            .query_row(
                "SELECT account_id,password_digest,kind,device_name,failures,expires,client_device_id FROM auth_totp_challenges WHERE token_hash=?1",
                [&token_hash],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?)),
            )
            .optional()
            .map_err(crate::db_error)?;
        let Some((account, digest, kind, device_name, failures, expires, installation)) = row else {
            return Ok(challenge_expired());
        };
        let end = |db: &Connection| {
            db.execute("DELETE FROM auth_totp_challenges WHERE token_hash=?1", [&token_hash])
                .map_err(crate::db_error)
        };
        if expires <= now() || failures >= MAX_CODE_FAILURES {
            end(db)?;
            return Ok(challenge_expired());
        }
        if kind == "browser" {
            origin(&h)?;
        }
        let password_hash: Option<String> = db
            .query_row(
                "SELECT password_hash FROM auth_accounts WHERE id=?1 AND disabled=0",
                [account],
                |row| row.get(0),
            )
            .optional()
            .map_err(crate::db_error)?;
        let totp = active(db, account)?;
        let (Some(password_hash), Some(totp)) = (password_hash, totp) else {
            end(db)?;
            return Ok(challenge_expired());
        };
        if !constant_eq(&hash(&password_hash), &digest) {
            end(db)?;
            return Ok(challenge_expired());
        }
        if let Err((_, retry)) = super::lockout::check(db, &account_bucket(account)) {
            return Ok(Reply::locked(retry.unwrap_or(super::lockout::FAIL_WINDOW_SECS)));
        }
        match check_active(db, app, account, &totp, &code)? {
            Check::Unavailable(reply) => Ok(reply),
            Check::Rejected => {
                record_failure(db, &account_bucket(account))?;
                event(db, "totp_rejected", Some(account))?;
                if failures + 1 >= MAX_CODE_FAILURES {
                    end(db)?;
                    return Ok(Reply::fail(
                        StatusCode::UNAUTHORIZED,
                        "totp_attempts_exhausted",
                        "Too many incorrect codes. Sign in again.",
                    ));
                }
                db.execute(
                    "UPDATE auth_totp_challenges SET failures=failures+1 WHERE token_hash=?1",
                    [&token_hash],
                )
                .map_err(crate::db_error)?;
                Ok(incorrect(StatusCode::UNAUTHORIZED)
                    .with("attempts_left", json!(MAX_CODE_FAILURES - failures - 1)))
            }
            Check::Accepted => {
                end(db)?;
                super::lockout::clear(db, &account_bucket(account))?;
                event(db, "login", Some(account))?;
                let native = kind == "device";
                let (out, cookies) = session_from(
                    db,
                    account,
                    None,
                    if native { "device" } else { "browser" },
                    &device_name,
                    if native { Some("native") } else { None },
                    installation.as_deref(),
                )?;
                Ok(Reply::signed_in(out, cookies))
            }
        }
    })
    .await
}
