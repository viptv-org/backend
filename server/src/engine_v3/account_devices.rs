use super::*;
mod mutations;
pub(crate) use mutations::{remove, remove_all, remove_others, rename};
#[cfg(test)]
mod tests;

const DEVICE_COLUMNS: &str = "SELECT s.id,s.device_name,s.kind,s.origin,s.created_at,v.client,MAX(COALESCE(v.last_request,0),COALESCE(v.last_progress,0)),o.profile_id,p.name FROM auth_sessions s LEFT JOIN auth_session_activity v ON v.session_id=s.id LEFT JOIN profile_owners o ON o.profile_id=s.profile_id AND o.account_id=s.account_id LEFT JOIN profiles p ON p.id=o.profile_id WHERE s.account_id=?1 AND s.refresh_expires>?2 AND s.kind IN ('browser','device')";

fn device(row: &rusqlite::Row, current: &str, manage: bool) -> rusqlite::Result<Value> {
    let id: String = row.get(0)?;
    let is_current = id == current;
    let last_active = row.get::<_, i64>(6)?;
    Ok(json!({
        "id": id,
        "name": row.get::<_, String>(1)?,
        "kind": row.get::<_, String>(2)?,
        "origin": row.get::<_, Option<String>>(3)?,
        "created_at": row.get::<_, i64>(4)?,
        "client": row.get::<_, Option<String>>(5)?,
        "last_active_at": (last_active > 0).then_some(last_active),
        "profile_id": row.get::<_, Option<i64>>(7)?.map(|id| id.to_string()),
        "profile_name": row.get::<_, Option<String>>(8)?,
        "current": is_current,
        "can_sign_out": manage && !is_current,
        "can_rename": manage,
    }))
}

pub(super) fn one(
    db: &rusqlite::Connection,
    account: i64,
    id: &str,
    current: &str,
) -> Result<Option<Value>, account_api::Error> {
    db.query_row(
        &format!("{DEVICE_COLUMNS} AND s.id=?3"),
        params![account, auth::now(), id],
        |row| device(row, current, true),
    )
    .optional()
    .map_err(|error| db_error(error).into())
}

pub(crate) async fn get(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
) -> Result<Response, account_api::Error> {
    let current = lease.session_id.clone().ok_or_else(auth::unauthorized)?;
    let principal = lease.principal.clone();
    let snapshot = account_api::read(app, lease, move |db, account| {
        let manage = auth::manages_own_account(db, &principal);
        let identity = db.query_row(
            "SELECT username,name,role FROM auth_accounts WHERE id=?1",
            [account],
            |row| Ok(json!({"id":account.to_string(),"username":row.get::<_,String>(0)?,"name":row.get::<_,String>(1)?,"role":row.get::<_,String>(2)?})),
        ).map_err(db_error)?;
        let mut statement = db.prepare(&format!("{DEVICE_COLUMNS} ORDER BY (s.id=?3) DESC,COALESCE(NULLIF(MAX(COALESCE(v.last_request,0),COALESCE(v.last_progress,0)),0),s.created_at) DESC,s.created_at DESC,s.id DESC"))
            .map_err(db_error)?;
        let devices = statement
            .query_map(params![account, auth::now(), current], |row| device(row, &current, manage))
            .map_err(db_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(db_error)?;
        Ok(json!({"account":identity,"devices":devices,"can_sign_out_all":manage,"can_sign_out_others":manage}))
    }).await?;
    Ok(auth::response(snapshot, None))
}
