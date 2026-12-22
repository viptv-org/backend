use super::*;

const REQUEST_WRITE_INTERVAL: i64 = 60;

pub(crate) fn record_request(db: &Connection, session_id: &str, client: Option<String>) {
    let prev: Option<(Option<String>, Option<i64>)> = db
        .prepare_cached("SELECT client,last_request FROM auth_session_activity WHERE session_id=?1")
        .and_then(|mut statement| {
            statement
                .query_row([session_id], |row| Ok((row.get(0)?, row.get(1)?)))
                .optional()
        })
        .ok()
        .flatten();
    let (prev_client, prev_last) = prev.unwrap_or((None, None));
    request_seen(db, session_id, client, prev_client.as_deref(), prev_last);
}

pub(crate) async fn record_session_request(app: App, session_id: String, client: Option<String>) {
    if app.read_pool.is_pooled() {
        app.session_activity
            .note_request(&session_id, client.as_deref().unwrap_or(""));
        return;
    }
    let _ = tokio::task::spawn_blocking(move || {
        let Ok(db) = app.db.lock() else {
            return;
        };
        record_request(&db, &session_id, client);
    })
    .await;
}

pub(crate) fn request_seen(
    db: &Connection,
    session_id: &str,
    client: Option<String>,
    stored_client: Option<&str>,
    last_request: Option<i64>,
) {
    let now = now();
    let client_changed = client.as_deref().is_some_and(|client| Some(client) != stored_client);
    if !client_changed && last_request.is_some_and(|last| now - last < REQUEST_WRITE_INTERVAL) {
        return;
    }
    if let Err(error) = db.execute(
        "INSERT INTO auth_session_activity(session_id,client,last_request) VALUES(?1,?2,?3) ON CONFLICT(session_id) DO UPDATE SET client=COALESCE(excluded.client,client),last_request=excluded.last_request",
        params![session_id, client, now],
    ) {
        tracing::warn!(%error, "Session activity write failed");
    }
}

pub(crate) async fn progress_written(app: App, session_id: String) {
    let _ = tokio::task::spawn_blocking(move || {
        let Ok(db) = app.db.lock() else { return };
        if let Err(error) = db.execute(
            "INSERT INTO auth_session_activity(session_id,last_request,last_progress) VALUES(?1,?2,?2) ON CONFLICT(session_id) DO UPDATE SET last_progress=excluded.last_progress",
            params![session_id, now()],
        ) {
            tracing::warn!(%error, "Session activity write failed");
        }
    })
    .await;
}

pub fn devices_report_read_only(path: &std::path::Path) -> rusqlite::Result<String> {
    let db = Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(std::time::Duration::from_secs(5))?;
    db.pragma_update(None, "query_only", true)?;
    devices_report(&db)
}

