use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

pub(crate) const PUBLIC_LOOKUP_PAUSE: Duration = Duration::from_secs(600);
pub(crate) const PUBLIC_LOOKUP_PAUSED: &str =
    "Simkl public lookups are paused after the application key was refused";
const REFUSED_PREFIX: &str = "Simkl refused the application key";

pub(crate) fn endpoint_kind(path: &str) -> &'static str {
    let path = path.split('?').next().unwrap_or(path);
    if path == "/search/id" {
        "search/id"
    } else if path.starts_with("/search/") {
        "search"
    } else if path == "/redirect" {
        "redirect"
    } else if path.starts_with("/anime/episodes/") {
        "anime/episodes"
    } else if path.starts_with("/anime/") {
        "anime"
    } else if path.starts_with("/tv/episodes/") {
        "tv/episodes"
    } else if path.starts_with("/tv/") {
        "tv"
    } else if path.starts_with("/movies/") {
        "movies"
    } else {
        "other"
    }
}

pub(crate) struct PublicLookupGate {
    pause: Duration,
    logged: AtomicBool,
    paused_until: std::sync::Mutex<HashMap<&'static str, tokio::time::Instant>>,
}

impl PublicLookupGate {
    pub(crate) fn new(pause: Duration) -> Self {
        Self {
            pause,
            logged: AtomicBool::new(false),
            paused_until: std::sync::Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn paused(&self, kind: &'static str, now: tokio::time::Instant) -> bool {
        self.paused_until
            .lock()
            .ok()
            .and_then(|until| until.get(kind).copied())
            .is_some_and(|until| now < until)
    }

    pub(crate) fn refuse(&self, kind: &'static str, now: tokio::time::Instant, reason: &str) {
        if let Ok(mut until) = self.paused_until.lock() {
            until.insert(kind, now + self.pause);
        }
        if !self.logged.swap(true, Ordering::SeqCst) {
            tracing::warn!(
                endpoint = %kind,
                reason = %reason,
                "Simkl refused the application key for public lookups; check SIMKL_CLIENT_ID. This is a server configuration fault, not a viewer's expired sign-in."
            );
        }
    }
}

impl Default for PublicLookupGate {
    fn default() -> Self {
        Self::new(PUBLIC_LOOKUP_PAUSE)
    }
}

pub(crate) fn refusal_reason_from_response(
    status: u16,
    document: Option<&Value>,
) -> Option<String> {
    matches!(status, 401 | 403 | 412).then(|| {
        document
            .and_then(|document| document["error"].as_str())
            .filter(|reason| !reason.is_empty() && reason.len() <= 64)
            .map(str::to_owned)
            .unwrap_or_else(|| format!("http_{status}"))
    })
}

pub(crate) fn refused_error(status: u16, document: Option<&Value>) -> ApiError {
    let reason = refusal_reason_from_response(status, document)
        .unwrap_or_else(|| format!("http_{status}"));
    ApiError(
        StatusCode::BAD_GATEWAY,
        format!("{REFUSED_PREFIX}: {reason}"),
    )
}

pub(crate) fn refusal_reason(error: &ApiError) -> Option<&str> {
    error.1.strip_prefix(REFUSED_PREFIX)?.strip_prefix(": ")
}

pub(crate) fn paused_error() -> ApiError {
    ApiError(StatusCode::BAD_GATEWAY, PUBLIC_LOOKUP_PAUSED.into())
}

pub(crate) fn is_public_refusal(error: &ApiError) -> bool {
    refusal_reason(error).is_some() || error.1 == PUBLIC_LOOKUP_PAUSED
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn refusal_pauses_the_endpoint_kind_until_the_deadline_and_logs_once() {
        use tracing::instrument::WithSubscriber;
        let (subscriber, captured) = crate::test_support::capture_logs(tracing::Level::WARN);
        let gate = PublicLookupGate::new(Duration::from_secs(30));
        let start = tokio::time::Instant::now();
        assert!(!gate.paused("search/id", start));
        async {
            gate.refuse("search/id", start, "user_token_required");
            gate.refuse("redirect", start, "forbidden");
        }
        .with_subscriber(subscriber)
        .await;
        assert!(gate.paused("search/id", start));
        assert!(gate.paused("search/id", start + Duration::from_secs(29)));
        assert!(!gate.paused("search/id", start + Duration::from_secs(30)));
        assert!(gate.paused("redirect", start));
        assert!(!gate.paused("anime", start));
        let logs = captured.text();
        assert_eq!(
            logs.matches("Simkl refused the application key").count(),
            1,
            "{logs}"
        );
        assert!(logs.contains("user_token_required"), "{logs}");
        assert!(!logs.contains("forbidden"), "{logs}");
    }
}
