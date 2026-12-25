use super::*;

fn add_column(
    db: &Connection,
    table: &str,
    column: &str,
    definition: &str,
) -> rusqlite::Result<()> {
    let present: bool = db.query_row(
        &format!("SELECT EXISTS(SELECT 1 FROM pragma_table_info('{table}')WHERE name='{column}')"),
        [],
        |r| r.get(0),
    )?;
    if !present {
        db.execute_batch(&format!(
            "ALTER TABLE {table} ADD COLUMN {column} {definition}"
        ))?;
    }
    Ok(())
}
pub(crate) fn init(db: &Connection) -> rusqlite::Result<()> {
    super::scoped::init(db)?;
    db.execute_batch("CREATE TABLE IF NOT EXISTS kids_profiles(profile_id INTEGER PRIMARY KEY REFERENCES profiles(id) ON DELETE CASCADE,enabled INTEGER NOT NULL DEFAULT 0,max_age INTEGER NOT NULL DEFAULT 12,movie_rating TEXT,movie_age INTEGER,series_rating TEXT,series_age INTEGER,allow_unrated INTEGER NOT NULL DEFAULT 0,leave_pin_hash TEXT,leave_failures INTEGER NOT NULL DEFAULT 0,leave_blocked_until INTEGER NOT NULL DEFAULT 0,revision INTEGER NOT NULL DEFAULT 0);
    CREATE TABLE IF NOT EXISTS parent_controls(account_id INTEGER PRIMARY KEY REFERENCES auth_accounts(id) ON DELETE CASCADE,pin_hash TEXT NOT NULL,failures INTEGER NOT NULL DEFAULT 0,blocked_until INTEGER NOT NULL DEFAULT 0);
    CREATE TABLE IF NOT EXISTS parent_grants(session_id TEXT PRIMARY KEY REFERENCES auth_sessions(id) ON DELETE CASCADE,expires INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS kids_media(account_id INTEGER NOT NULL REFERENCES auth_accounts(id) ON DELETE CASCADE,kind TEXT NOT NULL,id TEXT NOT NULL,parent_id TEXT NOT NULL,metadata TEXT NOT NULL,age INTEGER,conflict INTEGER NOT NULL DEFAULT 0,updated_at INTEGER NOT NULL,PRIMARY KEY(account_id,kind,id));
    CREATE TABLE IF NOT EXISTS kids_ambiguous(account_id INTEGER NOT NULL REFERENCES auth_accounts(id) ON DELETE CASCADE,kind TEXT NOT NULL,id TEXT NOT NULL,PRIMARY KEY(account_id,kind,id));
    CREATE TABLE IF NOT EXISTS kids_approvals(profile_id INTEGER NOT NULL REFERENCES profiles(id) ON DELETE CASCADE,kind TEXT NOT NULL,id TEXT NOT NULL,PRIMARY KEY(profile_id,kind,id));
    CREATE TABLE IF NOT EXISTS kids_blocked(profile_id INTEGER NOT NULL REFERENCES profiles(id) ON DELETE CASCADE,kind TEXT NOT NULL,id TEXT NOT NULL,name TEXT,poster TEXT,blocked_at INTEGER NOT NULL,PRIMARY KEY(profile_id,kind,id));")?;
    for (column, definition) in [
        ("movie_rating", "TEXT"),
        ("movie_age", "INTEGER"),
        ("series_rating", "TEXT"),
        ("series_age", "INTEGER"),
        ("allow_unrated", "INTEGER NOT NULL DEFAULT 0"),
        ("leave_pin_hash", "TEXT"),
        ("leave_failures", "INTEGER NOT NULL DEFAULT 0"),
        ("leave_blocked_until", "INTEGER NOT NULL DEFAULT 0"),
    ] {
        add_column(db, "kids_profiles", column, definition)?;
    }
    Ok(())
}
pub(super) fn forbidden() -> ApiError {
    ApiError(
        StatusCode::FORBIDDEN,
        "This title is unavailable in this kids profile".into(),
    )
}
pub(super) fn parent_required() -> ApiError {
    ApiError(StatusCode::FORBIDDEN, MSG_PARENT_REQUIRED.into())
}
pub(super) fn stored_pin(
    db: &Connection,
    account: impl rusqlite::ToSql,
) -> Result<Option<String>, ApiError> {
    db.query_row(
        "SELECT pin_hash FROM parent_controls WHERE account_id=?1",
        [account],
        |r| r.get(0),
    )
    .optional()
    .map_err(db_error)
}
pub(crate) fn revision(db: &Connection, p: &auth::Principal) -> Result<i64, ApiError> {
    let auth::Principal::Account { profile_id, .. } = p;
    db.query_row(
        "SELECT revision FROM kids_profiles WHERE profile_id=?1",
        [profile_id],
        |r| r.get(0),
    )
    .optional()
    .map_err(db_error)
    .map(|v| v.unwrap_or(0))
}
pub(crate) fn restricted(db: &Connection, p: &auth::Principal) -> Result<bool, ApiError> {
    let auth::Principal::Account { profile_id, .. } = p;
    db.query_row(
        "SELECT enabled FROM kids_profiles WHERE profile_id=?1",
        [profile_id],
        |r| r.get(0),
    )
    .optional()
    .map_err(db_error)
    .map(|v| v.unwrap_or(false))
}
pub(crate) fn unlocked(db: &Connection, p: &auth::Principal) -> Result<bool, ApiError> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM parent_grants WHERE session_id=?1 AND expires>?2)",
        params![p.session_id(), util::now()],
        |r| r.get(0),
    )
    .map_err(db_error)
}
pub(crate) fn require_parent(db: &Connection, p: &auth::Principal) -> Result<(), ApiError> {
    if restricted(db, p)? && !unlocked(db, p)? {
        return Err(parent_required());
    }
    Ok(())
}
pub(crate) fn switch_profile(
    db: &Connection,
    p: &auth::Principal,
    target: i64,
) -> Result<(), ApiError> {
    let auth::Principal::Account { profile_id, .. } = p;
    if *profile_id != Some(target) {
        require_parent(db, p)?;
    }
    db.execute(
        "DELETE FROM parent_grants WHERE session_id=?1",
        [p.session_id()],
    )
    .map_err(db_error)?;
    Ok(())
}
pub(super) fn manager(
    db: &Connection,
    p: &auth::Principal,
    profile: Option<i64>,
) -> Result<i64, ApiError> {
    require_parent(db, p)?;
    let account = p.account_id().ok_or("Account required")?;
    if let Some(profile) = profile {
        let owns: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM profile_owners WHERE profile_id=?1 AND account_id=?2)",
                params![profile, account],
                |r| r.get(0),
            )
            .map_err(db_error)?;
        if !owns {
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                "Profile access denied".into(),
            ));
        }
    }
    Ok(account)
}
pub(crate) fn profile_fields(db: &Connection, id: i64) -> Result<Value, ApiError> {
    db.query_row(
        "SELECT enabled,max_age,movie_rating,series_rating,allow_unrated FROM kids_profiles WHERE profile_id=?1",
        [id],
        |r| Ok(json!({"enabled":r.get::<_,bool>(0)?,"max_age":r.get::<_,i64>(1)?,"movie_rating":r.get::<_,Option<String>>(2)?,"series_rating":r.get::<_,Option<String>>(3)?,"allow_unrated":r.get::<_,bool>(4)?})),
    )
    .optional()
    .map_err(db_error)
    .map(|value| {
        let mut fields = value.unwrap_or(json!({"enabled":false,"max_age":12,"movie_rating":null,"series_rating":null,"allow_unrated":false}));
        fields["ratings"] = limits::mapping();
        fields
    })
}
pub(crate) async fn status(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
) -> ApiResult {
    let app = app.with_lease(lease);
    blocking(move || {
        let db = app.db.lock().unwrap();
        app.request_lease().validate(&db)?;
        let p = app.identity();
        let configured: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM parent_controls WHERE account_id=?1)",
                [p.account_id()],
                |r| r.get(0),
            )
            .map_err(db_error)?;
        let leave_pin = match &p {
            auth::Principal::Account {
                profile_id: Some(profile),
                ..
            } => profile_pin::stored(&db, *profile)?.is_some(),
            _ => false,
        };
        Ok(axum::Json(json!({"pin_configured":configured,"unlocked":unlocked(&db,&p)?,"restricted":restricted(&db,&p)?,"leave_pin_configured":leave_pin})))
    })
    .await
}

