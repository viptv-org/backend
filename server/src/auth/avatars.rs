use super::*;
use viptv_engine::profile::DEFAULT_AVATAR_STYLE;

include!(concat!(env!("OUT_DIR"), "/avatar_images.rs"));

#[derive(Deserialize)]
pub(crate) struct AvatarWorld {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) count: u16,
    pub(crate) generated: bool,
}
#[derive(Deserialize)]
pub(crate) struct AvatarCatalog {
    pub(crate) version: u32,
    pub(crate) worlds: Vec<AvatarWorld>,
}
pub(crate) fn avatar_catalog() -> &'static AvatarCatalog {
    static CATALOG: std::sync::OnceLock<AvatarCatalog> = std::sync::OnceLock::new();
    CATALOG.get_or_init(|| {
        serde_json::from_str(include_str!("../../assets/avatars/catalog.json"))
            .expect("bundled avatar catalog")
    })
}
pub(crate) fn avatar_catalog_json() -> Value {
    let catalog = avatar_catalog();
    json!({
        "version":catalog.version,
        "worlds":catalog.worlds.iter().map(|world| json!({"id":world.id,"name":world.name,"count":world.count})).collect::<Vec<_>>()
    })
}
fn world(style: &str) -> Option<&'static AvatarWorld> {
    avatar_catalog().worlds.iter().find(|world| world.id == style)
}
pub(crate) fn default_avatar() -> (&'static str, u16) {
    let world = avatar_catalog()
        .worlds
        .iter()
        .find(|world| world.generated)
        .expect("catalog has a generated world");
    (&world.id, 1)
}
pub(crate) fn avatar_path(style: &str, choice: u16) -> String {
    format!("/api/avatars/{}/{style}-{choice}.png", avatar_catalog().version)
}
pub(crate) async fn avatar_image(Path((version, file)): Path<(String, String)>) -> Response {
    let current = version == avatar_catalog().version.to_string();
    let Some(bytes) = AVATAR_IMAGES
        .binary_search_by(|(name, _)| (*name).cmp(file.as_str()))
        .ok()
        .filter(|_| current)
        .map(|index| AVATAR_IMAGES[index].1)
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    (
        [
            (header::CONTENT_TYPE, "image/png"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
            (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
        ],
        bytes,
    )
        .into_response()
}

pub(crate) fn avatar_style(value: Option<&str>) -> Result<&str, ApiError> {
    let style = value.unwrap_or(DEFAULT_AVATAR_STYLE);
    if world(style).is_some() {
        Ok(style)
    } else {
        Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Unsupported avatar style".into(),
        ))
    }
}
fn avatar_url(style: &str, seed: &str) -> String {
    match avatar_choice(style, seed) {
        Some(choice) => avatar_path(style, choice as u16),
        None => {
            let (style, choice) = default_avatar();
            avatar_path(style, choice)
        }
    }
}
fn is_catalog_choice(style: &str, choice: u64) -> bool {
    world(style).is_some_and(|world| (1..=u64::from(world.count)).contains(&choice))
}
fn seed_choice(style: &str, seed: &str) -> Option<u64> {
    seed.strip_prefix(&format!("viptv-{style}-"))
        .and_then(|id| id.parse::<u64>().ok())
}
pub(crate) fn selected_avatar_seed(
    value: &Value,
    style: &str,
    fallback: String,
) -> Result<String, ApiError> {
    if let Some(choice) = value.get("avatar_choice").and_then(Value::as_u64) {
        if !is_catalog_choice(style, choice) {
            return Err("Invalid avatar_choice".into());
        }
        return Ok(format!("viptv-{style}-{choice}"));
    }
    let bundled = world(style).is_some_and(|world| !world.generated);
    match seed_choice(style, &fallback) {
        Some(choice) if is_catalog_choice(style, choice) => Ok(format!("viptv-{style}-{choice}")),
        Some(_) => Ok(fallback),
        None if bundled => Ok(format!("viptv-{style}-1")),
        None => Ok(fallback),
    }
}
pub(crate) fn avatar_choice(style: &str, seed: &str) -> Option<u64> {
    seed_choice(style, seed).filter(|id| is_catalog_choice(style, *id))
}
pub(crate) fn profile_json(id: i64, name: &str, style: &str, seed: &str, complete: bool) -> Value {
    json!({
        "id":id.to_string(),
        "name":name,
        "avatar_style":style,
        "avatar_choice":avatar_choice(style,seed),
        "avatar_url":avatar_url(style,seed),
        "setup_complete":complete
    })
}
pub(crate) fn validate_profile_payload(
    value: &Value,
    update: bool,
    current_style: Option<&str>,
) -> Result<(), ApiError> {
    let object = value.as_object().ok_or("Invalid profile")?;
    if object.keys().any(|key| {
        !matches!(
            key.as_str(),
            "name" | "avatar_style" | "avatar_choice" | "setup_complete"
        )
    }) {
        return Err("Unknown profile field".into());
    }
    if update && object.is_empty() {
        return Err("Empty profile update".into());
    }
    if !update && !object.contains_key("name") {
        return Err("Missing name".into());
    }
    if !update && object.contains_key("setup_complete") {
        return Err("setup_complete is only valid when updating an imported profile".into());
    }
    if let Some(name) = object.get("name") {
        let name = name.as_str().ok_or("Invalid name")?;
        if name.trim().is_empty() || name.len() > 80 {
            return Err("Invalid name".into());
        }
    }
    let style = match object.get("avatar_style") {
        Some(style) => avatar_style(Some(style.as_str().ok_or("Invalid avatar_style")?)),
        None => Ok(current_style.unwrap_or(DEFAULT_AVATAR_STYLE)),
    }?;
    if let Some(choice) = object.get("avatar_choice") {
        let choice = choice.as_u64().ok_or("Invalid avatar_choice")?;
        if !is_catalog_choice(style, choice) {
            return Err("Invalid avatar_choice".into());
        }
    }
    if let Some(complete) = object.get("setup_complete") {
        if complete != &Value::Bool(true) {
            return Err("Invalid setup_complete".into());
        }
    }
    Ok(())
}
pub(crate) fn primary_profile(db: &Connection, account: i64) -> Result<Option<i64>, ApiError> {
    db.query_row(
        "SELECT min(profile_id) FROM profile_owners WHERE account_id=?1",
        [account],
        |r| r.get(0),
    )
    .map_err(crate::db_error)
}
