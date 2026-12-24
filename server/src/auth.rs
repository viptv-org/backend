use super::*;
mod account_actions;
mod account_identity;
mod actions;
mod avatars;
mod device_actions;
mod device_pairing;
mod handlers;
mod installations;
pub(crate) mod lockout;
mod middleware;
pub(crate) mod passkeys;
mod passkeys_crypto;
#[cfg(test)]
mod lockout_tests;
#[cfg(test)]
mod passkeys_tests;
mod principal;
mod profiles_actions;
mod renewal;
#[cfg(test)]
mod registration_tests;
mod schema;
mod security;
mod server_settings;
mod session_activity;
#[cfg(test)]
mod account_tests;
#[cfg(test)]
mod identity_tests;
#[cfg(test)]
mod tests;
mod tokens;
mod totp;
#[cfg(test)]
mod totp_tests;

pub use middleware::{authenticate, router, router_with_auth};
pub use principal::Principal;
pub use schema::init;
pub use session_activity::{devices_report, devices_report_read_only};
pub(crate) use session_activity::record_session_request;
pub use tokens::create_owner_offline;

pub(crate) use account_actions::delete_account;
pub(crate) use actions::{action, boot_cookie_headers, dispatch_prepared, refresh_for_boot};
pub(crate) use avatars::{
    avatar_catalog_json, avatar_choice, avatar_image, avatar_style, primary_profile, profile_json,
    selected_avatar_seed, validate_profile_payload,
};
pub(crate) use device_actions::dispatch_devices;
pub(crate) use server_settings::{registration_enabled, server_id, server_settings, update_server_settings};
pub(crate) use device_pairing::device_qr;
pub(crate) use handlers::{account_capabilities, info, manages_own_account, remove, status};
pub(crate) use installations::{clean_name, MAX_DEVICE_NAME};
pub(crate) use middleware::{
    auth_error, auth_error_with_retry, bearer, canonical_origin, constant_eq, cookie,
    csrf_for_session, device_origin, device_path, forbidden, issue_csrf, origin, parse_origin,
    required_origins, unauthorized, VerifiedAuthContext,
};
pub(crate) use profiles_actions::{
    create_profile, dispatch_profiles, list_profiles, update_profile,
};
pub(crate) use renewal::{limit_renewals, successor_used};
pub(crate) use schema::{
    hash, now, token, ACCESS, DEVICE_EXPIRY, MAX_APPROVED_PAIRINGS_PER_ACCOUNT,
    MAX_AUTH_BUCKETS, MAX_MEMBER_SESSIONS, MAX_PAIRINGS, MAX_PENDING_PAIRINGS, MAX_PROFILES,
    MAX_REFRESH_TOMBSTONES, MAX_REFRESH_TOMBSTONES_PER_ACCOUNT, MAX_REFRESH_TOMBSTONES_PER_FAMILY,
    MAX_SESSIONS, MAX_SESSIONS_PER_ACCOUNT, PAIRING_TOMBSTONE_SECS, REFRESH,
};
pub(crate) use tokens::{
    acquire_auth_cpu, canonical, endpoint_global_limit, event, field, hash_password, identifier,
    login_snapshot, pairing_code, prepare_auth, rate, refresh_expiry, response, retry_after,
    seed_cinemeta, session_from, username, PreparedAuth, auth_cpu_gate,
};

#[cfg(test)]
pub(crate) use actions::dispatch;
#[cfg(test)]
pub(crate) use tokens::session;
#[cfg(test)]
pub(crate) use tokens::create_owner;
#[cfg(test)]
pub(crate) use avatars::{avatar_catalog, avatar_path, default_avatar, AVATAR_IMAGES};
#[cfg(test)]
use axum::http::{HeaderMap, HeaderValue, Method};
#[cfg(test)]
pub(crate) use middleware::{check_device_origin, check_origin, public};