pub(crate) async fn get_policy(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(id): Path<i64>,
) -> ApiResult {
    let app = app.with_lease(lease);
    blocking(move || {
        let db = app.db.lock().unwrap();
        app.request_lease().validate(&db)?;
        manager(&db, &app.identity(), Some(id))?;
        Ok(axum::Json(profile_fields(&db, id)?))
    })
    .await
}
pub(crate) async fn set_policy(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(id): Path<i64>,
    axum::Json(value): axum::Json<Value>,
) -> ApiResult {
    let app = app.with_lease(lease);
    blocking(move||{let mut db=app.db.lock().unwrap();let tx=db.transaction().map_err(db_error)?;app.request_lease().validate(&tx)?;let account=manager(&tx,&app.identity(),Some(id))?;
        let enabled=value["enabled"].as_bool().ok_or("Invalid kids setting")?;let age=value["max_age"].as_i64().filter(|v|(0..=17).contains(v)).ok_or("Age ceiling must be between 0 and 17")?;
        let current=profile_fields(&tx,id)?;
        let movie=limits::movie(value.get("movie_rating"),&current["movie_rating"])?;
        let series=limits::series(value.get("series_rating"),&current["series_rating"])?;
        let unrated=match value.get("allow_unrated"){None=>current["allow_unrated"].as_bool().unwrap_or(false),Some(v)=>v.as_bool().ok_or("Invalid unrated titles setting")?};
        if enabled {let configured:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM parent_controls WHERE account_id=?1)",[account],|r|r.get(0)).map_err(db_error)?;if !configured{return Err(ApiError(StatusCode::CONFLICT,"Set a parent PIN before enabling a kids profile".into()));}}
        tx.execute("INSERT INTO kids_profiles(profile_id,enabled,max_age,movie_rating,movie_age,series_rating,series_age,allow_unrated,revision) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,1) ON CONFLICT(profile_id) DO UPDATE SET enabled=excluded.enabled,max_age=excluded.max_age,movie_rating=excluded.movie_rating,movie_age=excluded.movie_age,series_rating=excluded.series_rating,series_age=excluded.series_age,allow_unrated=excluded.allow_unrated,revision=kids_profiles.revision+1",params![id,enabled,age,movie.as_ref().map(|v|v.0.clone()),movie.as_ref().map(|v|v.1),series.as_ref().map(|v|v.0.clone()),series.as_ref().map(|v|v.1),unrated]).map_err(db_error)?;
        tx.execute("DELETE FROM parent_grants WHERE session_id IN(SELECT id FROM auth_sessions WHERE profile_id=?1)",[id]).map_err(db_error)?;
        let fields=profile_fields(&tx,id)?;
        tx.commit().map_err(db_error)?;
        if enabled { app.addons.tracking_queue.purge_profile(id); }
        Ok(axum::Json(fields))
    }).await
}

