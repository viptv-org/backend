use super::*;
use crate::engine_v3::anime_show::{anime_season, sql_anime_season};
use viptv_engine::{
    origin::{shared_identity, verified_storage_identity},
    presentation::Card,
};

pub(crate) fn sql_blockable_ids(account: &str, kind: &str, title: &str) -> String {
    sql_in_every_addon(account, kind, &sql_covering_ids(account, kind, title, "1"))
}
pub(crate) fn title_blocked(
    db: &Connection,
    account: i64,
    profile: i64,
    kind: &str,
    id: &str,
) -> Result<bool, ApiError> {
    let ids = sql_blockable_ids("?2", "?3", "?4");
    db.query_row(
        &format!("SELECT EXISTS(SELECT 1 FROM kids_blocked WHERE profile_id=?1 AND kind=?3 AND id IN({ids}))"),
        params![profile, account, kind, id],
        |r| r.get(0),
    )
    .map_err(db_error)
}
pub(super) fn sql_blocked_policies(account: &str) -> String {
    let blocks = format!("FROM kids_blocked b JOIN profile_owners o ON o.profile_id=b.profile_id AND o.account_id={account}");
    format!("SELECT json_array('shared',b.kind,b.id) {blocks} UNION ALL SELECT v.policy_key {blocks} JOIN kids_origin_media v ON v.account_id={account} AND v.kind=b.kind AND v.lookup_id=b.id WHERE {}", sql_shared("v"))
}
fn sql_covering_ids(account: &str, kind: &str, title: &str, unnamed: &str) -> String {
    let own = sql_title_ids(account, kind, title, unnamed);
    format!("{own} UNION ALL SELECT json_extract(s.place,'$.identity.id') FROM anime_season_places s WHERE s.account_id={account} AND s.release={title}")
}
fn sql_title_ids(account: &str, kind: &str, title: &str, unnamed: &str) -> String {
    let names = sql_names_title("v");
    format!("SELECT {title} UNION ALL SELECT json_extract(v.policy_key,'$[2]') FROM kids_origin_media v WHERE {unnamed} AND v.account_id={account} AND v.kind={kind} AND v.lookup_id={title} AND {names}")
}
// CROSS JOIN keeps the index on policy_key in use; a plain JOIN reads every stored document per title.
fn sql_in_every_addon(account: &str, kind: &str, ids: &str) -> String {
    let (names, names_its_show) = (sql_names_title("w"), sql_anime_season("w.lookup_id"));
    format!("WITH t(id) AS ({ids}) SELECT id FROM t UNION ALL SELECT w.lookup_id FROM t CROSS JOIN kids_origin_media w ON w.account_id={account} AND w.policy_key=json_array('shared',{kind},t.id) WHERE NOT({kind}='series' AND {names_its_show}) AND {names}")
}
fn sql_names_title(version: &str) -> String {
    let (names, current_names) = (sql_shared(version), sql_shared("c"));
    format!("{names} AND ({version}.current=1 OR NOT EXISTS(SELECT 1 FROM kids_origin_media c WHERE c.account_id={version}.account_id AND c.origin={version}.origin AND c.kind={version}.kind AND c.lookup_id={version}.lookup_id AND c.current=1 AND {current_names}))")
}
fn sql_shared(version: &str) -> String {
    format!("{version}.policy_key LIKE '[\"shared\",%'")
}
pub(super) fn card_blocked(
    db: &Connection,
    p: &auth::Principal,
    card: &Card,
    stored_parent: Option<&str>,
) -> Result<bool, ApiError> {
    let auth::Principal::Account {
        account_id,
        profile_id: Some(profile),
        ..
    } = p
    else {
        return Ok(false);
    };
    let mut title = card.clone();
    if let Some(parent) = title.parent_identity.take() {
        title.identity = parent;
    } else if let Some(parent) = stored_parent {
        title.identity.id = parent.to_owned();
        title.identity.ids.clear();
        title.identity.episode = None;
    }
    let named = verified_storage_identity(&title);
    let covering = sql_covering_ids("?2", "?3", "?4", "?5");
    let ids = sql_in_every_addon("?2", "?3", &format!("SELECT ?6 UNION ALL SELECT ?7 UNION ALL SELECT ?8 UNION ALL {covering}"));
    db.prepare_cached(&format!("SELECT EXISTS(SELECT 1 FROM kids_blocked b WHERE b.profile_id=?1 AND b.kind=?3 AND b.id IN({ids}))"))
        .and_then(|mut q| {
            q.query_row(
                params![
                    profile,
                    account_id,
                    title.identity.kind,
                    title.identity.id,
                    !shared_identity(&named),
                    card.identity.id,
                    verified_storage_identity(card).id,
                    named.id
                ],
                |r| r.get(0),
            )
        })
        .map_err(db_error)
}
pub(super) fn names_blocked_title(
    db: &Connection,
    account: i64,
    card: &Card,
) -> Result<bool, ApiError> {
    let named = verified_storage_identity(card);
    if named.id == card.identity.id {
        return Ok(false);
    }
    let ids = sql_in_every_addon("?1", "?2", "SELECT ?3");
    db.query_row(
        &format!("SELECT EXISTS(SELECT 1 FROM kids_blocked b JOIN profile_owners o ON o.profile_id=b.profile_id WHERE o.account_id=?1 AND b.kind=?2 AND b.id IN({ids} UNION ALL SELECT ?4 WHERE ?5))"),
        params![account, named.kind, named.id, card.identity.id, !names_its_show(&named.kind, &card.identity.id)],
        |r| r.get(0),
    )
    .map_err(db_error)
}
fn names_its_show(kind: &str, id: &str) -> bool {
    kind == "series" && anime_season(id)
}
fn text(value: Option<&String>, limit: usize) -> Option<String> {
    value
        .map(|value| {
            value
                .chars()
                .filter(|c| !c.is_control())
                .take(limit)
                .collect::<String>()
        })
        .filter(|value| !value.is_empty())
}

