use super::*;
use rusqlite::OptionalExtension;

pub(crate) const DAILY_REDIRECT_LIMIT: i64 = 500;
pub(crate) const IMPORT_REDIRECT_LIMIT: i64 = 200;
const UNKNOWN_TTL: i64 = 24 * 60 * 60;
const UNREADABLE_PAUSE: Duration = Duration::from_secs(60 * 60);
const LOOKUP_NAMESPACES: [&str; 5] = ["mal", "kitsu", "anilist", "anidb", "imdb"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RedirectPurpose {
    General,
    Import,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RedirectTarget {
    pub(crate) kind: String,
    pub(crate) id: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RedirectMiss {
    Unknown,
    Refused,
    Limit,
    Invalid,
    Unreadable,
    Failed,
}

#[derive(Clone, Debug)]
pub(crate) struct VerifiedRecord {
    pub(crate) kind: String,
    pub(crate) id: u64,
    pub(crate) document: Arc<Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VerifiedMiss {
    Unknown,
    Refused,
    Limit,
    Invalid,
    Unreadable,
    Unavailable,
}

impl From<RedirectMiss> for VerifiedMiss {
    fn from(miss: RedirectMiss) -> Self {
        match miss {
            RedirectMiss::Unknown => Self::Unknown,
            RedirectMiss::Refused => Self::Refused,
            RedirectMiss::Limit => Self::Limit,
            RedirectMiss::Invalid => Self::Invalid,
            RedirectMiss::Unreadable => Self::Unreadable,
            RedirectMiss::Failed => Self::Unavailable,
        }
    }
}

#[derive(Default)]
pub(super) struct Unreadable {
    logged: std::collections::HashSet<&'static str>,
    paused_until: HashMap<(String, String), tokio::time::Instant>,
}

impl Unreadable {
    fn paused(&self, namespace: &str, value: &str, now: tokio::time::Instant) -> bool {
        self.paused_until
            .get(&(namespace.to_owned(), value.to_owned()))
            .is_some_and(|until| now < *until)
    }

    fn pause(&mut self, namespace: &str, value: &str, now: tokio::time::Instant) {
        self.paused_until.retain(|_, until| now < *until);
        self.paused_until.insert(
            (namespace.to_owned(), value.to_owned()),
            now + UNREADABLE_PAUSE,
        );
    }
}

enum Attempt {
    Verified(VerifiedRecord),
    UnverifiedStored,
    UnverifiedFresh,
    Failed(VerifiedMiss),
}

pub(crate) fn init(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS simkl_redirects(
            namespace TEXT NOT NULL,
            value TEXT NOT NULL,
            kind TEXT,
            simkl_id INTEGER,
            unknown INTEGER NOT NULL DEFAULT 0,
            resolved_at INTEGER NOT NULL,
            PRIMARY KEY(namespace, value)
        );
        CREATE TABLE IF NOT EXISTS simkl_redirect_quota(
            day INTEGER PRIMARY KEY,
            total INTEGER NOT NULL DEFAULT 0,
            imported INTEGER NOT NULL DEFAULT 0,
            warned INTEGER NOT NULL DEFAULT 0
        );",
    )
}

pub(crate) fn detail_path(kind: &str, id: u64) -> Option<String> {
    let endpoint = match kind {
        "movie" => "movies",
        "tv" => "tv",
        "anime" => "anime",
        _ => return None,
    };
    Some(format!("/{endpoint}/{id}?extended=full"))
}

fn same_external_id(value: &Value, wanted: &str) -> bool {
    value
        .as_str()
        .is_some_and(|value| value == wanted)
        || value
            .as_u64()
            .is_some_and(|value| value.to_string() == wanted)
}

pub(crate) fn record_carries(document: &Value, namespace: &str, value: &str) -> bool {
    let alias = format!("{namespace}_id");
    [
        &document["ids"],
        &document["external_ids"],
        &document["cross_ids"],
        document,
    ]
    .iter()
    .any(|container| {
        same_external_id(&container[namespace], value)
            || same_external_id(&container[alias.as_str()], value)
    })
}

pub(crate) fn invalidate(db: &Arc<Mutex<Connection>>, namespace: &str, value: &str) {
    if let Ok(db) = db.lock() {
        let _ = db.execute(
            "DELETE FROM simkl_redirects WHERE namespace=?1 AND value=?2",
            params![namespace, value],
        );
    }
}

enum Cached {
    Found(RedirectTarget),
    Unknown,
}

fn cached(
    db: &Connection,
    namespace: &str,
    value: &str,
    now: i64,
) -> rusqlite::Result<Option<Cached>> {
    let row: Option<(Option<String>, Option<i64>, i64, i64)> = db
        .query_row(
            "SELECT kind,simkl_id,unknown,resolved_at FROM simkl_redirects WHERE namespace=?1 AND value=?2",
            params![namespace, value],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let Some((kind, simkl_id, unknown, resolved_at)) = row else {
        return Ok(None);
    };
    if unknown != 0 {
        return Ok((now - resolved_at < UNKNOWN_TTL).then_some(Cached::Unknown));
    }
    let Some(kind) = kind else {
        return Ok(None);
    };
    let Some(id) = simkl_id
        .and_then(|id| u64::try_from(id).ok())
        .filter(|id| *id > 0)
    else {
        return Ok(None);
    };
    Ok(Some(Cached::Found(RedirectTarget { kind, id })))
}

fn store(
    db: &Arc<Mutex<Connection>>,
    namespace: &str,
    value: &str,
    target: Option<&RedirectTarget>,
    now: i64,
) {
    let Ok(db) = db.lock() else {
        return;
    };
    let _ = match target {
        Some(target) => db.execute(
            "INSERT INTO simkl_redirects(namespace,value,kind,simkl_id,unknown,resolved_at) VALUES(?1,?2,?3,?4,0,?5) ON CONFLICT(namespace,value) DO UPDATE SET kind=excluded.kind,simkl_id=excluded.simkl_id,unknown=0,resolved_at=excluded.resolved_at",
            params![namespace, value, target.kind, target.id as i64, now],
        ),
        None => db.execute(
            "INSERT INTO simkl_redirects(namespace,value,kind,simkl_id,unknown,resolved_at) VALUES(?1,?2,NULL,NULL,1,?3) ON CONFLICT(namespace,value) DO UPDATE SET kind=NULL,simkl_id=NULL,unknown=1,resolved_at=excluded.resolved_at",
            params![namespace, value, now],
        ),
    };
}

enum QuotaReservation {
    Allowed { total: i64, warn: bool },
    Denied { total: i64, warn: bool },
}

fn day_of(now: i64) -> i64 {
    now.div_euclid(86_400)
}

fn reserve_quota(
    db: &Connection,
    purpose: RedirectPurpose,
    now: i64,
) -> rusqlite::Result<QuotaReservation> {
    let day = day_of(now);
    let _ = db.execute(
        "DELETE FROM simkl_redirect_quota WHERE day<?1",
        params![day - 2],
    );
    db.execute(
        "INSERT INTO simkl_redirect_quota(day,total,imported) VALUES(?1,0,0) ON CONFLICT(day) DO NOTHING",
        params![day],
    )?;
    let imported = matches!(purpose, RedirectPurpose::Import) as i64;
    let changed = db.execute(
        "UPDATE simkl_redirect_quota SET total=total+1,imported=imported+?3 WHERE day=?1 AND total<?2 AND (?3=0 OR imported<?4)",
        params![day, DAILY_REDIRECT_LIMIT, imported, IMPORT_REDIRECT_LIMIT],
    )?;
    let (total, imported): (i64, i64) = db.query_row(
        "SELECT total,imported FROM simkl_redirect_quota WHERE day=?1",
        params![day],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let reached = total >= DAILY_REDIRECT_LIMIT || imported >= IMPORT_REDIRECT_LIMIT;
    let warn = reached
        && db.execute(
            "UPDATE simkl_redirect_quota SET warned=1 WHERE day=?1 AND warned=0",
            params![day],
        )? == 1;
    Ok(if changed == 1 {
        QuotaReservation::Allowed { total, warn }
    } else {
        QuotaReservation::Denied { total, warn }
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ParsedLocation {
    Found(RedirectTarget),
    Unknown,
}

fn parse_location(location: &str) -> Option<ParsedLocation> {
    let url = url::Url::parse(location).ok()?;
    if url.scheme() != "https" || url.port().is_some() {
        return None;
    }
    let host = url.host_str()?;
    if host != "simkl.com" && host != "www.simkl.com" {
        return None;
    }
    let segments: Vec<&str> = url
        .path()
        .trim_matches('/')
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    if segments.is_empty() {
        return Some(ParsedLocation::Unknown);
    }
    if url.fragment().is_some() {
        return None;
    }
    if segments.len() < 2 || segments.len() > 3 {
        return None;
    }
    let kind = match segments[0] {
        "anime" => "anime",
        "tv" => "tv",
        "movies" => "movie",
        _ => return None,
    };
    let number = segments[1];
    if number.is_empty()
        || number.len() > 18
        || !number.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let id: u64 = number.parse().ok()?;
    if id == 0 {
        return None;
    }
    Some(ParsedLocation::Found(RedirectTarget {
        kind: kind.into(),
        id,
    }))
}

fn valid_lookup(namespace: &str, value: &str) -> bool {
    LOOKUP_NAMESPACES.contains(&namespace)
        && !value.is_empty()
        && value.len() <= 32
        && value.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

/// Dropping a lookup midway spends quota without an answer, so it goes on after `wait` and stores what it finds.
pub(crate) async fn verified_within(
    app: &App,
    namespace: &str,
    value: &str,
    purpose: RedirectPurpose,
    wait: Duration,
) -> Result<VerifiedRecord, VerifiedMiss> {
    use tracing::instrument::WithSubscriber;
    let (simkl, db) = (app.simkl.clone(), app.db.clone());
    let (namespace, value) = (namespace.to_owned(), value.to_owned());
    let lookup = tokio::spawn(
        async move {
            simkl
                .verified_redirect_record(&db, &namespace, &value, purpose)
                .await
        }
        .with_current_subscriber(),
    );
    match tokio::time::timeout(wait, lookup).await {
        Ok(Ok(result)) => result,
        _ => Err(VerifiedMiss::Unavailable),
    }
}

async fn read_body(mut response: reqwest::Response, limit: usize) -> Option<Vec<u8>> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if body.len() + chunk.len() > limit {
            break;
        }
        body.extend_from_slice(&chunk);
    }
    Some(body)
}

impl Service {
    #[cfg(test)]
    pub(crate) async fn redirect_target(
        &self,
        db: &Arc<Mutex<Connection>>,
        namespace: &str,
        value: &str,
        purpose: RedirectPurpose,
    ) -> Result<RedirectTarget, RedirectMiss> {
        self.redirect_lookup(db, namespace, value, purpose)
            .await
            .map(|(target, _)| target)
    }

    pub(crate) async fn verified_redirect_record(
        &self,
        db: &Arc<Mutex<Connection>>,
        namespace: &str,
        value: &str,
        purpose: RedirectPurpose,
    ) -> Result<VerifiedRecord, VerifiedMiss> {
        let (target, stored) = self
            .redirect_lookup(db, namespace, value, purpose)
            .await
            .map_err(VerifiedMiss::from)?;
        match self
            .verify_redirect_record(db, namespace, value, target, stored)
            .await
        {
            Attempt::Verified(record) => Ok(record),
            Attempt::Failed(miss) => Err(miss),
            Attempt::UnverifiedFresh => Err(VerifiedMiss::Unknown),
            Attempt::UnverifiedStored => {
                let (target, stored) = self
                    .redirect_lookup(db, namespace, value, purpose)
                    .await
                    .map_err(VerifiedMiss::from)?;
                match self
                    .verify_redirect_record(db, namespace, value, target, stored)
                    .await
                {
                    Attempt::Verified(record) => Ok(record),
                    Attempt::Failed(miss) => Err(miss),
                    Attempt::UnverifiedFresh | Attempt::UnverifiedStored => {
                        Err(VerifiedMiss::Unknown)
                    }
                }
            }
        }
    }

    async fn verify_redirect_record(
        &self,
        db: &Arc<Mutex<Connection>>,
        namespace: &str,
        value: &str,
        target: RedirectTarget,
        stored: bool,
    ) -> Attempt {
        let Some(path) = detail_path(&target.kind, target.id) else {
            if stored {
                invalidate(db, namespace, value);
                return Attempt::UnverifiedStored;
            }
            store(db, namespace, value, None, util::now());
            return Attempt::UnverifiedFresh;
        };
        let document = match self.public_document(&path).await {
            Ok(document) => document,
            Err(error) => {
                return Attempt::Failed(if public_gate::is_public_refusal(&error) {
                    VerifiedMiss::Refused
                } else {
                    VerifiedMiss::Unavailable
                })
            }
        };
        if record_carries(&document, namespace, value) {
            Attempt::Verified(VerifiedRecord {
                kind: target.kind,
                id: target.id,
                document,
            })
        } else if stored {
            invalidate(db, namespace, value);
            Attempt::UnverifiedStored
        } else {
            store(db, namespace, value, None, util::now());
            Attempt::UnverifiedFresh
        }
    }

    async fn redirect_lookup(
        &self,
        db: &Arc<Mutex<Connection>>,
        namespace: &str,
        value: &str,
        purpose: RedirectPurpose,
    ) -> Result<(RedirectTarget, bool), RedirectMiss> {
        if !valid_lookup(namespace, value) {
            return Err(RedirectMiss::Invalid);
        }
        if !self.public_configured() {
            return Err(RedirectMiss::Refused);
        }
        let now = util::now();
        {
            let Ok(guard) = db.lock() else {
                return Err(RedirectMiss::Failed);
            };
            match cached(&guard, namespace, value, now) {
                Ok(Some(Cached::Found(target))) => return Ok((target, true)),
                Ok(Some(Cached::Unknown)) => return Err(RedirectMiss::Unknown),
                Ok(None) => {}
                Err(_) => return Err(RedirectMiss::Failed),
            }
        }
        if self
            .unreadable
            .lock()
            .is_ok_and(|held| held.paused(namespace, value, tokio::time::Instant::now()))
        {
            return Err(RedirectMiss::Unreadable);
        }
        let kind = public_gate::endpoint_kind("/redirect");
        if self.public_gate.paused(kind, tokio::time::Instant::now()) {
            return Err(RedirectMiss::Refused);
        }
        let reservation = {
            let Ok(guard) = db.lock() else {
                return Err(RedirectMiss::Failed);
            };
            reserve_quota(&guard, purpose, now)
        };
        match reservation {
            Ok(QuotaReservation::Allowed { total, warn }) => {
                if warn {
                    self.log_redirect_limit(if total >= DAILY_REDIRECT_LIMIT {
                        "daily total"
                    } else {
                        "import share"
                    });
                }
            }
            Ok(QuotaReservation::Denied { total, warn, .. }) => {
                if warn {
                    self.log_redirect_limit(if total >= DAILY_REDIRECT_LIMIT {
                        "daily total"
                    } else {
                        "import share"
                    });
                }
                return Err(RedirectMiss::Limit);
            }
            Err(_) => return Err(RedirectMiss::Failed),
        }
        {
            let mut next = self.next.lock().await;
            tokio::time::sleep_until(*next).await;
            *next = tokio::time::Instant::now() + Duration::from_millis(125);
        }
        let client_id = self
            .client_id
            .as_deref()
            .ok_or(RedirectMiss::Refused)?;
        let url = format!("{}/redirect?to=simkl&{namespace}={value}", self.base);
        let response = self
            .client
            .get(url)
            .header("simkl-api-key", client_id)
            .header("app-name", "viptv")
            .header("app-version", env!("CARGO_PKG_VERSION"))
            .send()
            .await
            .map_err(|_| RedirectMiss::Failed)?;
        let status = response.status().as_u16();
        let location = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .map(|value| value.to_owned());
        if matches!(status, 401 | 403 | 412) {
            let body = read_body(response, 64 * 1024).await.unwrap_or_default();
            let document = serde_json::from_slice::<Value>(&body).ok();
            let reason = public_gate::refusal_reason_from_response(status, document.as_ref())
                .unwrap_or_else(|| format!("http_{status}"));
            self.public_gate
                .refuse(kind, tokio::time::Instant::now(), &reason);
            return Err(RedirectMiss::Refused);
        }
        let _ = read_body(response, 4096).await;
        if matches!(status, 408 | 429 | 500..=599) {
            return Err(RedirectMiss::Failed);
        }
        if status != 301 {
            return Err(self.unreadable(namespace, value, status, "unexpected_status"));
        }
        let Some(location) = location else {
            return Err(self.unreadable(namespace, value, status, "no_link"));
        };
        match parse_location(&location) {
            Some(ParsedLocation::Found(target)) => {
                store(db, namespace, value, Some(&target), util::now());
                Ok((target, false))
            }
            Some(ParsedLocation::Unknown) => {
                store(db, namespace, value, None, util::now());
                Err(RedirectMiss::Unknown)
            }
            None => Err(self.unreadable(namespace, value, status, "unknown_link")),
        }
    }

    /// The link carries the client ID, so the log names the fault only.
    fn unreadable(
        &self,
        namespace: &str,
        value: &str,
        status: u16,
        fault: &'static str,
    ) -> RedirectMiss {
        let first = self.unreadable.lock().is_ok_and(|mut held| {
            held.pause(namespace, value, tokio::time::Instant::now());
            held.logged.insert(fault)
        });
        if first {
            tracing::warn!(
                fault,
                status,
                namespace,
                value,
                "Simkl answered a lookup in a form the server can't read; later answers like it aren't logged"
            );
        }
        RedirectMiss::Unreadable
    }

    fn log_redirect_limit(&self, reason: &str) {
        tracing::warn!(
            reason,
            daily_limit = DAILY_REDIRECT_LIMIT,
            import_limit = IMPORT_REDIRECT_LIMIT,
            "Simkl /redirect lookup quota reached; public mappings pause until tomorrow"
        );
    }
}

#[cfg(test)]
pub(crate) mod fixture {
    use super::*;
    use axum::response::IntoResponse;

    /// The address of a page as Simkl returns it; "" is the page for an id it doesn't know.
    pub(crate) fn link(page: &str) -> String {
        format!("https://simkl.com/{page}?client_id={}", client::FIXTURE_CLIENT_ID)
    }

    pub(crate) fn answer(page: &str) -> axum::response::Response {
        (
            StatusCode::MOVED_PERMANENTLY,
            [(axum::http::header::LOCATION, link(page))],
        )
            .into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::response::IntoResponse;
    use axum::routing::get;
    use axum::Router;
    use std::sync::atomic::AtomicUsize;

    fn test_db() -> Arc<Mutex<Connection>> {
        let conn = Connection::open_in_memory().unwrap();
        init(&conn).unwrap();
        Arc::new(Mutex::new(conn))
    }

    fn file_db(path: &std::path::Path) -> Arc<Mutex<Connection>> {
        let conn = Connection::open(path).unwrap();
        init(&conn).unwrap();
        Arc::new(Mutex::new(conn))
    }

    async fn redirect_server(
        status: StatusCode,
        location: impl Into<Option<String>>,
        calls: Arc<AtomicUsize>,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let location = location.into();
        let server = Router::new()
            .route(
                "/redirect",
                get(move || {
                    let calls = calls.clone();
                    let location = location.clone();
                    async move {
                        calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        let mut response = status.into_response();
                        if let Some(location) = location {
                            response
                                .headers_mut()
                                .insert(axum::http::header::LOCATION, location.parse().unwrap());
                        }
                        response
                    }
                }),
            )
            .fallback(|method: axum::http::Method, uri: axum::http::Uri| async move {
                if crate::test_support::is_port_probe(&method, uri.path()) {
                    StatusCode::OK
                } else {
                    StatusCode::NOT_FOUND
                }
            });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = crate::test_support::spawn(async move {
            axum::serve(listener, server).await.unwrap()
        });
        (format!("http://{address}"), task)
    }

    #[tokio::test]
    async fn a_found_redirect_survives_a_restart() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("simkl.sqlite");
        let calls = Arc::new(AtomicUsize::new(0));
        let (base, task) = redirect_server(
            StatusCode::MOVED_PERMANENTLY,
            fixture::link("anime/5000/attack-on-titan"),
            calls.clone(),
        )
        .await;
        {
            let db = file_db(&path);
            let service = Service::fixture_public(&base);
            let target = service
                .redirect_target(&db, "kitsu", "11", RedirectPurpose::General)
                .await
                .unwrap();
            assert_eq!(
                target,
                RedirectTarget {
                    kind: "anime".into(),
                    id: 5000
                }
            );
            assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        }
        {
            let db = file_db(&path);
            let service = Service::fixture_public(&base);
            let target = service
                .redirect_target(&db, "kitsu", "11", RedirectPurpose::General)
                .await
                .unwrap();
            assert_eq!(target.id, 5000);
            assert_eq!(
                calls.load(std::sync::atomic::Ordering::SeqCst),
                1,
                "a restart asked Simkl again"
            );
            invalidate(&db, "kitsu", "11");
            service
                .redirect_target(&db, "kitsu", "11", RedirectPurpose::General)
                .await
                .unwrap();
            assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
        }
        task.abort();
    }

    #[tokio::test]
    async fn an_unknown_redirect_is_stored_for_a_day() {
        let db = test_db();
        let calls = Arc::new(AtomicUsize::new(0));
        let (base, task) =
            redirect_server(StatusCode::MOVED_PERMANENTLY, fixture::link(""), calls.clone()).await;
        let service = Service::fixture_public(&base);
        assert_eq!(
            service
                .redirect_target(&db, "mal", "999999999", RedirectPurpose::General)
                .await,
            Err(RedirectMiss::Unknown)
        );
        assert_eq!(
            service
                .redirect_target(&db, "mal", "999999999", RedirectPurpose::General)
                .await,
            Err(RedirectMiss::Unknown)
        );
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        db.lock()
            .unwrap()
            .execute(
                "UPDATE simkl_redirects SET resolved_at=?1 WHERE namespace='mal' AND value='999999999'",
                params![util::now() - UNKNOWN_TTL - 1],
            )
            .unwrap();
        assert_eq!(
            service
                .redirect_target(&db, "mal", "999999999", RedirectPurpose::General)
                .await,
            Err(RedirectMiss::Unknown)
        );
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
        task.abort();
    }

    #[test]
    fn a_link_is_read_with_its_query_and_checked_as_strictly_as_without() {
        let found = |kind: &str, id| {
            Some(ParsedLocation::Found(RedirectTarget {
                kind: kind.into(),
                id,
            }))
        };
        for (link, expected) in [
            (fixture::link("anime/37089/cowboy-bebop"), found("anime", 37089)),
            (fixture::link("movies/42"), found("movie", 42)),
            (fixture::link("tv/7/show"), found("tv", 7)),
            (fixture::link(""), Some(ParsedLocation::Unknown)),
            (
                fixture::link("anime/5000/show").replace("simkl.com", "www.simkl.com"),
                found("anime", 5000),
            ),
            ("https://simkl.com/anime/5000/show".into(), found("anime", 5000)),
            (fixture::link("anime/5000/show") + "#top", None),
            (fixture::link("anime/5000/show").replace("https:", "http:"), None),
            (
                fixture::link("anime/5000/show").replace("simkl.com", "simkl.com:8443"),
                None,
            ),
            (
                fixture::link("anime/5000/show").replace("simkl.com", "simkl.com.evil.example"),
                None,
            ),
            (
                "https://evil.example/anime/5000/show?next=https://simkl.com/anime/5000".into(),
                None,
            ),
            (fixture::link("anime/5000/show/episodes"), None),
            (fixture::link("anime"), None),
            (fixture::link("anime/0/show"), None),
            (fixture::link("tv/not-a-number"), None),
            (fixture::link("users/5000/name"), None),
        ] {
            assert_eq!(parse_location(&link), expected, "{link}");
        }
    }

    fn stored_rows(db: &Arc<Mutex<Connection>>) -> Vec<String> {
        let db = db.lock().unwrap();
        let mut query = db
            .prepare("SELECT namespace||' '||value||' '||COALESCE(kind,'-')||' '||COALESCE(simkl_id,0)||' '||unknown FROM simkl_redirects ORDER BY 1")
            .unwrap();
        let rows = query
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        rows
    }

    #[tokio::test]
    async fn an_unreadable_answer_is_logged_once_per_fault_and_not_asked_again() {
        use std::sync::atomic::Ordering;
        use tracing::instrument::WithSubscriber;
        let moved = StatusCode::MOVED_PERMANENTLY;
        for (status, location, fault) in [
            (moved, Some(fixture::link("anime/5000/show") + "#top"), "unknown_link"),
            (moved, Some(fixture::link("tv/not-a-number")), "unknown_link"),
            (moved, None, "no_link"),
            (StatusCode::FOUND, Some(fixture::link("anime/5000/show")), "unexpected_status"),
            (StatusCode::OK, None, "unexpected_status"),
        ] {
            let case = format!("{status} {location:?}");
            let db = test_db();
            let calls = Arc::new(AtomicUsize::new(0));
            let (base, task) = redirect_server(status, location, calls.clone()).await;
            let service = Service::fixture_public(&base);
            let (subscriber, captured) = crate::test_support::capture_logs(tracing::Level::INFO);
            async {
                for value in ["100001", "100001", "100002", "100001", "100002"] {
                    assert_eq!(
                        service
                            .redirect_target(&db, "mal", value, RedirectPurpose::General)
                            .await,
                        Err(RedirectMiss::Unreadable),
                        "{case}"
                    );
                }
            }
            .with_subscriber(subscriber)
            .await;
            task.abort();
            assert_eq!(calls.load(Ordering::SeqCst), 2, "each id is asked once: {case}");
            assert_eq!(stored_rows(&db), Vec::<String>::new(), "{case}");
            let logs = captured.text();
            assert_eq!(logs.matches("the server can't read").count(), 1, "{case}: {logs}");
            assert!(logs.contains(fault), "{case}: {logs}");
            assert!(!logs.contains(client::FIXTURE_CLIENT_ID), "{case}: {logs}");
        }
    }

    #[tokio::test]
    async fn each_fault_is_logged_and_an_outage_is_asked_again() {
        use std::sync::atomic::Ordering;
        use tracing::instrument::WithSubscriber;
        let db = test_db();
        let calls = Arc::new(AtomicUsize::new(0));
        let (unreadable, first) =
            redirect_server(StatusCode::MOVED_PERMANENTLY, None, calls.clone()).await;
        let (changed, second) =
            redirect_server(StatusCode::FOUND, fixture::link("tv/7/show"), calls.clone()).await;
        let (down, third) =
            redirect_server(StatusCode::SERVICE_UNAVAILABLE, None, calls.clone()).await;
        let mut service = Service::fixture_public(&unreadable);
        let (subscriber, captured) = crate::test_support::capture_logs(tracing::Level::WARN);
        async {
            for (base, value, expected) in [
                (&unreadable, "1", RedirectMiss::Unreadable),
                (&changed, "2", RedirectMiss::Unreadable),
                (&down, "3", RedirectMiss::Failed),
                (&down, "3", RedirectMiss::Failed),
            ] {
                service.base = base.clone();
                assert_eq!(
                    service
                        .redirect_target(&db, "mal", value, RedirectPurpose::General)
                        .await,
                    Err(expected),
                    "{value}"
                );
            }
        }
        .with_subscriber(subscriber)
        .await;
        for task in [first, second, third] {
            task.abort();
        }
        assert_eq!(calls.load(Ordering::SeqCst), 4);
        let logs = captured.text();
        assert_eq!(logs.matches("the server can't read").count(), 2, "{logs}");
        assert!(logs.contains("no_link") && logs.contains("unexpected_status"), "{logs}");
    }

    #[test]
    fn an_unreadable_answer_is_asked_again_after_the_pause() {
        let mut held = Unreadable::default();
        let start = tokio::time::Instant::now();
        held.pause("mal", "1", start);
        assert!(held.paused("mal", "1", start + UNREADABLE_PAUSE - Duration::from_secs(1)));
        assert!(!held.paused("mal", "1", start + UNREADABLE_PAUSE));
        assert!(!held.paused("kitsu", "1", start));
        held.pause("mal", "2", start + UNREADABLE_PAUSE);
        assert_eq!(held.paused_until.len(), 1, "a lookup past its pause is forgotten");
    }

    #[tokio::test]
    async fn the_client_id_in_a_link_is_neither_logged_nor_stored() {
        use tracing::instrument::WithSubscriber;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("simkl.sqlite");
        let db = file_db(&path);
        let calls = Arc::new(AtomicUsize::new(0));
        let (base, task) = redirect_server(
            StatusCode::MOVED_PERMANENTLY,
            fixture::link("anime/5000/attack-on-titan"),
            calls,
        )
        .await;
        let service = Service::fixture_public(&base);
        let (subscriber, captured) = crate::test_support::capture_logs(tracing::Level::INFO);
        let target = service
            .redirect_target(&db, "kitsu", "11", RedirectPurpose::General)
            .with_subscriber(subscriber)
            .await
            .unwrap();
        task.abort();
        assert_eq!(target.id, 5000);
        assert_eq!(stored_rows(&db), vec!["kitsu 11 anime 5000 0"]);
        drop(db);
        let needle = client::FIXTURE_CLIENT_ID.as_bytes();
        let held = std::fs::read(&path).unwrap();
        assert!(!held.windows(needle.len()).any(|window| window == needle));
        assert!(!captured.text().contains(client::FIXTURE_CLIENT_ID));
    }

    #[tokio::test]
    async fn a_lookup_cut_short_still_stores_its_answer() {
        let answers = Arc::new(tokio::sync::Semaphore::new(0));
        let calls = Arc::new(AtomicUsize::new(0));
        let (held, count) = (answers.clone(), calls.clone());
        let server = Router::new()
            .route(
                "/redirect",
                get(move || {
                    let (held, count) = (held.clone(), count.clone());
                    async move {
                        count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        held.acquire().await.unwrap().forget();
                        fixture::answer("anime/5000/show")
                    }
                }),
            )
            .route(
                "/anime/5000",
                get(|| async { axum::Json(json!({"title":"Show","ids":{"simkl":5000,"mal":"1"}})) }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let task = crate::test_support::spawn(async move {
            axum::serve(listener, server).await.unwrap()
        });
        let mut app = crate::test_support::app();
        app.simkl = Arc::new(Service::fixture_public(&base));
        let lookup = |wait| verified_within(&app, "mal", "1", RedirectPurpose::General, wait);
        let cut = lookup(Duration::from_millis(1)).await;
        assert_eq!(cut.map(|record| record.id), Err(VerifiedMiss::Unavailable));
        answers.add_permits(1);
        crate::test_support::eventually("the lookup stores its answer", async || {
            (stored_rows(&app.db) == ["mal 1 anime 5000 0"]).then_some(())
        })
        .await;
        let found = lookup(Duration::from_secs(60)).await;
        assert_eq!(found.map(|record| record.id), Ok(5000));
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        task.abort();
    }

    #[tokio::test]
    async fn the_daily_limit_persists_across_a_restart_and_logs_once() {
        use tracing::instrument::WithSubscriber;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("simkl.sqlite");
        let day = day_of(util::now());
        let calls = Arc::new(AtomicUsize::new(0));
        let (base, task) = redirect_server(
            StatusCode::MOVED_PERMANENTLY,
            fixture::link("anime/5000/attack-on-titan"),
            calls.clone(),
        )
        .await;
        let (subscriber, captured) = crate::test_support::capture_logs(tracing::Level::WARN);
        let (first, second) = async {
            let db = file_db(&path);
            db.lock()
                .unwrap()
                .execute(
                    "INSERT INTO simkl_redirect_quota(day,total,imported) VALUES(?1,499,0)",
                    params![day],
                )
                .unwrap();
            let service = Service::fixture_public(&base);
            let first = service
                .redirect_target(&db, "mal", "100001", RedirectPurpose::General)
                .await;
            drop(db);
            let db = file_db(&path);
            let service = Service::fixture_public(&base);
            let second = service
                .redirect_target(&db, "mal", "100002", RedirectPurpose::General)
                .await;
            (first, second)
        }
        .with_subscriber(subscriber)
        .await;
        assert!(first.is_ok(), "{first:?}");
        assert_eq!(second, Err(RedirectMiss::Limit));
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        let stored: i64 = file_db(&path)
            .lock()
            .unwrap()
            .query_row(
                "SELECT count(*) FROM simkl_redirects WHERE namespace='mal' AND value='100002'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stored, 0);
        let logs = captured.text();
        assert_eq!(
            logs.matches("Simkl /redirect lookup quota reached").count(),
            1,
            "{logs}"
        );
        task.abort();
    }

    #[tokio::test]
    async fn each_endpoint_kind_refusal_is_logged_and_paused_separately() {
        use axum::response::IntoResponse;
        use axum::routing::get;
        use axum::Router;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tracing::instrument::WithSubscriber;
        let searches = Arc::new(AtomicUsize::new(0));
        let redirects = Arc::new(AtomicUsize::new(0));
        let catalogs = Arc::new(AtomicUsize::new(0));
        let search_count = searches.clone();
        let redirect_count = redirects.clone();
        let catalog_count = catalogs.clone();
        let server = Router::new()
            .route(
                "/search/id",
                get(move || {
                    let count = search_count.clone();
                    async move {
                        count.fetch_add(1, Ordering::SeqCst);
                        (
                            StatusCode::UNAUTHORIZED,
                            axum::Json(json!({"error":"user_token_required","code":401})),
                        )
                            .into_response()
                    }
                }),
            )
            .route(
                "/redirect",
                get(move || {
                    let count = redirect_count.clone();
                    async move {
                        count.fetch_add(1, Ordering::SeqCst);
                        (
                            StatusCode::FORBIDDEN,
                            axum::Json(json!({"error":"forbidden","code":403})),
                        )
                            .into_response()
                    }
                }),
            )
            .route(
                "/anime/5000",
                get(move || {
                    let count = catalog_count.clone();
                    async move {
                        count.fetch_add(1, Ordering::SeqCst);
                        axum::Json(json!({"title":"Attack on Titan","ids":{"simkl":5000}}))
                    }
                }),
            )
            .fallback(|method: axum::http::Method, uri: axum::http::Uri| async move {
                if crate::test_support::is_port_probe(&method, uri.path()) {
                    StatusCode::OK
                } else {
                    StatusCode::NOT_FOUND
                }
            });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = crate::test_support::spawn(async move {
            axum::serve(listener, server).await.unwrap()
        });
        let db = test_db();
        let service = Service::fixture_public(&format!("http://{address}"));
        let (subscriber, captured) = crate::test_support::capture_logs(tracing::Level::WARN);
        let (search, paused, redirect, catalog) = async {
            let search = service
                .public_document("/search/id?kitsu=49927")
                .await
                .is_err();
            let paused = service
                .public_document("/search/id?kitsu=43801")
                .await
                .is_err();
            let redirect = service
                .redirect_target(&db, "kitsu", "11", RedirectPurpose::General)
                .await
                .is_err();
            let catalog = service
                .public_document("/anime/5000?extended=full")
                .await
                .is_ok();
            (search, paused, redirect, catalog)
        }
        .with_subscriber(subscriber)
        .await;
        task.abort();
        assert!(search && paused && redirect && catalog);
        assert_eq!(searches.load(Ordering::SeqCst), 1);
        assert_eq!(redirects.load(Ordering::SeqCst), 1);
        assert_eq!(catalogs.load(Ordering::SeqCst), 1);
        let logs = captured.text();
        assert_eq!(
            logs.matches("Simkl refused the application key").count(),
            2,
            "{logs}"
        );
        assert!(logs.contains("user_token_required"), "{logs}");
        assert!(logs.contains("forbidden"), "{logs}");
        assert!(logs.contains("endpoint=search/id"), "{logs}");
        assert!(logs.contains("endpoint=redirect"), "{logs}");
    }

    #[tokio::test]
    async fn the_import_share_leaves_daily_quota_for_other_lookups() {
        let db = test_db();
        let day = day_of(util::now());
        db.lock()
            .unwrap()
            .execute(
                "INSERT INTO simkl_redirect_quota(day,total,imported) VALUES(?1,0,199)",
                params![day],
            )
            .unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let (base, task) = redirect_server(
            StatusCode::MOVED_PERMANENTLY,
            fixture::link("anime/5000/attack-on-titan"),
            calls.clone(),
        )
        .await;
        let service = Service::fixture_public(&base);
        assert!(
            service
                .redirect_target(&db, "kitsu", "100001", RedirectPurpose::Import)
                .await
                .is_ok()
        );
        assert_eq!(
            service
                .redirect_target(&db, "kitsu", "100002", RedirectPurpose::Import)
                .await,
            Err(RedirectMiss::Limit)
        );
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(
            service
                .redirect_target(&db, "mal", "100003", RedirectPurpose::General)
                .await
                .is_ok()
        );
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
        task.abort();
    }
}
