use super::*;
const RETRY: Duration = Duration::from_secs(10);
const ENTRIES: usize = 1024;
const LIVE_URL_ENTRIES: usize = 8192;
const BYTES: usize = 96 * 1024 * 1024;
const UPSTREAM: usize = 24;
const PER_HOST: usize = 16;
#[derive(Clone)]
pub(super) struct Asset {
    pub bytes: Arc<[u8]>,
    pub content_type: &'static str,
    pub etag: String,
    pub missing: bool,
}
#[derive(Default)]
struct Cached {
    at: Option<Instant>,
    value: Option<Result<Asset, ()>>,
}
#[derive(Default)]
struct Records {
    entries: HashMap<descriptor::Image, Arc<tokio::sync::Mutex<Cached>>>,
    bytes: usize,
}
pub(crate) struct Service {
    records: tokio::sync::Mutex<Records>,
    limit: tokio::sync::Semaphore,
    live_limit: tokio::sync::Semaphore,
    hosts: HashMap<&'static str, tokio::sync::Semaphore>,
    live_urls: std::sync::Mutex<HashMap<String, String>>,
    #[cfg(test)]
    upstream: std::sync::Mutex<Option<url::Url>>,
}
impl Service {
    pub(crate) fn new() -> Self {
        Self {
            records: Default::default(),
            limit: tokio::sync::Semaphore::new(UPSTREAM),
            live_limit: tokio::sync::Semaphore::new(PER_HOST),
            hosts: ["simkl.in", "images.metahub.space"]
                .into_iter()
                .map(|host| (host, tokio::sync::Semaphore::new(PER_HOST)))
                .collect(),
            live_urls: Default::default(),
            #[cfg(test)]
            upstream: Default::default(),
        }
    }
    pub(super) fn register_live_url(&self, raw: &str) -> Option<String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.len() > 2048 {
            return None;
        }
        let parsed = url::Url::parse(trimmed).ok()?;
        if !matches!(parsed.scheme(), "http" | "https")
            || parsed.host().is_none()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
        {
            return None;
        }
        let hex = format!("{:x}", Sha256::digest(trimmed.as_bytes()));
        let digest = hex[..32].to_owned();
        let mut urls = self.live_urls.lock().unwrap();
        if urls.len() >= LIVE_URL_ENTRIES && !urls.contains_key(&digest) {
            let drop_count = urls.len() / 2;
            let keys: Vec<String> = urls.keys().take(drop_count).cloned().collect();
            for key in keys {
                urls.remove(&key);
            }
        }
        urls.entry(digest.clone()).or_insert_with(|| trimmed.to_owned());
        Some(format!("/api/images/live/{digest}"))
    }
    fn lookup_live_url(&self, digest: &str) -> Option<String> {
        if digest.len() != 32 || !digest.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return None;
        }
        self.live_urls.lock().unwrap().get(digest).cloned()
    }
    pub(super) async fn load_live(&self, digest: &str) -> Result<Asset, ApiError> {
        let raw = self
            .lookup_live_url(digest)
            .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Image not found".into()))?;
        let target = url::Url::parse(&raw)
            .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "Invalid image reference".into()))?;
        #[cfg(test)]
        let allow_loopback = self.upstream.lock().unwrap().is_some();
        #[cfg(not(test))]
        let allow_loopback = false;
        let image = descriptor::Image {
            folder: "live".into(),
            asset: digest.to_owned(),
        };
        tokio::time::timeout(
            Duration::from_secs(8),
            self.fetch_live_inner(image, target, allow_loopback),
        )
        .await
        .map_err(|_| {
            ApiError(
                StatusCode::SERVICE_UNAVAILABLE,
                "Image request exceeded its deadline".into(),
            )
        })?
    }
    async fn fetch_live_inner(
        &self,
        image: descriptor::Image,
        target: url::Url,
        allow_loopback: bool,
    ) -> Result<Asset, ApiError> {
        let entry = {
            let mut records = self.records.lock().await;
            if !records.entries.contains_key(&image) {
                Self::evict(&mut records, 0);
            }
            records.entries.entry(image.clone()).or_default().clone()
        };
        let mut cached = entry.lock().await;
        if let Some(value) = cached.value.as_ref().filter(|value| {
            cached.at.is_some_and(|at| {
                at.elapsed() < if value.is_ok() { MAX_AGE } else { RETRY }
            })
        }) {
            return value
                .clone()
                .map_err(|_| ApiError(StatusCode::BAD_GATEWAY, "Image is unavailable".into()));
        }
        let previous = cached
            .value
            .as_ref()
            .and_then(|value| value.as_ref().ok())
            .map_or(0, |asset| asset.bytes.len());
        let result = async {
            let _host = self.live_limit.acquire().await.map_err(|_| ())?;
            let _permit = self.limit.acquire().await.map_err(|_| ())?;
            let started = Instant::now();
            let bytes = tokio::time::timeout(
                Duration::from_secs(4),
                crate::source_http::bytes(
                    target,
                    2 * 1024 * 1024,
                    Duration::from_secs(4),
                    allow_loopback,
                    true,
                ),
            )
            .await
            .map_err(|_| {
                tracing::warn!(
                    image_folder = "live",
                    failure_class = "deadline",
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "Live channel image fetch failed"
                );
            })?
            .map_err(|failure| {
                tracing::warn!(
                    image_folder = "live",
                    failure_class = failure.provider_code(),
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "Live channel image fetch failed"
                );
            })?;
            let content_type = signature(&bytes).ok_or_else(|| {
                tracing::warn!(
                    image_folder = "live",
                    failure_class = "image_signature",
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "Live channel image fetch failed"
                );
            })?;
            Ok(Asset {
                bytes: Arc::from(bytes.as_slice()),
                content_type,
                etag: format!("\"{:x}\"", Sha256::digest(&bytes)),
                missing: false,
            })
        }
        .await;
        let size = result.as_ref().map_or(0, |asset: &Asset| asset.bytes.len());
        let cacheable = {
            let mut records = self.records.lock().await;
            records.bytes = records.bytes.saturating_sub(previous);
            Self::evict(&mut records, size);
            let fits = records.bytes.saturating_add(size) <= BYTES;
            if fits {
                records.bytes = records.bytes.saturating_add(size);
            }
            fits
        };
        cached.at = Some(Instant::now());
        cached.value = cacheable.then(|| result.clone());
        result.map_err(|_| ApiError(StatusCode::BAD_GATEWAY, "Image is unavailable".into()))
    }
    #[cfg(test)]
    pub(super) fn deliver_from(&self, base: url::Url) {
        *self.upstream.lock().unwrap() = Some(base);
    }
    #[cfg(test)]
    pub(super) async fn expire(&self) {
        let entries = self
            .records
            .lock()
            .await
            .entries
            .values()
            .cloned()
            .collect::<Vec<_>>();
        for entry in entries {
            entry.lock().await.at = None;
        }
    }
    pub(super) async fn load(&self, image: descriptor::Image) -> Result<Asset, ApiError> {
        #[cfg(test)]
        let fixture = self
            .upstream
            .lock()
            .unwrap()
            .as_ref()
            .map(|base| base.join(&format!("{}/{}", image.folder, image.asset)).unwrap());
        #[cfg(not(test))]
        let fixture = None;
        self.fetch(image, fixture).await
    }
    async fn fetch(
        &self,
        image: descriptor::Image,
        fixture: Option<url::Url>,
    ) -> Result<Asset, ApiError> {
        tokio::time::timeout(Duration::from_secs(8), self.fetch_inner(image, fixture))
            .await
            .map_err(|_| {
                ApiError(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Image request exceeded its deadline".into(),
                )
            })?
    }
    async fn fetch_inner(
        &self,
        image: descriptor::Image,
        fixture: Option<url::Url>,
    ) -> Result<Asset, ApiError> {
        let entry = {
            let mut records = self.records.lock().await;
            if !records.entries.contains_key(&image) {
                Self::evict(&mut records, 0);
            }
            records.entries.entry(image.clone()).or_default().clone()
        };
        let mut cached = entry.lock().await;
        if let Some(value) = cached.value.as_ref().filter(|value| {
            cached.at.is_some_and(|at| {
                at.elapsed() < if value.is_ok() { MAX_AGE } else { RETRY }
            })
        }) {
            return value
                .clone()
                .map_err(|_| ApiError(StatusCode::BAD_GATEWAY, "Image is unavailable".into()));
        }
        let previous = cached
            .value
            .as_ref()
            .and_then(|value| value.as_ref().ok())
            .map_or(0, |asset| asset.bytes.len());
        let result = async {
            let _host = self.hosts[image.host()].acquire().await.map_err(|_| ())?;
            let _permit = self.limit.acquire().await.map_err(|_| ())?;
            let target = fixture
                .clone()
                .unwrap_or_else(|| url::Url::parse(&image.direct()).unwrap());
            let started = Instant::now();
            let bytes = tokio::time::timeout(
                Duration::from_secs(3),
                crate::source_http::bytes(
                    target,
                    2 * 1024 * 1024,
                    Duration::from_secs(3),
                    fixture.is_some(),
                    image.folder == "clearlogo",
                ),
            )
            .await
            .map_err(|_| {tracing::warn!(image_folder=%image.folder,failure_class="deadline",elapsed_ms=started.elapsed().as_millis() as u64,"Public image fetch failed");()})?
            .map_err(|failure| {tracing::warn!(image_folder=%image.folder,failure_class=failure.provider_code(),elapsed_ms=started.elapsed().as_millis() as u64,"Public image fetch failed");()})?;
            if image.folder == "clearlogo" {
                let (source_digest, normalized) = tokio::task::spawn_blocking(move || {
                    let source_digest = Sha256::digest(&bytes);
                    let normalized = super::clearlogo::normalize(&bytes)?;
                    Ok::<_, ()>((source_digest, normalized))
                }).await.map_err(|_| ())??;
                return match normalized {
                    Some(bytes) => {
                        let bytes = zeroize::Zeroizing::new(bytes);
                        let content_type = signature(&bytes).ok_or_else(|| {tracing::warn!(image_folder=%image.folder,failure_class="image_signature",elapsed_ms=started.elapsed().as_millis() as u64,"Public image fetch failed");()})?;
                        Ok(Asset { bytes: Arc::from(bytes.as_slice()), content_type, etag: format!("\"{:x}\"", Sha256::digest(&bytes)), missing: false })
                    }
                    None => {
                        let mut etag = Sha256::new();
                        etag.update(b"viptv-title-logo-text");
                        etag.update(source_digest);
                        Ok(Asset { bytes: Arc::from(&[][..]), content_type: "image/png", etag: format!("\"{:x}\"", etag.finalize()), missing: true })
                    }
                };
            }
            let content_type = signature(&bytes).ok_or_else(|| {tracing::warn!(image_folder=%image.folder,failure_class="image_signature",elapsed_ms=started.elapsed().as_millis() as u64,"Public image fetch failed");()})?;
            Ok(Asset {
                bytes: Arc::from(bytes.as_slice()),
                content_type,
                etag: format!("\"{:x}\"", Sha256::digest(&bytes)),
                missing: false,
            })
        }
        .await;
        let size = result.as_ref().map_or(0, |asset: &Asset| asset.bytes.len());
        let cacheable = {
            let mut records = self.records.lock().await;
            records.bytes = records.bytes.saturating_sub(previous);
            Self::evict(&mut records, size);
            let fits = records.bytes.saturating_add(size) <= BYTES;
            if fits {
                records.bytes = records.bytes.saturating_add(size);
            }
            fits
        };
        cached.at = Some(Instant::now());
        cached.value = cacheable.then(|| result.clone());
        result.map_err(|_| ApiError(StatusCode::BAD_GATEWAY, "Image is unavailable".into()))
    }
    fn evict(records: &mut Records, needed: usize) {
        if records.entries.len() < ENTRIES && records.bytes.saturating_add(needed) <= BYTES {
            return;
        }
        let idle = records
            .entries
            .iter()
            .filter(|(_, entry)| Arc::strong_count(entry) == 1)
            .map(|(key, _)| key.clone())
            .collect::<Vec<_>>();
        for key in idle {
            if let Some(entry) = records.entries.remove(&key) {
                if let Ok(cached) = entry.try_lock() {
                    records.bytes = records.bytes.saturating_sub(
                        cached
                            .value
                            .as_ref()
                            .and_then(|v| v.as_ref().ok())
                            .map_or(0, |asset| asset.bytes.len()),
                    );
                }
            }
            if records.entries.len() < ENTRIES && records.bytes.saturating_add(needed) <= BYTES {
                break;
            }
        }
    }
}
fn signature(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Some("image/jpeg")
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else {
        None
    }
}
#[cfg(test)]
#[path = "cache_tests.rs"]
mod tests;
