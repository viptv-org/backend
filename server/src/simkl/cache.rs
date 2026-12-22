use super::*;

type Entry = tokio::sync::Mutex<Option<(Instant, Arc<Value>)>>;
pub(super) type Cache = tokio::sync::Mutex<HashMap<String, Arc<Entry>>>;

impl Service {
    pub(crate) async fn public_document(&self, path: &str) -> Result<Arc<Value>, ApiError> {
        let kind = public_gate::endpoint_kind(path);
        if self
            .public_gate
            .paused(kind, tokio::time::Instant::now())
        {
            return Err(public_gate::paused_error());
        }
        match self.metadata_document(path, || Ok(())).await {
            Ok(document) => Ok(document),
            Err(error) => {
                if let Some(reason) = public_gate::refusal_reason(&error) {
                    self.public_gate
                        .refuse(kind, tokio::time::Instant::now(), reason);
                }
                Err(error)
            }
        }
    }

    pub(crate) async fn forget_document(&self, path: &str) {
        let mut cache = self.metadata.lock().await;
        cache.remove(path);
    }

    pub(super) async fn metadata_document(
        &self,
        path: &str,
        check: impl FnOnce() -> Result<(), ApiError>,
    ) -> Result<Arc<Value>, ApiError> {
        let entry = {
            let mut cache = self.metadata.lock().await;
            if cache.len() >= 256 && !cache.contains_key(path) {
                cache.retain(|_, entry| Arc::strong_count(entry) > 1);
                if cache.len() >= 256 {
                    return Err(ApiError(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "Simkl metadata is busy".into(),
                    ));
                }
            }
            cache.entry(path.to_owned()).or_default().clone()
        };
        let mut cached = entry.lock().await;
        if let Some((_, value)) = cached
            .as_ref()
            .filter(|(created, _)| created.elapsed() < Duration::from_secs(3600))
        {
            return Ok(value.clone());
        }
        let value = Arc::new(self.request_checked(path, None, None, check).await?);
        *cached = Some((Instant::now(), value.clone()));
        Ok(value)
    }
}

pub(super) async fn metadata(
    app: &App,
    profile: i64,
    access: &store::Credential,
    path: &str,
) -> Result<Arc<Value>, ApiError> {
    store::validate(app, profile, access)?;
    let value = app
        .simkl
        .metadata_document(path, || store::validate(app, profile, access))
        .await;
    let value = match value {
        Err(error) if authorization_required(&error) && access.token.is_some() => {
            Arc::new(store::request(app, profile, access, path, None).await?)
        }
        result => result?,
    };
    store::validate(app, profile, access)?;
    Ok(value)
}

pub(super) async fn cached_title(
    app: &App,
    category: &str,
    id: u64,
) -> Option<viptv_engine::presentation::Card> {
    let endpoint = if category == "movie" {
        "movies"
    } else {
        category
    };
    let entry = app
        .simkl
        .metadata
        .lock()
        .await
        .get(&format!("/{endpoint}/{id}?extended=full"))?
        .clone();
    let cached = entry.try_lock().ok()?;
    let (_, value) = cached
        .as_ref()
        .filter(|(created, _)| created.elapsed() < Duration::from_secs(3600))?;
    if super::json_id(value) != Some(id) {
        return None;
    }
    super::projection::card(value, category).ok()
}
