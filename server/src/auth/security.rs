use super::*;
use axum::http::HeaderValue;

pub(crate) struct Reply {
    status: StatusCode,
    body: Value,
    cookies: Option<(String, String)>,
    retry_after: Option<i64>,
}
impl Reply {
    pub(crate) fn ok(body: Value) -> Self {
        Self {
            status: StatusCode::OK,
            body,
            cookies: None,
            retry_after: None,
        }
    }
    pub(crate) fn signed_in(body: Value, cookies: Option<(String, String)>) -> Self {
        Self {
            cookies,
            ..Self::ok(body)
        }
    }
    pub(crate) fn fail(status: StatusCode, code: &str, message: &str) -> Self {
        Self::ok(json!({"error": message, "error_code": code})).with_status(status)
    }
    pub(crate) fn locked(retry_after: Option<i64>) -> Self {
        Self {
            retry_after: Some(retry_after.unwrap_or(60).max(1)),
            ..Self::fail(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                "Too many attempts. Wait a minute and try again.",
            )
        }
    }
    pub(crate) fn secret_store_missing() -> Self {
        Self::fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "secret_store_not_configured",
            "The server's encryption keyring is not configured.",
        )
    }
    pub(crate) fn with_status(mut self, status: StatusCode) -> Self {
        self.status = status;
        self
    }
    pub(crate) fn with(mut self, key: &str, value: Value) -> Self {
        self.body[key] = value;
        self
    }
    pub(crate) fn into_error(self) -> (ApiError, Option<i64>) {
        (ApiError::structured(self.status, self.body), self.retry_after)
    }
    pub(crate) fn into_response(self) -> Response {
        let mut r = response(self.body, self.cookies);
        *r.status_mut() = self.status;
        if let Some(seconds) = self.retry_after {
            r.headers_mut().insert(
                header::RETRY_AFTER,
                HeaderValue::from_str(&seconds.to_string()).unwrap(),
            );
        }
        r
    }
}

/// Commits every `Reply`, failures included, so attempt counters persist; an `Err` rolls back.
pub(crate) async fn transact(
    app: App,
    work: impl FnOnce(&Connection, &App) -> Result<Reply, ApiError> + Send + 'static,
) -> Response {
    let result = tokio::task::spawn_blocking(move || {
        let mut db = app.db.lock().map_err(|_| unauthorized())?;
        let tx = db.transaction().map_err(crate::db_error)?;
        let reply = work(&tx, &app)?;
        tx.commit().map_err(crate::db_error)?;
        Ok::<_, ApiError>(reply)
    })
    .await;
    match result {
        Ok(Ok(reply)) => reply.into_response(),
        Ok(Err(error)) => auth_error(error),
        Err(_) => auth_error(ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Authentication worker failed".into(),
        )),
    }
}
