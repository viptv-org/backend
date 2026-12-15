use super::*;
use crate::secret_store::Vault;

pub(crate) const HOST: &str = "v3-cinemeta.strem.io";
pub(crate) const ORIGIN: &str = "https://v3-cinemeta.strem.io";
pub(crate) const MANIFEST_URL: &str = "https://v3-cinemeta.strem.io/manifest.json";

pub(crate) fn manifest() -> Value {
    json!({
        "id": "com.linvo.cinemeta",
        "version": "3.0.0",
        "name": "Cinemeta",
        "description": "The official addon for movie and series catalogs",
        "resources": ["catalog", "meta"],
        "types": ["movie", "series"],
        "idPrefixes": ["tt"],
        "catalogs": [
            {"type": "movie", "id": "top", "name": "Popular movies", "extra": [{"name": "search"}, {"name": "skip"}]},
            {"type": "series", "id": "top", "name": "Popular series", "extra": [{"name": "search"}, {"name": "skip"}]}
        ]
    })
}

pub(crate) fn seed(db: &Connection, vault: Option<&Vault>, account: i64) -> Result<(), &'static str> {
    let Some(vault) = vault else {
        return Ok(());
    };
    let current = credentials_v2::snapshot(db, vault, account, MANIFEST_URL)?;
    if current.is_some() {
        return Ok(());
    }
    credentials_v2::store_checked_tx(db, vault, account, MANIFEST_URL, &manifest(), &current)
        .map(|_| ())
}
