use crate::{account_api::Error, source_http};
use std::{collections::BTreeMap, future::Future, time::Duration};
use url::Url;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SniffedContainer {
    Mp4,
    Matroska,
    Hls,
    Avi,
    Archive,
    Html,
    Unknown,
}

pub(crate) struct Destination {
    pub url: String,
    pub headers: BTreeMap<String, String>,
    pub size: Option<u64>,
    pub container: SniffedContainer,
}
pub(crate) struct Probe {
    slots: tokio::sync::Semaphore,
    #[cfg(test)]
    pub fixture_stub: bool,
    #[cfg(test)]
    pub fixture_containers: std::collections::HashMap<String, SniffedContainer>,
    #[cfg(test)]
    pub fixture_redirects: std::collections::HashMap<String, String>,
    #[cfg(test)]
    pub resolves: std::sync::atomic::AtomicUsize,
}
impl Default for Probe {
    fn default() -> Self {
        Self {
            slots: tokio::sync::Semaphore::new(32),
            #[cfg(test)]
            fixture_stub: false,
            #[cfg(test)]
            fixture_containers: std::collections::HashMap::new(),
            #[cfg(test)]
            fixture_redirects: std::collections::HashMap::new(),
            #[cfg(test)]
            resolves: Default::default(),
        }
    }
}
impl Probe {
    #[cfg(test)]
    pub(crate) fn protocol_fixture() -> Self {
        Self {
            fixture_stub: true,
            ..Self::default()
        }
    }
    #[cfg(test)]
    pub(crate) fn fixture_with_containers(
        containers: std::collections::HashMap<String, SniffedContainer>,
    ) -> Self {
        Self {
            fixture_stub: true,
            fixture_containers: containers,
            ..Self::default()
        }
    }
    #[cfg(test)]
    pub(crate) fn fixture_with_mapping(
        containers: std::collections::HashMap<String, SniffedContainer>,
        redirects: std::collections::HashMap<String, String>,
    ) -> Self {
        Self {
            fixture_stub: true,
            fixture_containers: containers,
            fixture_redirects: redirects,
            ..Self::default()
        }
    }

    pub async fn resolve<F, Fut>(
        &self,
        raw: &str,
        headers: &BTreeMap<String, String>,
        check: F,
    ) -> Result<Option<Destination>, Error>
    where
        F: Fn() -> Fut,
        Fut: Future<Output = Result<(), Error>>,
    {
        self.resolve_with_http(raw, headers, false, check).await
    }

    pub async fn resolve_with_http<F, Fut>(
        &self,
        raw: &str,
        headers: &BTreeMap<String, String>,
        allow_http: bool,
        check: F,
    ) -> Result<Option<Destination>, Error>
    where
        F: Fn() -> Fut,
        Fut: Future<Output = Result<(), Error>>,
    {
        #[cfg(test)]
        self.resolves.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        check().await?;
        #[cfg(test)]
        if self.fixture_stub {
            return Ok(Some(Destination {
                url: self
                    .fixture_redirects
                    .get(raw)
                    .cloned()
                    .unwrap_or_else(|| raw.into()),
                headers: headers.clone(),
                size: None,
                container: self
                    .fixture_containers
                    .get(raw)
                    .copied()
                    .unwrap_or(SniffedContainer::Unknown),
            }));
        }
        match tokio::time::timeout(Duration::from_secs(8), async {
            let _permit = self
                .slots
                .acquire()
                .await
                .map_err(|_| Error::Code("playback_capacity"))?;
            check().await?;
            inspect(raw, headers, allow_http, false, &check).await
        })
        .await
        {
            Ok(result) => result,
            Err(_) => {
                check().await?;
                Ok(None)
            }
        }
    }