#[derive(Deserialize, Default)]
pub(crate) struct BlockPage {
    #[serde(default)]
    offset: usize,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BlockRequest {
    #[serde(rename = "type")]
    kind: String,
    id: String,
    blocked: bool,
    name: Option<String>,
    poster: Option<String>,
}
pub(crate) async fn list(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(profile): Path<i64>,
    Query(page): Query<BlockPage>,
) -> ApiResult {
    let app = app.with_lease(lease);
    blocking(move || {
        let db = app.db.lock().unwrap();
        app.request_lease().validate(&db)?;
        manager(&db, &app.identity(), Some(profile))?;
        let mut statement = db
            .prepare("SELECT id,kind,name,poster FROM kids_blocked WHERE profile_id=?1 ORDER BY blocked_at,id LIMIT 500 OFFSET ?2")
            .map_err(db_error)?;
        let items = statement
            .query_map(params![profile, page.offset.min(i64::MAX as usize)], |r| {
                Ok(json!({"id":r.get::<_,String>(0)?,"type":r.get::<_,String>(1)?,"name":r.get::<_,Option<String>>(2)?,"poster":r.get::<_,Option<String>>(3)?}))
            })
            .map_err(db_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(db_error)?;
        Ok(axum::Json(json!({"items":items})))
    })
    .await
}
pub(crate) async fn set(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(profile): Path<i64>,
    axum::Json(request): axum::Json<BlockRequest>,
) -> ApiResult {
    if !matches!(request.kind.as_str(), "movie" | "series") {
        return Err("Block movies or series only".into());
    }
    if request.id.is_empty()
        || request.id.len() > 512
        || request.id.chars().any(char::is_control)
    {
        return Err("Invalid blocked title".into());
    }
    let app = app.with_lease(lease);
    let name = text(request.name.as_ref(), 512);
    let poster = text(request.poster.as_ref(), 1024);
    blocking(move || {
        let mut db = app.db.lock().unwrap();
        let tx = db.transaction().map_err(db_error)?;
        app.request_lease().validate(&tx)?;
        let account = manager(&tx, &app.identity(), Some(profile))?;
        if request.blocked {
            let count: i64 = tx
                .query_row(
                    "SELECT count(*) FROM kids_blocked WHERE profile_id=?1",
                    [profile],
                    |r| r.get(0),
                )
                .map_err(db_error)?;
            let exists: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM kids_blocked WHERE profile_id=?1 AND kind=?2 AND id=?3)",
                    params![profile, request.kind, request.id],
                    |r| r.get(0),
                )
                .map_err(db_error)?;
            if count >= 500 && !exists {
                return Err(
                    "Up to 500 blocked titles are supported. Unblock a title before adding another"
                        .into(),
                );
            }
            tx.execute("INSERT INTO kids_blocked(profile_id,kind,id,name,poster,blocked_at) VALUES(?1,?2,?3,?4,?5,?6) ON CONFLICT(profile_id,kind,id) DO UPDATE SET name=excluded.name,poster=excluded.poster",params![profile,request.kind,request.id,name,poster,util::now()]).map_err(db_error)?;
        } else {
            let ids = sql_in_every_addon("?4", "?2", &sql_title_ids("?4", "?2", "?3", "?5"));
            tx.execute(
                &format!("DELETE FROM kids_blocked WHERE profile_id=?1 AND kind=?2 AND id IN({ids})"),
                params![profile, request.kind, request.id, account, !names_its_show(&request.kind, &request.id)],
            )
            .map_err(db_error)?;
        }
        let ids = sql_blockable_ids("?4", "?2", "?3");
        let blocked: bool = tx
            .query_row(
                &format!("SELECT EXISTS(SELECT 1 FROM kids_blocked WHERE profile_id=?1 AND kind=?2 AND id IN({ids}))"),
                params![profile, request.kind, request.id, account],
                |r| r.get(0),
            )
            .map_err(db_error)?;
        tx.execute("INSERT INTO kids_profiles(profile_id,revision) VALUES(?1,1) ON CONFLICT(profile_id) DO UPDATE SET revision=revision+1",[profile]).map_err(db_error)?;
        tx.commit().map_err(db_error)?;
        Ok(axum::Json(json!({"blocked":blocked})))
    })
    .await
}
