use axum::{extract::Request, middleware::Next, response::Response};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    future::Future,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};
use tracing::Instrument;

static SEQUENCE: AtomicU64 = AtomicU64::new(1);
tokio::task_local! {
    pub(crate) static TRACE: String;
    pub(crate) static STAGES: RefCell<Vec<(&'static str, Duration)>>;
    static STORAGE: Cell<&'static str>;
    static PROGRESS: Cell<(u64, u64, bool)>;
    static RECORD: RefCell<String>;
    static DEVICE: RefCell<(String, String)>;
    static ROUTE: RefCell<String>;
    static DISCOVERY: RefCell<Option<DiscoverySummary>>;
}

const CLIENT_PLATFORMS: [&str; 7] = [
    "android-phone",
    "android-tv",
    "desktop-linux",
    "desktop-macos",
    "desktop-windows",
    "ios",
    "web",
];

pub(crate) fn client(headers: &axum::http::HeaderMap) -> Option<String> {
    let (platform, version) = headers.get("x-viptv-client")?.to_str().ok()?.split_once('/')?;
    let version_valid = (1..=40).contains(&version.len())
        && version.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'+' | b'-'));
    (CLIENT_PLATFORMS.contains(&platform) && version_valid).then(|| format!("{platform}/{version}"))
}

pub(crate) fn device(session_id: &str, name: &str) {
    let _ = DEVICE.try_with(|device| *device.borrow_mut() = (tag(session_id), name.to_owned()));
}

pub(crate) async fn matched_route(request: Request, next: Next) -> Response {
    if let Some(path) = request.extensions().get::<axum::extract::MatchedPath>() {
        let _ = ROUTE.try_with(|route| *route.borrow_mut() = path.as_str().to_owned());
    }
    next.run(request).await
}

pub(crate) fn storage(kind: &'static str) {
    let _ = STORAGE.try_with(|storage| storage.set(kind));
}

pub(crate) fn progress(position_ms: u64, duration_ms: u64, ended: bool) {
    let _ = PROGRESS.try_with(|progress| progress.set((position_ms, duration_ms, ended)));
}

pub(crate) fn record_tag(scope: &str, kind: &str, id: &str) -> String {
    tag(&format!("{scope}/{kind}/{id}"))
}

pub(crate) fn record_key(scope: &str, kind: &str, id: &str) {
    let _ = RECORD.try_with(|record| *record.borrow_mut() = record_tag(scope, kind, id));
}

pub(crate) fn resume(reason: &'static str, position_seconds: f64, record_tag: &str, lookup_tag: &str) {
    let trace = TRACE.try_with(Clone::clone).unwrap_or_default();
    tracing::info!(operation="playback_start",%trace,resume_reason=reason,resume_position_seconds=position_seconds,record_tag,lookup_tag,"Playback resume resolved");
}

pub(crate) fn stand_in(operation: &'static str, duration_ms: u64, clip: &crate::engine_v3::stand_in::StandIn) {
    let trace = TRACE.try_with(Clone::clone).unwrap_or_default();
    let record_tag = RECORD.try_with(|record| record.borrow().clone()).unwrap_or_default();
    tracing::info!(operation,%trace,%record_tag,ignored="stand_in_clip",evidence=clip.evidence,duration_ms,expected_ms=clip.expected_millis,"Stand-in clip ignored");
}

pub(crate) async fn timed<T>(stage: &'static str, future: impl Future<Output = T>) -> T {
    let started = Instant::now();
    let output = future.await;
    let elapsed = started.elapsed();
    let _ = STAGES.try_with(|stages| stages.borrow_mut().push((stage, elapsed)));
    output
}