    /// Validates a direct playback URL (syntax, scheme, and public DNS resolution)
    /// without opening an upstream media connection. Used for live streams so a
    /// server-side probe never consumes a provider's concurrent connection slot.
    pub async fn validate_direct_url<F, Fut>(
        &self,
        raw: &str,
        headers: &BTreeMap<String, String>,
        allow_http: bool,
        check: F,
    ) -> Result<Option<Destination>, Error>
    where
        F: Fn() -> Fut,
        Fut: Future<Output = Result<(), Error>>,
    {
        check().await?;
        #[cfg(test)]
        if self.fixture_stub {
            return Ok(Some(Destination {
                url: self
                    .fixture_redirects
                    .get(raw)
                    .cloned()
                    .unwrap_or_else(|| raw.into()),
                headers: headers.clone(),
                size: None,
                container: self
                    .fixture_containers
                    .get(raw)
                    .copied()
                    .unwrap_or(SniffedContainer::Unknown),
            }));
        }
        let Ok(target) = Url::parse(raw) else {
            return Ok(None);
        };
        if source_http::validate(&target, false).is_err()
            || (!allow_http && target.scheme() != "https")
        {
            return Ok(None);
        }
        let Some(host) = target.host_str().map(str::to_owned) else {
            return Ok(None);
        };
        let Some(port) = target.port_or_known_default() else {
            return Ok(None);
        };
        let addresses = tokio::time::timeout(
            Duration::from_secs(3),
            tokio::net::lookup_host((host.as_str(), port)),
        )
        .await;
        check().await?;
        let Ok(Ok(addresses)) = addresses else {
            return Ok(None);
        };
        let addresses = addresses.take(17).collect::<Vec<_>>();
        if addresses.is_empty()
            || addresses.len() > 16
            || addresses.iter().any(|a| !source_http::public_ip(a.ip()))
        {
            return Ok(None);
        }
        Ok(Some(Destination {
            url: target.into(),
            headers: headers.clone(),
            size: None,
            container: SniffedContainer::Unknown,
        }))
    }
}

fn next(current: &Url, location: &str, fixture: bool) -> Option<Url> {
    if location.len() > 16384 || location.chars().any(char::is_control) {
        return None;
    }
    let target = current.join(location).ok()?;
    if current.scheme() == "https" && target.scheme() != "https" {
        return None;
    }
    source_http::validate(&target, fixture).ok()?;
    Some(target)
}
fn size(response: &reqwest::Response) -> Option<u64> {
    let header = |name| response.headers().get(name)?.to_str().ok();
    let size = if response.status() == reqwest::StatusCode::PARTIAL_CONTENT {
        header(reqwest::header::CONTENT_RANGE)?
            .strip_prefix("bytes ")?
            .split_once('/')?
            .1
            .parse()
            .ok()?
    } else {
        header(reqwest::header::CONTENT_LENGTH)?.parse().ok()?
    };
    (size > 0).then_some(size)
}
fn sniff_container(content_type: &str, body: &[u8]) -> SniffedContainer {
    let ct = content_type.trim().to_ascii_lowercase();
    let trimmed_start = body
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .map_or(&[][..], |idx| &body[idx..]);
    let lower_prefix: Vec<u8> = trimmed_start
        .iter()
        .take(16)
        .map(u8::to_ascii_lowercase)
        .collect();
    if ct.starts_with("text/html")
        || lower_prefix.starts_with(b"<!doctype html")
        || lower_prefix.starts_with(b"<html")
    {
        return SniffedContainer::Html;
    }
    if body.starts_with(b"Rar!") || body.starts_with(b"PK\x03\x04") {
        return SniffedContainer::Archive;
    }
    if lower_prefix.starts_with(b"#extm3u") || ct.contains("mpegurl") {
        return SniffedContainer::Hls;
    }
    if (body.len() >= 8 && &body[4..8] == b"ftyp")
        || ct.contains("video/mp4")
        || ct.contains("video/quicktime")
        || ct.contains("video/x-m4v")
    {
        return SniffedContainer::Mp4;
    }
    if body.starts_with(b"\x1A\x45\xDF\xA3") || ct.contains("matroska") || ct.contains("webm") {
        return SniffedContainer::Matroska;
    }
    if (body.len() >= 12 && &body[0..4] == b"RIFF" && &body[8..12] == b"AVI ")
        || ct.contains("msvideo")
    {
        return SniffedContainer::Avi;
    }
    SniffedContainer::Unknown
}

