use super::*;
use axum::http::HeaderMap;

const TITLES: u32 = 24;
const REVISIONS: [&str; 4] = ["library", "configuration", "addons", "policy"];

#[derive(Deserialize)]
pub(crate) struct Question {
    refresh_token: String,
    profile: String,
    #[serde(default)]
    known_revisions: HashMap<String, String>,
}

pub(crate) async fn ask(
    State(app): State<App>,
    headers: HeaderMap,
    axum::Json(question): axum::Json<Question>,
) -> Response {
    if let Err(error) = auth::device_origin(&headers) {
        return auth::auth_error(error);
    }
    let renewals = auth::endpoint_global_limit("/auth/device/refresh");
    if let Err(refusal) =
        auth::passkeys::enforce_limits(&app, "/v4/home-screen", &question.refresh_token, renewals, 30).await
    {
        return refusal;
    }
    match blocking(move || answer(app, &question)).await {
        Ok(answer) => axum::Json(answer).into_response(),
        Err(error) => auth::auth_error(error),
    }
}

fn answer(app: App, question: &Question) -> Result<Value, ApiError> {
    let token = auth::hash(&question.refresh_token);
    let session = app
        .read_pool
        .with(|db| crate::db_pool::lookup_device_by_refresh(db, &token))??
        .ok_or_else(auth::unauthorized)?;
    auth::successor_used(&app, &session)?;
    let shown = session.profile_presentation_complete && !session.restricted;
    let selected = session.principal.profile_id().filter(|id| id.to_string() == question.profile);
    let Some(profile) = selected.filter(|_| shown) else {
        return Ok(json!({"row":"clear"}));
    };
    let lease = ResourceLease {
        policy_revision: session.policy_revision,
        principal: session.principal,
        session_id: Some(session.session_id),
    };
    let app = app.with_lease(lease.clone());
    let mut current = revisions::snapshot_fresh(&app, profile)?;
    if REVISIONS.iter().all(|key| question.known_revisions.get(*key).map(String::as_str) == current[*key].as_str()) {
        return Ok(json!({"row":"unchanged"}));
    }
    let page = continuation::snapshot(&app, &lease, profile, 0, TITLES)?;
    let revisions: serde_json::Map<_, _> =
        REVISIONS.iter().map(|key| ((*key).to_owned(), current[*key].take())).collect();
    Ok(json!({"row":"titles","revisions":revisions,"continuation":page}))
}
