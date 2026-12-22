use crate::Error;
use std::time::Duration;

const TMDB_BASE: &str = "https://api.themoviedb.org/3";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Accepted,
    Rejected,
    Unreachable,
}

pub struct Checker {
    client: reqwest::Client,
    base: Option<String>,
}

impl Checker {
    pub fn from_env() -> Result<Self, Error> {
        let base = if cfg!(test) {
            None
        } else {
            Some(std::env::var("VIPTV_TMDB_BASE").unwrap_or_else(|_| TMDB_BASE.into()))
        };
        Self::new(base)
    }

    pub fn new(base: Option<String>) -> Result<Self, Error> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(8))
            .user_agent(concat!("VIPTV/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|_| Error::Unavailable)?;
        Ok(Self { client, base })
    }

    pub async fn check(&self, key: &str) -> Verdict {
        let Some(base) = &self.base else {
            return Verdict::Accepted;
        };
        let response = self
            .client
            .get(format!("{}/configuration", base.trim_end_matches('/')))
            .query(&[("api_key", key.trim())])
            .send()
            .await;
        match response.map(|response| response.status().as_u16()) {
            Ok(200..=299) => Verdict::Accepted,
            Ok(401) => Verdict::Rejected,
            Ok(_) | Err(_) => Verdict::Unreachable,
        }
    }
}