async fn read_prefix(response: &mut reqwest::Response) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(64);
    let read = tokio::time::timeout(Duration::from_secs(2), async {
        while out.len() < 32 {
            match response.chunk().await {
                Ok(Some(chunk)) => {
                    let take = (64 - out.len()).min(chunk.len());
                    out.extend_from_slice(&chunk[..take]);
                    if out.len() >= 32 {
                        break;
                    }
                }
                Ok(None) => break,
                Err(_) => return None,
            }
        }
        Some(out)
    })
    .await;
    read.ok().flatten()
}

async fn inspect<F, Fut>(
    raw: &str,
    initial: &BTreeMap<String, String>,
    allow_http: bool,
    fixture: bool,
    check: &F,
) -> Result<Option<Destination>, Error>
where
    F: Fn() -> Fut,
    Fut: Future<Output = Result<(), Error>>,
{
    let Ok(mut target) = Url::parse(raw) else {
        return Ok(None);
    };
    let mut headers = initial.clone();
    for hop in 0..=4 {
        check().await?;
        if source_http::validate(&target, fixture).is_err()
            || (!fixture && !allow_http && target.scheme() != "https")
        {
            return Ok(None);
        }
        let Some(host) = target.host_str().map(str::to_owned) else {
            return Ok(None);
        };
        let Some(port) = target.port_or_known_default() else {
            return Ok(None);
        };
        let addresses = tokio::time::timeout(
            Duration::from_secs(3),
            tokio::net::lookup_host((host.as_str(), port)),
        )
        .await;
        check().await?;
        let Ok(Ok(addresses)) = addresses else {
            return Ok(None);
        };
        let addresses = addresses.take(17).collect::<Vec<_>>();
        if addresses.is_empty()
            || addresses.len() > 16
            || addresses
                .iter()
                .any(|a| !source_http::public_ip(a.ip()) && !(fixture && a.ip().is_loopback()))
        {
            return Ok(None);
        }
        let client = reqwest::Client::builder()
            .no_proxy()
            .https_only(!fixture && !allow_http)
            .redirect(reqwest::redirect::Policy::none())
            .resolve_to_addrs(&host, &addresses)
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(5))
            .build();
        let Ok(client) = client else {
            return Ok(None);
        };
        let mut request = client.get(target.clone());
        for (name, value) in &headers {
            let Ok(mut value) = reqwest::header::HeaderValue::from_str(value) else {
                return Ok(None);
            };
            value.set_sensitive(true);
            request = request.header(name, value);
        }
        check().await?;
        let response = request
            .header(reqwest::header::RANGE, "bytes=0-31")
            .header(reqwest::header::ACCEPT_ENCODING, "identity")
            .send()
            .await;
        check().await?;
        let Ok(mut response) = response else {
            return Ok(None);
        };
        if response
            .headers()
            .iter()
            .map(|(n, v)| n.as_str().len() + v.as_bytes().len() + 4)
            .sum::<usize>()
            > 32768
        {
            return Ok(None);
        }
        match response.status().as_u16() {
            200..=299 => {
                let file_size = size(&response);
                let content_type = response
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_owned();
                let Some(body) = read_prefix(&mut response).await else {
                    return Ok(None);
                };
                check().await?;
                let container = sniff_container(&content_type, &body);
                if matches!(
                    container,
                    SniffedContainer::Html | SniffedContainer::Archive
                ) {
                    return Ok(None);
                }
                return Ok(Some(Destination {
                    url: target.into(),
                    headers,
                    size: file_size,
                    container,
                }));
            }
            301 | 302 | 303 | 307 | 308 if hop < 4 => {
                let Some(location) = response
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                else {
                    return Ok(None);
                };
                let Some(destination) = next(&target, location, fixture) else {
                    return Ok(None);
                };
                if destination.origin() != target.origin() {
                    headers.clear();
                }
                target = destination;
            }
            _ => return Ok(None),
        }
    }
    Ok(None)
}

#[cfg(test)]
#[path = "direct_probe_tests.rs"]
mod tests;
