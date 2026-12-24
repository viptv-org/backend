use super::*;
use axum::{
    body::{to_bytes, Body},
    http::{header, Request, StatusCode},
};
use tower::ServiceExt;

pub(super) const RENEWALS: [&str; 2] = ["/api/auth/device/refresh", "/api/v4/boot"];

pub(super) async fn renew(app: &App, path: &str, token: &Value) -> (StatusCode, Value) {
    let request = Request::builder()
        .method("POST")
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({"refresh_token": token}).to_string()))
        .unwrap();
    let response = crate::router(app.clone()).oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1_000_000).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

pub(super) fn device(app: &App, name: &str) -> Value {
    session(&app.db.lock().unwrap(), 1, Some(1), "device", name).unwrap().0
}

fn stored(app: &App) -> (Vec<(String, String)>, Vec<(String, String)>) {
    let db = app.db.lock().unwrap();
    let rows = |sql: &str| {
        let mut query = db.prepare(sql).unwrap();
        let rows = query.query_map([], |row| Ok((row.get(0)?, row.get(1)?))).unwrap();
        rows.collect::<Result<Vec<_>, _>>().unwrap()
    };
    (
        rows("SELECT id,refresh_hash FROM auth_sessions ORDER BY id"),
        rows("SELECT hash,family FROM auth_refresh_used ORDER BY hash"),
    )
}

pub(super) fn sessions(app: &App) -> Vec<String> {
    stored(app).0.into_iter().map(|(id, _)| id).collect()
}

#[tokio::test]
async fn a_refused_renewal_is_committed_on_both_paths() {
    for path in RENEWALS {
        let app = crate::auth_integration_tests::fixture();
        let (tv, other) = (device(&app, "TV"), device(&app, "Other"));
        let before = sessions(&app);
        let (status, renewed) = renew(&app, path, &tv["refresh_token"]).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert_eq!(sessions(&app), before, "{path}");
        let next = renewed["refresh_token"].as_str().or(renewed["tokens"]["refresh_token"].as_str());
        assert_eq!(renew(&app, path, &json!(next)).await.0, StatusCode::OK, "{path}");

        assert_eq!(renew(&app, path, &tv["refresh_token"]).await.0, StatusCode::UNAUTHORIZED, "{path}");
        let left: Vec<_> = before.into_iter().filter(|id| tv["session_id"] != json!(id)).collect();
        assert_eq!(sessions(&app), left, "{path}");
        assert_eq!(renew(&app, path, &other["refresh_token"]).await.0, StatusCode::OK, "{path}");
    }
}

#[tokio::test]
async fn any_other_error_rolls_back_on_both_paths() {
    for path in RENEWALS {
        let app = crate::auth_integration_tests::fixture();
        let tv = device(&app, "TV");
        app.db
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO auth_refresh_used(hash,family,account_id,csrf_hash,kind,expires) VALUES('expired',?1,1,'','device',1)",
                [tv["session_id"].as_str().unwrap()],
            )
            .unwrap();
        let before = stored(&app);
        assert_eq!(renew(&app, path, &json!("unknown")).await.0, StatusCode::UNAUTHORIZED, "{path}");
        assert_eq!(stored(&app), before, "{path}");
        assert_eq!(renew(&app, path, &tv["refresh_token"]).await.0, StatusCode::OK, "{path}");
    }
}