#[derive(Deserialize, Default)]
pub(crate) struct ApprovalPage {
    #[serde(default)]
    offset: usize,
}
pub(crate) async fn approvals(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(id): Path<i64>,
    Query(page): Query<ApprovalPage>,
) -> ApiResult {
    let app = app.with_lease(lease);
    blocking(move||{let db=app.db.lock().unwrap();app.request_lease().validate(&db)?;let account=manager(&db,&app.identity(),Some(id))?;
        let mut stmt=db.prepare("SELECT a.id,a.kind,json_object('name',json_extract(m.metadata,'$.name'),'poster',json_extract(m.metadata,'$.poster')) FROM kids_approvals a LEFT JOIN kids_media m ON m.account_id=?1 AND m.kind=a.kind AND m.id=a.id WHERE a.profile_id=?2 ORDER BY a.kind,a.id LIMIT 500 OFFSET ?3").map_err(db_error)?;
        let rows=stmt.query_map(params![account,id,page.offset.min(i64::MAX as usize)],|r|{let metadata:Option<String>=r.get(2)?;let meta:Value=metadata.and_then(|s|serde_json::from_str(&s).ok()).unwrap_or(Value::Null);Ok(json!({"id":r.get::<_,String>(0)?,"type":r.get::<_,String>(1)?,"name":meta["name"],"poster":meta["poster"]}))}).map_err(db_error)?.collect::<Result<Vec<_>,_>>().map_err(db_error)?;Ok(axum::Json(json!(rows)))
    }).await
}
pub(crate) async fn approve(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(profile): Path<i64>,
    axum::Json(value): axum::Json<Value>,
) -> ApiResult {
    let app = app.with_lease(lease);
    let kind = media_type(&value)?.to_owned();
    if kind == "live" {
        return Err("Live kids access uses the curated Family Kids lineup".into());
    }
    let id = text(&value, "id", 512)?.to_owned();
    let approved = value["approved"]
        .as_bool()
        .ok_or("Approval choice required")?;
    {
        let db = app.db.lock().unwrap();
        app.request_lease().validate(&db)?;
        manager(&db, &app.identity(), Some(profile))?;
    }
    let meta = if approved {
        let response = tokio::time::timeout(Duration::from_secs(15), app.addons.meta(&kind, &id))
            .await
            .map_err(|_| "Metadata timed out")??;
        if response["meta"]["id"] != id {
            return Err("Metadata identity did not match the requested title".into());
        }
        Some(response["meta"].clone())
    } else {
        None
    };
    blocking(move || {
        let mut db = app.db.lock().unwrap();
        let tx = db.transaction().map_err(db_error)?;
        let value = apply_approval(&tx, &app, profile, &kind, &id, approved, meta.as_ref())?;
        tx.commit().map_err(db_error)?;
        Ok(axum::Json(value))
    })
    .await
}

