use super::*;
use axum::http::HeaderMap;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use webauthn_rs::prelude::{
    CreationChallengeResponse, Credential, CredentialID, Passkey, RegisterPublicKeyCredential, Url,
    Webauthn, WebauthnBuilder,
};

pub(crate) const MAX_PASSKEYS_PER_ACCOUNT: i64 = 20;
pub(crate) const CHALLENGE_TTL_SECS: i64 = 300;
pub(crate) const MAX_WEBAUTHN_CHALLENGES: i64 = 1024;
pub(crate) const STEP_UP_TTL_SECS: i64 = 300;
pub(crate) const MAX_PASSKEY_NAME_CHARS: usize = 64;
pub(crate) const DEFAULT_PASSKEY_NAME: &str = "Passkey";

pub(crate) const CHALLENGE_KIND_REGISTER: &str = "register";
pub(crate) const CHALLENGE_KIND_LOGIN_DISCOVERABLE: &str = "login_discoverable";
pub(crate) const CHALLENGE_KIND_LOGIN_HINTED: &str = "login_hinted";
pub(crate) const CHALLENGE_KIND_STEP_UP: &str = "step_up";

pub(crate) struct ConsumedChallenge {
    pub(crate) kind: String,
    pub(crate) account_id: Option<i64>,
    pub(crate) state_json: String,
}

fn webauthn_not_configured() -> ApiError {
    ApiError(
        StatusCode::INTERNAL_SERVER_ERROR,
        MSG_WEBAUTHN_NOT_CONFIGURED.into(),
    )
}

pub(crate) fn invalid_passkey_name() -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, MSG_INVALID_PASSKEY_NAME.into())
}

pub(crate) fn encode_cred_id(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

pub(crate) fn decode_cred_id(encoded: &str) -> Result<CredentialID, ApiError> {
    let raw = URL_SAFE_NO_PAD
        .decode(encoded.as_bytes())
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "Corrupt passkey credential".into()))?;
    Ok(CredentialID::from(raw))
}

pub(crate) fn validate_passkey_name(raw: &str) -> Result<String, ApiError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > MAX_PASSKEY_NAME_CHARS
        || trimmed.len() > 256
        || trimmed.chars().any(char::is_control)
    {
        return Err(invalid_passkey_name());
    }
    Ok(trimmed.to_owned())
}

pub(crate) fn optional_passkey_name(v: &Value) -> Result<String, ApiError> {
    match v.get("name") {
        None | Some(Value::Null) => Ok(DEFAULT_PASSKEY_NAME.to_owned()),
        Some(Value::String(raw)) => {
            if raw.trim().is_empty() {
                Ok(DEFAULT_PASSKEY_NAME.to_owned())
            } else {
                validate_passkey_name(raw)
            }
        }
        Some(_) => Err(invalid_passkey_name()),
    }
}

fn parse_extra_webauthn_origin(raw: &str) -> Result<Url, ApiError> {
    let trimmed = raw.trim();
    if let Some(hash_part) = trimmed.strip_prefix("android:apk-key-hash:") {
        if hash_part.is_empty()
            || !hash_part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'='))
        {
            return Err(webauthn_not_configured());
        }
        return Url::parse(trimmed).map_err(|_| webauthn_not_configured());
    }
    parse_origin(trimmed).map_err(|_| webauthn_not_configured())
}

fn is_valid_rp_id(rp_id: &str) -> bool {
    if rp_id.is_empty() || rp_id.len() > 253 || rp_id.starts_with('.') || rp_id.ends_with('.') {
        return false;
    }
    if rp_id.parse::<std::net::IpAddr>().is_ok() {
        return false;
    }
    rp_id.split('.').all(|label| {
        !label.is_empty()
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    })
}

fn domain_matches_rp_id(domain: &str, rp_id: &str) -> bool {
    domain == rp_id || domain.ends_with(&format!(".{rp_id}"))
}

