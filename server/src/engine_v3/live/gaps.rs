use super::*;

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