pub(crate) fn timed_sync<T>(stage: &'static str, work: impl FnOnce() -> T) -> T {
    let started = Instant::now();
    let output = work();
    let elapsed = started.elapsed();
    let _ = STAGES.try_with(|stages| stages.borrow_mut().push((stage, elapsed)));
    output
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DiscoveryOutcome {
    Ok,
    Empty,
    Timeout,
    Error,
}

impl DiscoveryOutcome {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Empty => "empty",
            Self::Timeout => "timeout",
            Self::Error => "error",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DiscoveryProducerOutcome {
    pub(crate) producer: String,
    pub(crate) outcome: DiscoveryOutcome,
    pub(crate) streams: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct DiscoverySummary {
    pub(crate) producers: Vec<DiscoveryProducerOutcome>,
}

#[derive(Default)]
struct OutcomeAccumulator {
    streams: usize,
    timed_out: bool,
    errored: bool,
}

fn producer_key(source: &str) -> String {
    let lower = source.to_ascii_lowercase();
    let safe = !source.is_empty()
        && source.len() <= 64
        && !["http", "token", "secret", "password", "api_key", "apikey", "bearer"]
            .iter()
            .any(|sensitive| lower.contains(sensitive))
        && source.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b':' | b'_' | b'-')
        });
    if safe {
        source.to_owned()
    } else {
        format!("producer-{}", tag(source))
    }
}

fn is_timeout(code: Option<&str>, error: Option<&str>) -> bool {
    let matches = |value: &str| {
        let value = value.to_ascii_lowercase();
        value.contains("timeout") || value.contains("timed out") || value.contains("deadline")
    };
    code.is_some_and(matches) || error.is_some_and(matches)
}

impl DiscoverySummary {
    pub(crate) fn from_events(events: &[Value]) -> Self {
        let mut grouped = BTreeMap::<String, OutcomeAccumulator>::new();
        for event in events {
            let Some(source) = event.get("source").and_then(Value::as_str) else {
                continue;
            };
            let streams = event
                .get("streams")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            let code = event
                .get("error_code")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty());
            let error = event
                .get("error")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty());
            let failed = code.is_some() || error.is_some();
            if source == "iptv" && streams == 0 && !failed {
                continue;
            }
            let entry = grouped.entry(producer_key(source)).or_default();
            entry.streams = entry.streams.saturating_add(streams);
            if failed {
                if is_timeout(code, error) {
                    entry.timed_out = true;
                } else {
                    entry.errored = true;
                }
            }
        }
        let producers = grouped
            .into_iter()
            .map(|(producer, entry)| {
                let outcome = if entry.streams > 0 {
                    DiscoveryOutcome::Ok
                } else if entry.timed_out {
                    DiscoveryOutcome::Timeout
                } else if entry.errored {
                    DiscoveryOutcome::Error
                } else {
                    DiscoveryOutcome::Empty
                };
                DiscoveryProducerOutcome {
                    producer,
                    outcome,
                    streams: entry.streams,
                }
            })
            .collect();
        Self { producers }
    }

    fn count(&self, outcome: DiscoveryOutcome) -> usize {
        self.producers
            .iter()
            .filter(|producer| producer.outcome == outcome)
            .count()
    }

    pub(crate) fn ok(&self) -> usize {
        self.count(DiscoveryOutcome::Ok)
    }

    pub(crate) fn empty(&self) -> usize {
        self.count(DiscoveryOutcome::Empty)
    }

    pub(crate) fn timeout(&self) -> usize {
        self.count(DiscoveryOutcome::Timeout)
    }

    pub(crate) fn error(&self) -> usize {
        self.count(DiscoveryOutcome::Error)
    }

    pub(crate) fn streams(&self) -> usize {
        self.producers.iter().map(|producer| producer.streams).sum()
    }

    pub(crate) fn text(&self) -> String {
        self.producers
            .iter()
            .map(|producer| {
                format!(
                    "{}={}({})",
                    producer.producer,
                    producer.outcome.as_str(),
                    producer.streams
                )
            })
            .collect::<Vec<_>>()
            .join(",")
    }
}

pub(crate) fn record_discovery_outcomes(outcomes: DiscoverySummary) {
    let _ = DISCOVERY.try_with(|slot| *slot.borrow_mut() = Some(outcomes));
}