pub(crate) fn build_webauthn(
    auth_origins: &[Url],
    rp_id_override: Option<&str>,
    rp_name_override: Option<&str>,
    extra_origins: &[&str],
    request_host: Option<&str>,
) -> Result<Webauthn, ApiError> {
    let mut origins: Vec<Url> = auth_origins.to_vec();
    if origins.is_empty() {
        if !cfg!(debug_assertions) {
            return Err(webauthn_not_configured());
        }
        let host = request_host
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .ok_or_else(webauthn_not_configured)?;
        let inferred = parse_origin(&format!("https://{host}"))
            .map_err(|_| webauthn_not_configured())?;
        origins.push(inferred);
    }
    for raw in extra_origins {
        let parsed = parse_extra_webauthn_origin(raw)?;
        if !origins.iter().any(|existing| existing == &parsed) {
            origins.push(parsed);
        }
    }
    let primary = origins.first().ok_or_else(webauthn_not_configured)?.clone();
    let rp_id = match rp_id_override.map(str::trim).filter(|v| !v.is_empty()) {
        Some(custom) => custom.to_ascii_lowercase(),
        None => primary
            .domain()
            .ok_or_else(webauthn_not_configured)?
            .to_ascii_lowercase(),
    };
    if !is_valid_rp_id(&rp_id) {
        return Err(webauthn_not_configured());
    }
    for allowed in &origins {
        if allowed.scheme() == "https" {
            let domain = allowed
                .domain()
                .ok_or_else(webauthn_not_configured)?
                .to_ascii_lowercase();
            if !domain_matches_rp_id(&domain, &rp_id) {
                return Err(webauthn_not_configured());
            }
        }
    }
    let rp_name = rp_name_override
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or("VIPTV");
    let mut builder = WebauthnBuilder::new(&rp_id, &primary)
        .map_err(|_| webauthn_not_configured())?
        .rp_name(rp_name);
    for extra in origins.iter().skip(1) {
        builder = builder.append_allowed_origin(extra);
    }
    builder.build().map_err(|_| webauthn_not_configured())
}

fn read_optional_env(key: &str) -> Result<Option<String>, ApiError> {
    match std::env::var(key) {
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(_) => Err(webauthn_not_configured()),
    }
}

pub(crate) fn configured_webauthn(app: &App, headers: &HeaderMap) -> Result<Webauthn, ApiError> {
    let auth_origins = required_origins().map_err(|_| webauthn_not_configured())?;
    let rp_id_override = read_optional_env("VIPTV_WEBAUTHN_RP_ID")?;
    let rp_name_override = read_optional_env("VIPTV_WEBAUTHN_RP_NAME")?;
    let extra_raw = read_optional_env("VIPTV_WEBAUTHN_ORIGINS")?;
    let app_origins = app
        .android_app
        .as_deref()
        .map(android_links::AndroidApp::passkey_origins)
        .unwrap_or_default();
    let extra_list: Vec<&str> = extra_raw
        .as_deref()
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .chain(app_origins.iter().map(String::as_str))
        .collect();
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok());
    build_webauthn(
        &auth_origins,
        rp_id_override.as_deref(),
        rp_name_override.as_deref(),
        &extra_list,
        host,
    )
}

pub(crate) fn discoverable_creation_public_key(
    ccr: &CreationChallengeResponse,
) -> Result<Value, ApiError> {
    // webauthn-rs defaults start_passkey_registration to residentKey=discouraged;
    // discoverable passwordless login requires resident keys with user verification.
    let mut public_key = serde_json::to_value(&ccr.public_key).map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to serialize registration options".into(),
        )
    })?;
    let selection = public_key
        .as_object_mut()
        .ok_or_else(|| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to serialize registration options".into(),
            )
        })?
        .entry("authenticatorSelection")
        .or_insert_with(|| json!({}));
    if let Some(map) = selection.as_object_mut() {
        map.insert("requireResidentKey".into(), json!(true));
        map.insert("residentKey".into(), json!("required"));
        map.insert("userVerification".into(), json!("required"));
    }
    Ok(public_key)
}

pub(crate) fn extract_passkey_metadata(
    passkey: &Passkey,
    reg: Option<&RegisterPublicKeyCredential>,
) -> (bool, Vec<String>) {
    let cred: Credential = passkey.clone().into();
    let transports_source = cred
        .transports
        .as_ref()
        .or_else(|| reg.and_then(|r| r.response.transports.as_ref()));
    let transports = transports_source
        .map(|list| {
            list.iter()
                .filter_map(|item| {
                    serde_json::to_value(item)
                        .ok()
                        .and_then(|v| v.as_str().map(str::to_owned))
                })
                .collect()
        })
        .unwrap_or_default();
    (cred.backup_state, transports)
}