pub(super) fn apply_approval(
    tx: &Connection,
    app: &App,
    profile: i64,
    kind: &str,
    id: &str,
    approved: bool,
    meta: Option<&Value>,
) -> Result<Value, ApiError> {
    app.request_lease().validate(tx)?;
    let account = manager(tx, &app.identity(), Some(profile))?;
    if let Some(meta) = meta {
        observe(&tx, account, &kind, &meta, true)?;
        let (_, _, age, _) =
            media(&tx, &app.identity(), &kind, &id)?.ok_or("Metadata unavailable")?;
        let shared = json!(["shared", kind, id]).to_string();
        if age.is_some_and(|age| age >= 18) || scoped::rated_for_adults(tx, Some(account), &shared)? {
            return Err("Adult titles cannot be approved for kids profiles".into());
        }
        let count: i64 = tx
            .query_row(
                "SELECT(SELECT count(*)FROM kids_approvals WHERE profile_id=?1)+(SELECT count(*)FROM kids_origin_approvals WHERE profile_id=?1)",
                [profile],
                |r| r.get(0),
            )
            .map_err(db_error)?;
        let exists:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM kids_approvals WHERE profile_id=?1 AND kind=?2 AND id=?3)",params![profile,kind,id],|r|r.get(0)).map_err(db_error)?;
        if count >= 500 && !exists {
            return Err(
                "Up to 500 approved titles are supported. Revoke a title before adding another"
                    .into(),
            );
        }
        tx.execute(
            "INSERT OR IGNORE INTO kids_approvals(profile_id,kind,id) VALUES(?1,?2,?3)",
            params![profile, kind, id],
        )
        .map_err(db_error)?;
    } else {
        tx.execute(
            "DELETE FROM kids_approvals WHERE profile_id=?1 AND kind=?2 AND id=?3",
            params![profile, kind, id],
        )
        .map_err(db_error)?;
    }
    tx.execute("INSERT INTO kids_profiles(profile_id,revision) VALUES(?1,1) ON CONFLICT(profile_id) DO UPDATE SET revision=revision+1",[profile]).map_err(db_error)?;
    prune_observations(&tx, account)?;
    Ok(json!({"approved":approved}))
}
