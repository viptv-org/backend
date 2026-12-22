use super::*;
use rusqlite::OptionalExtension;

pub(crate) const DAILY_REDIRECT_LIMIT: i64 = 500;
pub(crate) const IMPORT_REDIRECT_LIMIT: i64 = 200;
const UNKNOWN_TTL: i64 = 24 * 60 * 60;
const LOOKUP_NAMESPACES: [&str; 6] = ["mal", "kitsu", "anilist", "anidb", "imdb", "simkl"];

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
    Failed,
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
    if url.query().is_some() || url.fragment().is_some() {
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
    pub(crate) async fn redirect_target(
        &self,
        db: &Arc<Mutex<Connection>>,
        namespace: &str,
        value: &str,
        purpose: RedirectPurpose,
    ) -> Result<RedirectTarget, RedirectMiss> {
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
                Ok(Some(Cached::Found(target))) => return Ok(target),
                Ok(Some(Cached::Unknown)) => return Err(RedirectMiss::Unknown),
                Ok(None) => {}
                Err(_) => return Err(RedirectMiss::Failed),
            }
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
        if status != 301 {
            return Err(RedirectMiss::Failed);
        }
        let Some(location) = location else {
            return Err(RedirectMiss::Invalid);
        };
        match parse_location(&location) {
            Some(ParsedLocation::Found(target)) => {
                store(db, namespace, value, Some(&target), util::now());
                Ok(target)
            }
            Some(ParsedLocation::Unknown) => {
                store(db, namespace, value, None, util::now());
                Err(RedirectMiss::Unknown)
            }
            None => Err(RedirectMiss::Invalid),
        }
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
        location: &'static str,
        calls: Arc<AtomicUsize>,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let server = Router::new()
            .route(
                "/redirect",
                get(move || {
                    let calls = calls.clone();
                    async move {
                        calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        (
                            status,
                            [(axum::http::header::LOCATION, location)],
                        )
                            .into_response()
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
            "https://simkl.com/anime/5000/attack-on-titan",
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
            redirect_server(StatusCode::MOVED_PERMANENTLY, "https://simkl.com/", calls.clone()).await;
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

    #[tokio::test]
    async fn a_wrong_location_is_rejected_and_not_stored() {
        for location in [
            "https://evil.example/anime/5000/attack-on-titan",
            "https://simkl.com/tv/not-a-number",
            "http://simkl.com/anime/5000/attack-on-titan",
        ] {
            let db = test_db();
            let calls = Arc::new(AtomicUsize::new(0));
            let (base, task) =
                redirect_server(StatusCode::MOVED_PERMANENTLY, location, calls.clone()).await;
            let service = Service::fixture_public(&base);
            assert_eq!(
                service
                    .redirect_target(&db, "mal", "100001", RedirectPurpose::General)
                    .await,
                Err(RedirectMiss::Invalid),
                "{location}"
            );
            assert_eq!(
                service
                    .redirect_target(&db, "mal", "100001", RedirectPurpose::General)
                    .await,
                Err(RedirectMiss::Invalid),
                "{location}"
            );
            assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2, "{location}");
            let stored: i64 = db
                .lock()
                .unwrap()
                .query_row("SELECT count(*) FROM simkl_redirects", [], |row| row.get(0))
                .unwrap();
            assert_eq!(stored, 0, "{location}");
            task.abort();
        }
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
            "https://simkl.com/anime/5000/attack-on-titan",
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
            "https://simkl.com/anime/5000/attack-on-titan",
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