pub fn devices_report(db: &Connection) -> rusqlite::Result<String> {
    let mut statement = db.prepare(
        "SELECT s.id,a.username,s.kind,s.device_name,v.client,v.last_request,v.last_progress FROM auth_sessions s JOIN auth_accounts a ON a.id=s.account_id LEFT JOIN auth_session_activity v ON v.session_id=s.id WHERE s.refresh_expires>?1 ORDER BY COALESCE(v.last_request,0) DESC,s.created_at DESC",
    )?;
    let rows = statement
        .query_map([now()], |row| {
            Ok([
                crate::gateway::diagnostics::tag(&row.get::<_, String>(0)?),
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?.chars().filter(|character| !character.is_control()).collect(),
                row.get::<_, Option<String>>(4)?.unwrap_or_else(|| "-".into()),
                time(row.get(5)?),
                time(row.get(6)?),
            ])
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let header = ["DEVICE_TAG", "ACCOUNT", "KIND", "DEVICE", "CLIENT", "LAST_REQUEST", "LAST_PROGRESS"].map(String::from);
    let table = std::iter::once(header).chain(rows).collect::<Vec<_>>();
    let widths: Vec<usize> = (0..7)
        .map(|column| table.iter().map(|row| row[column].chars().count()).max().unwrap_or(0))
        .collect();
    Ok(table
        .iter()
        .map(|row| {
            row.iter()
                .zip(&widths)
                .map(|(cell, width)| format!("{cell:<width$}"))
                .collect::<Vec<_>>()
                .join("  ")
                .trim_end()
                .to_owned()
                + "\n"
        })
        .collect())
}

fn time(seconds: Option<i64>) -> String {
    seconds
        .and_then(|seconds| chrono::DateTime::from_timestamp(seconds, 0))
        .map(|time| time.format("%Y-%m-%d %H:%M:%SZ").to_string())
        .unwrap_or_else(|| "-".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::capture_logs;
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;
    use tracing::instrument::WithSubscriber;

    fn progress_body() -> Value {
        json!({"record":{
            "identity":{"id":"opaque-one","kind":"series","ids":[],"episode":{"order":"aired","season":1,"episode":1},"edition":null},
            "provider_id":"fixture","title":"Show","poster":null,"landscape":null,
            "position_millis":90_000,"duration_millis":1_000_000,"updated_at_millis":0,"completed_at_millis":null,
            "parent_identity":{"id":"show","kind":"series","ids":[],"episode":null,"edition":null}
        },"ended":false})
    }

    async fn send(app: &App, method: &str, path: &str, client: &str, body: Value, subscriber: tracing::Dispatch) -> u16 {
        crate::router(app.clone())
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header("authorization", "Bearer member-token-1")
                    .header("content-type", "application/json")
                    .header("x-viptv-client", client)
                    .body(if body.is_null() { Body::empty() } else { Body::from(body.to_string()) })
                    .unwrap(),
            )
            .with_subscriber(subscriber)
            .await
            .unwrap()
            .status()
            .as_u16()
    }

    fn activity(app: &App) -> (Option<String>, i64, Option<i64>) {
        app.db
            .lock()
            .unwrap()
            .query_row("SELECT client,last_request,last_progress FROM auth_session_activity WHERE session_id='s1'", [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
    }

    #[tokio::test]
    async fn progress_write_logs_device_and_client_and_records_activity() {
        let app = crate::auth_integration_tests::fixture();
        app.db.lock().unwrap().execute("UPDATE auth_sessions SET device_name='VIPTV · AFTLAS01' WHERE id='s1'", []).unwrap();
        let (subscriber, captured) = capture_logs(tracing::Level::INFO);
        let status = send(&app, "PUT", "/api/profiles/1/progress", "android-tv/0.1.2589+b006f28", progress_body(), subscriber).await;
        assert_eq!(status, 200, "{}", captured.text());
        let logs = captured.text();
        let line = logs.lines().find(|line| line.contains("progress_write") && line.contains("API request completed")).expect(&logs);
        for fact in [
            format!("device_tag={}", crate::gateway::diagnostics::tag("s1")),
            "device=\"VIPTV · AFTLAS01\"".to_owned(),
            "client=\"android-tv/0.1.2589+b006f28\"".to_owned(),
        ] {
            assert!(line.contains(&fact), "missing {fact} in {line}");
        }
        let (client, last_request, last_progress) = activity(&app);
        assert_eq!(client.as_deref(), Some("android-tv/0.1.2589+b006f28"));
        assert!(last_request > 0);
        assert!(last_progress.is_some());
        let report = devices_report(&app.db.lock().unwrap()).unwrap();
        let row = report.lines().find(|line| line.contains("AFTLAS01")).expect(&report);
        assert!(row.contains("android-tv/0.1.2589+b006f28") && row.contains(&crate::gateway::diagnostics::tag("s1")), "{report}");
    }

    #[tokio::test]
    async fn devices_report_reads_a_live_database_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("viptv.sqlite");
        let app = crate::test_support::app_with_db(Connection::open(&path).unwrap());
        let server = app.db.lock().unwrap();
        server.execute("INSERT INTO auth_accounts(id,username,password_hash,role,recovery_hash,created_at) VALUES(1,'qa','unused','owner','unused',0)", []).unwrap();
        server.execute("INSERT INTO auth_sessions(id,account_id,access_hash,refresh_hash,csrf_hash,kind,device_name,access_expires,refresh_expires,created_at) VALUES('tv',1,'a','r','c','device','VIPTV · AFTLAS01',?1,?1,0)", [now() + 3600]).unwrap();
        request_seen(&server, "tv", Some("android-tv/0.1.2589+b006f28".into()), None, None);
        server.execute_batch("BEGIN IMMEDIATE; UPDATE auth_accounts SET name='held';").unwrap();
        let report = devices_report_read_only(&path).unwrap();
        let row = report.lines().find(|line| line.contains("AFTLAS01")).expect(&report);
        assert!(row.contains("android-tv/0.1.2589+b006f28") && row.contains(&crate::gateway::diagnostics::tag("tv")), "{report}");
        server.execute_batch("COMMIT;").unwrap();
        let empty = dir.path().join("empty.sqlite");
        std::fs::write(&empty, b"").unwrap();
        assert!(devices_report_read_only(&empty).is_err());
        assert_eq!(std::fs::metadata(&empty).unwrap().len(), 0);
    }

    #[tokio::test]
    async fn activity_is_recorded_for_cookie_and_bearer_requests() {
        let app = crate::auth_integration_tests::fixture();
        let router = crate::router(app.clone());
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/profiles")
                    .header("cookie", "viptv_session=member-token-1")
                    .header("x-viptv-client", "web/1.0")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), 200);
        let row: (Option<String>, i64) = app
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT client,last_request FROM auth_session_activity WHERE session_id='s1'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(row.0.as_deref(), Some("web/1.0"));
        assert!(row.1 > 0);
        let token = "device-token-1";
        app.db
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO auth_sessions(id,account_id,access_hash,refresh_hash,csrf_hash,profile_id,kind,device_name,access_expires,refresh_expires,created_at) VALUES('device-1',1,?1,'refresh-device','csrf-device',1,'device','TV',?2,?3,0)",
                params![hash(token), now() + 3600, DEVICE_EXPIRY],
            )
            .unwrap();
        let response = router
            .oneshot(
                Request::builder()
                    .uri("/api/profiles")
                    .header("authorization", format!("Bearer {token}"))
                    .header("x-viptv-client", "android-tv/1.0")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), 200);
        let recorded: (Option<String>, i64) = app
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT client,last_request FROM auth_session_activity WHERE session_id='device-1'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(recorded.0.as_deref(), Some("android-tv/1.0"));
        assert!(recorded.1 > 0);
    }

    #[tokio::test]
    async fn invalid_client_header_is_dropped_from_logs_and_activity() {
        let app = crate::auth_integration_tests::fixture();
        let (subscriber, captured) = capture_logs(tracing::Level::INFO);
        let status = send(&app, "PUT", "/api/profiles/1/progress", "android-tv/1.0 secret@example", progress_body(), subscriber).await;
        assert_eq!(status, 200);
        let logs = captured.text();
        assert!(logs.contains("client=\"\""), "{logs}");
        assert!(!logs.contains("secret"), "{logs}");
        assert_eq!(activity(&app).0, None);
    }

    #[tokio::test]
    async fn request_activity_is_throttled_but_client_changes_are_recorded() {
        let app = crate::auth_integration_tests::fixture();
        let db = app.db.lock().unwrap();
        request_seen(&db, "s1", Some("web/1".into()), None, None);
        db.execute("UPDATE auth_session_activity SET last_request=last_request-10", []).unwrap();
        let (_, stamp, _) = { drop(db); activity(&app) };
        let db = app.db.lock().unwrap();
        request_seen(&db, "s1", None, Some("web/1"), Some(stamp));
        request_seen(&db, "s1", Some("web/1".into()), Some("web/1"), Some(stamp));
        drop(db);
        assert_eq!(activity(&app), (Some("web/1".into()), stamp, None));
        let db = app.db.lock().unwrap();
        request_seen(&db, "s1", Some("web/2".into()), Some("web/1"), Some(stamp));
        drop(db);
        let (client, refreshed, _) = activity(&app);
        assert_eq!(client.as_deref(), Some("web/2"));
        assert!(refreshed > stamp);
    }
}
