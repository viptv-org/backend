use super::*;
use super::public_gate::PublicLookupGate;
use zeroize::Zeroizing;

#[cfg(test)]
pub(super) const FIXTURE_CLIENT_ID: &str = "fixture-client";

pub(super) struct OAuthConfig {
    pub secret: Zeroizing<String>,
    pub redirect: String,
}

pub(crate) struct Service {
    pub(super) client_id: Option<String>,
    pub(super) oauth: Option<OAuthConfig>,
    pub(super) client: reqwest::Client,
    pub(super) base: String,
    pub(super) metadata: super::cache::Cache,
    pub(super) imports: super::imports::Jobs,
    #[cfg(test)]
    pub(super) import_finished: tokio::sync::Notify,
    pub(super) watchlists: super::watchlists::Cache,
    pub(super) watchlist_metadata_limit: tokio::sync::Semaphore,
    pub(super) tracking: super::automatic::Queue,
    pub(super) next: tokio::sync::Mutex<tokio::time::Instant>,
    pub(super) refresh_gate: tokio::sync::Mutex<()>,
    pub(super) public_gate: Arc<PublicLookupGate>,
    pub(super) unreadable: std::sync::Mutex<super::redirect::Unreadable>,
}

impl Service {
    pub(crate) fn public_configured(&self) -> bool {
        self.client_id.is_some()
    }

    pub(crate) fn public_gate(&self) -> Arc<PublicLookupGate> {
        self.public_gate.clone()
    }

    pub(crate) fn configured(&self) -> bool {
        self.client_id.is_some() && self.oauth.is_some()
    }

    pub(super) fn oauth_config(&self) -> Option<(&str, &OAuthConfig)> {
        Some((self.client_id.as_deref()?, self.oauth.as_ref()?))
    }