pub(crate) fn tag(value: &str) -> String {
    Sha256::digest(value.as_bytes())[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub(crate) fn operation(method: &str, path: &str) -> &'static str {
    let path = path.strip_prefix("/api").unwrap_or(path);
    let profile_route: Vec<&str> = path
        .strip_prefix("/profiles/")
        .map(|rest| rest.split('/').skip(1).collect())
        .unwrap_or_default();
    if method == "PUT" && profile_route == ["progress"] {
        "progress_write"
    } else if (method == "PUT" && profile_route == ["library"])
        || (method == "DELETE" && profile_route.len() == 3 && profile_route[0] == "library")
    {
        "library_write"
    } else if path == "/playback-failures" {
        "playback_failure"
    } else if path == "/playback" {
        "playback_start"
    } else if path.starts_with("/playback/") && path.ends_with("/heartbeat") {
        "playback_heartbeat"
    } else if path.starts_with("/playback/") {
        "playback_session"
    } else if path.starts_with("/streams") {
        "source_discovery"
    } else if path.starts_with("/meta/") {
        "meta_detail"
    } else {
        "api_other"
    }
}

fn tag_after(path: &str, name: &str) -> String {
    path.split('/')
        .skip_while(|part| *part != name)
        .nth(1)
        .map(tag)
        .unwrap_or_default()
}

pub(crate) async fn observe(request: Request, next: Next) -> Response {
    let op = operation(request.method().as_str(), request.uri().path());
    let session = tag_after(request.uri().path(), "playback");
    let profile = tag_after(request.uri().path(), "profiles");
    let method = request.method().as_str().to_owned();
    let client = client(request.headers()).unwrap_or_default();
    let trace = format!(
        "{}-{}",
        crate::util::now(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    );
    let event_trace = trace.clone();
    let started = Instant::now();
    let span = tracing::info_span!("playback_api", %trace, operation = op, session_tag = %session, %method);
    ROUTE.scope(RefCell::new(String::new()), STAGES
        .scope(
            RefCell::new(Vec::new()),
            STORAGE.scope(Cell::new(""), PROGRESS.scope(Cell::new((0, 0, false)), RECORD.scope(RefCell::new(String::new()), DEVICE.scope(RefCell::new(Default::default()), DISCOVERY.scope(RefCell::new(None), async move {
                let response = TRACE
                    .scope(
                        trace,
                        async move {
                            let response = next.run(request).await;
                            let status = response.status().as_u16();
                            let elapsed_ms = started.elapsed().as_millis() as u64;
                            let (device_tag, device) = DEVICE.with(|device| device.borrow().clone());
                            let discovery = DISCOVERY.with(|slot| slot.borrow().clone());
                            let slowest = STAGES.with(|stages| {
                                stages
                                    .borrow()
                                    .iter()
                                    .max_by_key(|(_, took)| *took)
                                    .map(|(stage, took)| (*stage, took.as_millis() as u64))
                            });
                            if status >= 400 {
                                let route = ROUTE.with(|route| route.borrow().clone());
                                match slowest {
                                    Some((stage, stage_ms)) => tracing::warn!(operation=op,trace=%event_trace,%device_tag,device=device.as_str(),client=client.as_str(),session_tag=%session,route=route.as_str(),status, elapsed_ms, slowest_stage=stage, slowest_stage_ms=stage_ms, "API request failed"),
                                    None => tracing::warn!(operation=op,trace=%event_trace,%device_tag,device=device.as_str(),client=client.as_str(),session_tag=%session,route=route.as_str(),status, elapsed_ms, "API request failed"),
                                }
                            } else if op == "progress_write" {
                                let storage = STORAGE.with(Cell::get);
                                let (position_ms, duration_ms, ended) = PROGRESS.with(Cell::get);
                                let record_tag = RECORD.with(|record| record.borrow().clone());
                                tracing::info!(operation=op,trace=%event_trace,%device_tag,device=device.as_str(),client=client.as_str(),profile_tag=%profile,%method,storage,position_ms,duration_ms,ended,%record_tag,status,elapsed_ms,"API request completed");
                            } else if op == "library_write" {
                                let storage = STORAGE.with(Cell::get);
                                tracing::info!(operation=op,trace=%event_trace,%device_tag,device=device.as_str(),client=client.as_str(),profile_tag=%profile,%method,storage,status,elapsed_ms,"API request completed");
                            } else if op == "source_discovery" && discovery.is_some() {
                                let discovery = discovery.unwrap();
                                let text = discovery.text();
                                let producers_ok = discovery.ok();
                                let producers_empty = discovery.empty();
                                let producers_timeout = discovery.timeout();
                                let producers_error = discovery.error();
                                let producer_streams = discovery.streams();
                                match slowest {
                                    Some((stage, stage_ms)) => tracing::info!(operation=op,trace=%event_trace,%device_tag,device=device.as_str(),client=client.as_str(),session_tag=%session,status, elapsed_ms, slowest_stage=stage, slowest_stage_ms=stage_ms, producer_outcomes=%text, producers_ok, producers_empty, producers_timeout, producers_error, producer_streams, "API request completed"),
                                    None => tracing::info!(operation=op,trace=%event_trace,%device_tag,device=device.as_str(),client=client.as_str(),session_tag=%session,status, elapsed_ms, producer_outcomes=%text, producers_ok, producers_empty, producers_timeout, producers_error, producer_streams, "API request completed"),
                                }
                            } else if op != "api_other" {
                                match slowest {
                                    Some((stage, stage_ms)) => tracing::info!(operation=op,trace=%event_trace,%device_tag,device=device.as_str(),client=client.as_str(),session_tag=%session,status, elapsed_ms, slowest_stage=stage, slowest_stage_ms=stage_ms, "API request completed"),
                                    None => tracing::info!(operation=op,trace=%event_trace,%device_tag,device=device.as_str(),client=client.as_str(),session_tag=%session,status, elapsed_ms, "API request completed"),
                                }
                            }
                            response
                        }
                        .instrument(span),
                    )
                    .await;
                response
            }))))),
        ))
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::capture_logs;
    use tower::ServiceExt;
    use tracing::instrument::WithSubscriber;

    #[tokio::test]
    async fn failed_heartbeat_emits_correlated_status_without_payload() {
        let (subscriber, captured) = capture_logs(tracing::Level::WARN);
        let app = axum::Router::new()
            .route(
                "/playback/:id/heartbeat",
                axum::routing::post(|| async { axum::http::StatusCode::BAD_GATEWAY }),
            )
            .layer(axum::middleware::from_fn(observe));
        let request = Request::builder()
            .method("POST")
            .uri("/playback/private-token/heartbeat?password=never-print")
            .header("authorization", "Bearer never-print")
            .body(axum::body::Body::empty())
            .unwrap();
        let response = app
            .oneshot(request)
            .with_subscriber(subscriber)
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), 502);
        let logs = captured.text();
        for fact in [
            "playback_heartbeat",
            "502",
            "elapsed_ms",
            "trace",
            "session_tag",
        ] {
            assert!(logs.contains(fact), "missing diagnostic {fact}");
        }
        for secret in ["private-token", "never-print", "authorization", "password="] {
            assert!(!logs.contains(secret));
        }
    }
    #[tokio::test]
    async fn successful_progress_and_library_writes_are_logged_without_ids() {
        let (subscriber, captured) = capture_logs(tracing::Level::INFO);
        let app = axum::Router::new()
            .route(
                "/api/profiles/:id/progress",
                axum::routing::put(|| async {
                    storage("scoped");
                    progress(90500, 1440000, false);
                    record_key("shared", "series", "tt-private-title:1:2");
                    axum::http::StatusCode::OK
                }),
            )
            .route(
                "/api/profiles/:id/library/:kind/:item",
                axum::routing::delete(|| async {
                    storage("legacy");
                    axum::http::StatusCode::OK
                }),
            )
            .layer(axum::middleware::from_fn(observe));
        for (method, uri) in [
            ("PUT", "/api/profiles/4242/progress"),
            ("DELETE", "/api/profiles/4242/library/movie/tt-private-title"),
        ] {
            let request = Request::builder()
                .method(method)
                .uri(uri)
                .body(axum::body::Body::empty())
                .unwrap();
            let response = app
                .clone()
                .oneshot(request)
                .with_subscriber(subscriber.clone())
                .await
                .unwrap();
            assert_eq!(response.status().as_u16(), 200);
        }
        let logs = captured.text();
        let progress = logs.lines().find(|line| line.contains("progress_write")).expect(&logs);
        let library = logs.lines().find(|line| line.contains("library_write")).expect(&logs);
        for (line, kind) in [(progress, "storage=\"scoped\""), (library, "storage=\"legacy\"")] {
            for fact in ["INFO", "status=200", "elapsed_ms", "trace", kind, &format!("profile_tag={}", tag("4242"))] {
                assert!(line.contains(fact), "missing {fact} in {line}");
            }
        }
        for fact in ["position_ms=90500", "duration_ms=1440000", "ended=false", &format!("record_tag={}", record_tag("shared", "series", "tt-private-title:1:2"))] {
            assert!(progress.contains(fact), "missing {fact} in {progress}");
        }
        for private in ["4242/", "tt-private-title"] {
            assert!(!logs.contains(private));
        }
    }
    #[test]
    fn resume_lookup_logs_reason_position_and_tags_without_ids() {
        let (subscriber, captured) = capture_logs(tracing::Level::INFO);
        let key = record_tag("shared", "series", "tt-private-title:1:2");
        tracing::dispatcher::with_default(&subscriber, || resume("found", 734.5, &key, &key));
        let logs = captured.text();
        for fact in ["playback_start", "resume_reason=\"found\"", "resume_position_seconds=734.5", &format!("record_tag=\"{key}\""), &format!("lookup_tag=\"{key}\"")] {
            assert!(logs.contains(fact), "missing {fact} in {logs}");
        }
        assert!(!logs.contains("tt-private-title"));
    }
    #[test]
    fn client_header_accepts_only_known_platforms_and_short_versions() {
        let header = |value: &str| {
            let mut headers = axum::http::HeaderMap::new();
            headers.insert("x-viptv-client", axum::http::HeaderValue::from_str(value).unwrap());
            client(&headers)
        };
        for valid in ["android-tv/0.1.2589+b006f28", "android-phone/1.0", "desktop-macos/2.3.4-rc.1", "ios/9", "web/0.1.0+abc"] {
            assert_eq!(header(valid).as_deref(), Some(valid));
        }
        let long = format!("web/{}", "1".repeat(41));
        for invalid in ["android-tv", "tv/1.0", "android-tv/", "android-tv/1.0 extra", "android-tv/1.0/2", "web/1_0", "Web/1.0", "desktop-beos/1", long.as_str()] {
            assert_eq!(header(invalid), None, "{invalid}");
        }
        assert_eq!(header(&format!("web/{}", "1".repeat(40))).map(|value| value.len()), Some(44));
        assert_eq!(client(&axum::http::HeaderMap::new()), None);
    }
    #[test]
    fn discovery_summary_classifies_producers_and_counts_streams() {
        let events = vec![
            serde_json::json!({"seq":1,"phase":"preferred"}),
            serde_json::json!({"seq":2,"source":"addon:1","streams":[{"id":"a"},{"id":"b"}]}),
            serde_json::json!({"seq":3,"source":"addon:2","streams":[]}),
            serde_json::json!({"seq":4,"source":"addon:3","streams":[],"error_code":"addon_timeout"}),
            serde_json::json!({"seq":5,"source":"iptv:1","streams":[],"error_code":"provider_timeout"}),
            serde_json::json!({"seq":6,"source":"addon:4","streams":[],"error_code":"addon_unavailable"}),
            serde_json::json!({"seq":7,"source":"vsources:1","streams":[{"id":"v1"}]}),
            serde_json::json!({"seq":8,"source":"vsources:1","streams":[{"id":"v2"},{"id":"v3"}]}),
            serde_json::json!({"seq":9,"source":"vsources:1","streams":[]}),
            serde_json::json!({"seq":10,"source":"iptv","streams":[]}),
        ];
        let summary = DiscoverySummary::from_events(&events);
        assert_eq!(
            summary.text(),
            "addon:1=ok(2),addon:2=empty(0),addon:3=timeout(0),addon:4=error(0),iptv:1=timeout(0),vsources:1=ok(3)"
        );
        assert_eq!(summary.ok(), 2);
        assert_eq!(summary.empty(), 1);
        assert_eq!(summary.timeout(), 2);
        assert_eq!(summary.error(), 1);
        assert_eq!(summary.streams(), 5);
    }

    #[test]
    fn discovery_summary_never_exposes_urls_queries_or_credentials() {
        let events = vec![
            serde_json::json!({"source":"addon:1","streams":[],"error_code":"addon_unavailable","error":"Upstream returned HTTP 502 for https://addon.invalid/private-token?api_key=secret-query"}),
            serde_json::json!({"source":"https://source.invalid/private-token?token=secret-token","streams":[],"error":"https://error.invalid/private-token?password=secret-password"}),
        ];
        let summary = DiscoverySummary::from_events(&events);
        let text = summary.text();
        assert!(text.contains("addon:1=error(0)"), "{text}");
        assert!(text.contains("producer-"), "{text}");
        for secret in [
            "http",
            "://",
            "addon.invalid",
            "source.invalid",
            "error.invalid",
            "private-token",
            "api_key",
            "secret-query",
            "token=",
            "secret-token",
            "password=",
            "secret-password",
        ] {
            assert!(!text.contains(secret), "summary leaked {secret}: {text}");
        }
    }

    #[tokio::test]
    async fn source_discovery_log_includes_producer_outcomes_without_private_values() {
        let (subscriber, captured) = capture_logs(tracing::Level::INFO);
        let app = axum::Router::new()
            .route(
                "/api/streams/:id",
                axum::routing::get(|| async {
                    timed("discovery", async {}).await;
                    let events = vec![
                        serde_json::json!({"seq":1,"source":"addon:1","streams":[{"id":"a"},{"id":"b"}]}),
                        serde_json::json!({"seq":2,"source":"addon:2","streams":[]}),
                        serde_json::json!({"seq":3,"source":"addon:3","streams":[],"error_code":"addon_timeout"}),
                        serde_json::json!({"seq":4,"source":"addon:4","streams":[],"error_code":"addon_unavailable","error":"https://addon.invalid/private-token?api_key=secret-query"}),
                        serde_json::json!({"seq":5,"source":"https://source.invalid/private-token?token=secret-token","streams":[],"error":"Bearer secret-token"}),
                    ];
                    record_discovery_outcomes(DiscoverySummary::from_events(&events));
                    axum::http::StatusCode::OK
                }),
            )
            .layer(axum::middleware::from_fn(observe));
        let request = Request::builder()
            .method("GET")
            .uri("/api/streams/job?token=query-secret")
            .body(axum::body::Body::empty())
            .unwrap();
        let response = app
            .oneshot(request)
            .with_subscriber(subscriber)
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), 200);
        let logs = captured.text();
        let line = logs
            .lines()
            .find(|line| line.contains("source_discovery") && line.contains("API request completed"))
            .expect(&logs);
        for fact in [
            "status=200",
            "elapsed_ms",
            "slowest_stage",
            "producer_outcomes=",
            "addon:1=ok(2)",
            "addon:2=empty(0)",
            "addon:3=timeout(0)",
            "addon:4=error(0)",
            "producer-",
            "producers_ok=1",
            "producers_empty=1",
            "producers_timeout=1",
            "producers_error=2",
            "producer_streams=2",
        ] {
            assert!(line.contains(fact), "missing {fact} in {line}");
        }
        for secret in [
            "http",
            "://",
            "addon.invalid",
            "source.invalid",
            "private-token",
            "api_key",
            "secret-query",
            "token=",
            "secret-token",
            "password=",
            "query-secret",
            "Bearer",
        ] {
            assert!(!logs.contains(secret), "log leaked {secret}: {logs}");
        }
    }

    #[test]
    fn diagnostic_fields_do_not_include_paths_queries_or_credentials() {
        assert_eq!(operation("PUT", "/api/profiles/7/progress"), "progress_write");
        assert_eq!(operation("PUT", "/api/profiles/7/library"), "library_write");
        assert_eq!(operation("DELETE", "/api/profiles/7/library/movie/x"), "library_write");
        assert_eq!(operation("GET", "/api/profiles/7/library"), "api_other");
        assert_eq!(operation("GET", "/api/profiles/7/library/membership"), "api_other");
        assert_eq!(
            operation("POST", "/api/playback/private-token/heartbeat"),
            "playback_heartbeat"
        );
        assert_eq!(operation("GET", "/api/something/private-password"), "api_other");
        let value = tag("private-token");
        assert_eq!(value.len(), 16);
        assert!(!value.contains("private-token"));
    }
}
