use std::time::Duration;

const TMDB_BASE: &str = "https://api.themoviedb.org/3";

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    Accepted,
    Rejected,
    Unreachable,
}

pub(crate) struct TmdbKeys {
    client: reqwest::Client,
    base: Option<String>,
}

impl TmdbKeys {
    pub(crate) fn from_env() -> Result<Self, String> {
        let base = if cfg!(test) {
            None
        } else {
            Some(std::env::var("VIPTV_TMDB_BASE").unwrap_or_else(|_| TMDB_BASE.into()))
        };
        Self::new(base)
    }

    pub(crate) fn new(base: Option<String>) -> Result<Self, String> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(8))
            .user_agent(concat!("VIPTV/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|_| "TMDB HTTP client unavailable")?;
        Ok(Self { client, base })
    }

    pub(crate) async fn check(&self, key: &str) -> Verdict {
        let Some(base) = &self.base else {
            return Verdict::Accepted;
        };
        let response = self
            .client
            .get(format!("{}/configuration", base.trim_end_matches('/')))
            .query(&[("api_key", key.trim())])
            .send()
            .await;
        match response.map(|r| r.status().as_u16()) {
            Ok(200..=299) => Verdict::Accepted,
            Ok(401) => Verdict::Rejected,
            Ok(status) => {
                tracing::warn!(status, "TMDB key check returned an unexpected status");
                Verdict::Unreachable
            }
            Err(error) => {
                tracing::warn!(
                    timeout = error.is_timeout(),
                    connect = error.is_connect(),
                    "TMDB key check failed"
                );
                Verdict::Unreachable
            }
        }
    }
}