    pub(crate) fn from_env() -> Result<Self, String> {
        let client_id = std::env::var("SIMKL_CLIENT_ID").ok();
        let secret = std::env::var("SIMKL_CLIENT_SECRET").ok();
        // Public enrichment only needs the application key; the callback origin
        // is required only when OAuth tokens can be issued.
        let origin = if secret
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty())
        {
            auth::canonical_origin().map_err(|_| "Invalid Simkl callback origin")?
        } else {
            None
        };
        Self::from_values(client_id, secret, origin, "https://api.simkl.com")
    }

    pub(super) fn from_values(
        client_id: Option<String>,
        secret: Option<String>,
        origin: Option<url::Url>,
        base: &str,
    ) -> Result<Self, String> {
        let client_id = client_id.filter(|v| !v.trim().is_empty());
        let secret = secret.filter(|v| !v.trim().is_empty());
        let Some(client_id) = client_id else {
            return Self::new(None, None, base);
        };
        if client_id.len() > 512 || client_id.chars().any(char::is_control) {
            return Err("Invalid Simkl application configuration".into());
        }
        let oauth = match secret {
            Some(secret) => {
                if secret.len() > 512 || secret.chars().any(char::is_control) {
                    return Err("Invalid Simkl application configuration".into());
                }
                match origin {
                    Some(origin) => {
                        let redirect = origin
                            .join("/api/simkl/callback")
                            .map_err(|_| "Invalid Simkl callback origin")?
                            .to_string();
                        Some(OAuthConfig {
                            secret: Zeroizing::new(secret),
                            redirect,
                        })
                    }
                    None if cfg!(all(test, debug_assertions)) => None,
                    None => return Err("A pinned HTTPS origin is required for Simkl".into()),
                }
            }
            None => None,
        };
        Self::new(Some(client_id), oauth, base)
    }

    fn new(client_id: Option<String>, oauth: Option<OAuthConfig>, base: &str) -> Result<Self, String> {
        Ok(Self {
            client_id,
            oauth,
            client: reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(3))
                .timeout(Duration::from_secs(10))
                .user_agent(concat!("VIPTV/", env!("CARGO_PKG_VERSION")))
                .build()
                .map_err(|_| "Simkl HTTP client unavailable")?,
            base: base.into(),
            metadata: Default::default(),
            watchlists: Default::default(),
            imports: Default::default(),
            #[cfg(test)]
            import_finished: Default::default(),
            watchlist_metadata_limit: tokio::sync::Semaphore::new(3),
            tracking: Default::default(),
            next: tokio::sync::Mutex::new(tokio::time::Instant::now()),
            refresh_gate: tokio::sync::Mutex::new(()),
            public_gate: Arc::new(PublicLookupGate::default()),
            unreadable: Default::default(),
        })
    }

    pub(super) async fn request_checked(
        &self,
        path: &str,
        token: Option<&str>,
        body: Option<Value>,
        check: impl FnOnce() -> Result<(), ApiError>,
    ) -> Result<Value, ApiError> {
        let client_id = self.client_id.as_deref().ok_or_else(unavailable)?;
        if !path.starts_with('/') || path.starts_with("//") {
            return Err("Invalid Simkl request".into());
        }
        {
            let mut next = self.next.lock().await;
            tokio::time::sleep_until(*next).await;
            *next = tokio::time::Instant::now() + Duration::from_millis(125);
        }
        check()?;
        let url = format!("{}{path}", self.base);
        let mut request = if let Some(body) = body {
            if path == "/oauth2/token" {
                self.client.post(url).form(&body)
            } else {
                self.client.post(url).json(&body)
            }
        } else {
            self.client.get(url)
        }
        .header("simkl-api-key", client_id)
        .header("app-name", "viptv")
        .header("app-version", env!("CARGO_PKG_VERSION"));
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        let mut response = request
            .send()
            .await
            .map_err(|_| ApiError(StatusCode::BAD_GATEWAY, "Simkl is unavailable".into()))?;
        let status = response.status().as_u16();
        let mut bytes = Zeroizing::new(Vec::new());
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| ApiError::from("Simkl response interrupted"))?
        {
            if bytes.len() + chunk.len() > 4 * 1024 * 1024 {
                return Err("Simkl response exceeds the limit".into());
            }
            bytes.extend_from_slice(&chunk);
        }
        let document = serde_json::from_slice::<Value>(&bytes).ok();
        if !(200..300).contains(&status) {
            let authenticated = token.is_some() || path.starts_with("/oauth2/");
            return Err(upstream_error(authenticated, status, document.as_ref()));
        }
        let document = document
            .ok_or_else(|| ApiError(StatusCode::BAD_GATEWAY, "Simkl response was invalid".into()))?;
        if reports_missing_id(&document) {
            return Err(title_not_found());
        }
        Ok(document)
    }

    #[cfg(test)]
    pub(crate) fn unconfigured() -> Self {
        Self::new(None, None, "https://api.simkl.com").unwrap()
    }

    #[cfg(test)]
    pub(crate) fn fixture(base: &str) -> Self {
        Self::new(
            Some(FIXTURE_CLIENT_ID.into()),
            Some(OAuthConfig {
                secret: Zeroizing::new("fixture-secret".into()),
                redirect: "https://tv.example/api/simkl/callback".into(),
            }),
            base,
        )
        .unwrap()
    }

    #[cfg(test)]
    pub(crate) fn fixture_public(base: &str) -> Self {
        Self::new(Some(FIXTURE_CLIENT_ID.into()), None, base).unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn application_key_alone_does_not_require_an_oauth_origin() {
        let service = Service::from_values(
            Some("public-client".into()),
            None,
            None,
            "https://api.simkl.com",
        )
        .unwrap();
        assert!(service.public_configured());
        assert!(!service.configured());
    }
}

fn title_not_found() -> ApiError {
    ApiError(
        StatusCode::NOT_FOUND,
        "This title is no longer available.".into(),
    )
}

fn reports_missing_id(document: &Value) -> bool {
    matches!(document["error"].as_str(), Some("id_not_found" | "not_found"))
}

fn upstream_error(authenticated: bool, status: u16, document: Option<&Value>) -> ApiError {
    match status {
        404 => title_not_found(),
        401 | 403 if authenticated => ApiError(
            StatusCode::BAD_GATEWAY,
            "Simkl authorization is required".into(),
        ),
        401 | 403 | 412 => public_gate::refused_error(status, document),
        409 => ApiError(
            StatusCode::CONFLICT,
            "Simkl request was not accepted".into(),
        ),
        429 => ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "Simkl request was not accepted".into(),
        ),
        _ if document.is_some_and(reports_missing_id) => title_not_found(),
        _ => ApiError(
            StatusCode::BAD_GATEWAY,
            "Simkl request was not accepted".into(),
        ),
    }
}
