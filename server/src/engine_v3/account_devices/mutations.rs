use super::*;

fn device_id(id: &str) -> Result<(), account_api::Error> {
    if id.is_empty() || id.len() > 128 || id.chars().any(char::is_control) {
        return Err(ApiError(StatusCode::BAD_REQUEST, "Invalid device identity".into()).into());
    }
    Ok(())
}

fn unavailable() -> account_api::Error {
    ApiError(StatusCode::NOT_FOUND, crate::app_state::MSG_DEVICE_NOT_FOUND.into()).into()
}

pub(crate) async fn remove(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(id): Path<String>,
) -> Result<Response, account_api::Error> {
    device_id(&id)?;
    let current = lease.session_id.clone().ok_or_else(auth::unauthorized)?;
    account_api::run(app, lease, move |db, account| {
        let tx = db.unchecked_transaction().map_err(db_error)?;
        let owned: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM auth_sessions WHERE id=?1 AND account_id=?2 AND kind IN ('browser','device'))",params![id,account],|row| row.get(0)).map_err(db_error)?;
        if !owned {
            return Err(unavailable());
        }
        if id == current {
            return Err(ApiError(StatusCode::CONFLICT,"Use Sign out to leave this browser.".into()).into());
        }
        tx.execute("DELETE FROM auth_sessions WHERE id=?1 AND account_id=?2",params![id,account]).map_err(db_error)?;
        tx.execute("DELETE FROM auth_refresh_used WHERE family=?1 AND account_id=?2",params![id,account]).map_err(db_error)?;
        auth::event(&tx,"session_revoked",Some(account))?;
        tx.commit().map_err(db_error)?;
        Ok(())
    }).await?;
    Ok(auth::response(json!({"signed_out":true}), None))
}

#[derive(Deserialize)]
pub(crate) struct RenameBody {
    name: String,
}

pub(crate) async fn rename(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(id): Path<String>,
    body: Result<axum::Json<RenameBody>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, account_api::Error> {
    device_id(&id)?;
    let name = body
        .ok()
        .map(|axum::Json(body)| auth::clean_name(&body.name))
        .filter(|name| !name.is_empty() && name.chars().count() <= auth::MAX_DEVICE_NAME)
        .ok_or_else(|| ApiError(StatusCode::BAD_REQUEST, "Use 1 to 80 characters.".into()))?;
    let current = lease.session_id.clone().ok_or_else(auth::unauthorized)?;
    let device = account_api::run(app, lease, move |db, account| {
        let changed = db
            .execute(
                "UPDATE auth_sessions SET device_name=?1,name_custom=1 WHERE id=?2 AND account_id=?3 AND refresh_expires>?4 AND kind IN ('browser','device')",
                params![name, id, account, auth::now()],
            )
            .map_err(db_error)?;
        if changed == 0 {
            return Err(unavailable());
        }
        one(db, account, &id, &current)?.ok_or_else(unavailable)
    })
    .await?;
    Ok(auth::response(json!({"device":device}), None))
}

pub(crate) async fn remove_others(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
) -> Result<Response, account_api::Error> {
    let current = lease.session_id.clone().ok_or_else(auth::unauthorized)?;
    let signed_out = account_api::run(app, lease, move |db, account| {
        let tx = db.unchecked_transaction().map_err(db_error)?;
        tx.execute(
            "DELETE FROM auth_refresh_used WHERE account_id=?1 AND family<>?2",
            params![account, current],
        )
        .map_err(db_error)?;
        let signed_out = tx
            .execute(
                "DELETE FROM auth_sessions WHERE account_id=?1 AND id<>?2",
                params![account, current],
            )
            .map_err(db_error)?;
        tx.execute(
            "DELETE FROM auth_pairings WHERE account_id=?1",
            [account],
        )
        .map_err(db_error)?;
        auth::event(&tx, "sessions_revoked", Some(account))?;
        tx.commit().map_err(db_error)?;
        Ok(signed_out)
    })
    .await?;
    Ok(auth::response(json!({"signed_out":true,"sessions":signed_out}), None))
}

pub(crate) async fn remove_all(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
) -> Result<Response, account_api::Error> {
    account_api::run(app, lease, move |db, account| {
        let tx = db.unchecked_transaction().map_err(db_error)?;
        tx.execute("DELETE FROM auth_sessions WHERE account_id=?1", [account])
            .map_err(db_error)?;
        tx.execute(
            "DELETE FROM auth_refresh_used WHERE account_id=?1",
            [account],
        )
        .map_err(db_error)?;
        tx.execute("DELETE FROM auth_pairings WHERE account_id=?1", [account])
            .map_err(db_error)?;
        auth::event(&tx, "sessions_revoked", Some(account))?;
        tx.commit().map_err(db_error)?;
        Ok(())
    })
    .await?;
    Ok(auth::response(
        json!({"signed_out":true}),
        Some((String::new(), String::new())),
    ))
}