pub(crate) fn get_or_create_user_handle(db: &Connection, account_id: i64) -> Result<Uuid, ApiError> {
    if let Some(existing) = db
        .query_row(
            "SELECT user_handle FROM auth_passkey_users WHERE account_id=?1",
            [account_id],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(crate::db_error)?
    {
        return Uuid::parse_str(&existing).map_err(|_| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Corrupt passkey user handle".into(),
            )
        });
    }
    let handle = Uuid::new_v4();
    db.execute(
        "INSERT OR IGNORE INTO auth_passkey_users(account_id,user_handle) VALUES(?1,?2)",
        params![account_id, handle.to_string()],
    )
    .map_err(crate::db_error)?;
    let stored: String = db
        .query_row(
            "SELECT user_handle FROM auth_passkey_users WHERE account_id=?1",
            [account_id],
            |row| row.get(0),
        )
        .map_err(crate::db_error)?;
    Uuid::parse_str(&stored).map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Corrupt passkey user handle".into(),
        )
    })
}

pub(crate) fn store_challenge(
    db: &Connection,
    kind: &str,
    account_id: Option<i64>,
    session_id: Option<&str>,
    state_json: &str,
) -> Result<String, ApiError> {
    let ts = now();
    db.execute("DELETE FROM auth_webauthn_challenges WHERE expires_at<=?1", [ts])
        .map_err(crate::db_error)?;
    let count: i64 = db
        .query_row("SELECT count(*) FROM auth_webauthn_challenges", [], |row| {
            row.get(0)
        })
        .map_err(crate::db_error)?;
    if count >= MAX_WEBAUTHN_CHALLENGES {
        db.execute(
            "DELETE FROM auth_webauthn_challenges WHERE id IN(SELECT id FROM auth_webauthn_challenges ORDER BY expires_at,id LIMIT ?1)",
            [count - MAX_WEBAUTHN_CHALLENGES + 1],
        )
        .map_err(crate::db_error)?;
    }
    let id = token();
    db.execute(
        "INSERT INTO auth_webauthn_challenges(id,kind,account_id,session_id,state_json,expires_at) VALUES(?1,?2,?3,?4,?5,?6)",
        params![id, kind, account_id, session_id, state_json, ts + CHALLENGE_TTL_SECS],
    )
    .map_err(crate::db_error)?;
    Ok(id)
}

pub(crate) fn consume_challenge(
    db: &Connection,
    id: &str,
    allowed_kinds: &[&str],
    account_id: Option<i64>,
    session_id: Option<&str>,
    missing_status: StatusCode,
) -> Result<ConsumedChallenge, ApiError> {
    let row = db
        .query_row(
            "SELECT kind,account_id,session_id,state_json,expires_at FROM auth_webauthn_challenges WHERE id=?1",
            [id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<i64>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            },
        )
        .optional()
        .map_err(crate::db_error)?;
    let Some((kind, stored_account, stored_session, state_json, expires_at)) = row else {
        return Err(ApiError(missing_status, MSG_INVALID_CHALLENGE.into()));
    };
    if !allowed_kinds.contains(&kind.as_str()) {
        return Err(ApiError(missing_status, MSG_INVALID_CHALLENGE.into()));
    }
    if account_id.is_some() && stored_account != account_id {
        return Err(ApiError(missing_status, MSG_INVALID_CHALLENGE.into()));
    }
    if session_id.is_some() && stored_session.as_deref() != session_id {
        return Err(ApiError(missing_status, MSG_INVALID_CHALLENGE.into()));
    }
    db.execute("DELETE FROM auth_webauthn_challenges WHERE id=?1", [id])
        .map_err(crate::db_error)?;
    if expires_at <= now() {
        return Err(ApiError(StatusCode::GONE, MSG_CHALLENGE_EXPIRED.into()));
    }
    Ok(ConsumedChallenge {
        kind,
        account_id: stored_account,
        state_json,
    })
}
