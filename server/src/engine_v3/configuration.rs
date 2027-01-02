use super::*;
use viptv_engine::{
    capabilities::ExecutionMode,
    profile::{IntegrationConnection, ProfileAssignment, ProfileConfiguration},
    registry::Registry,
};

pub(crate) fn init(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS engine_profile_configuration(profile_id INTEGER PRIMARY KEY REFERENCES profiles(id) ON DELETE CASCADE,account_id INTEGER NOT NULL,revision INTEGER NOT NULL,value TEXT NOT NULL);")
}

pub(crate) fn apply(
    mut app: App,
    lease: &ResourceLease,
    profile: i64,
    cap: viptv_engine::capabilities::Capability,
) -> Result<(App, u64), ApiError> {
    let (configuration, connections) = read(&app, lease, profile)?;
    // Discovery adds add-on rows to the browsing plugin's own; it never replaces them.
    let allowed: Vec<&IntegrationConnection> =
        if cap == viptv_engine::capabilities::Capability::Discovery {
            Registry::builtin()
                .validate(&configuration, &connections)
                .map_err(|_| ApiError::from("Integration unavailable"))?;
            connections
                .iter()
                .filter(|c| {
                    c.enabled
                        && configuration
                            .assignments
                            .iter()
                            .any(|a| a.connection_id == c.id && a.enabled.contains(&cap))
                })
                .collect()
        } else {
            Registry::builtin()
                .connections_for(&configuration, &connections, cap)
                .map_err(|_| ApiError::from("Integration unavailable"))?
        };
    let mut ids: Vec<i64> = allowed
        .iter()
        .filter_map(|c| c.id.strip_prefix("addon:")?.parse().ok())
        .collect();
    if configuration.scope.revision == 0 && cap == viptv_engine::capabilities::Capability::Sources {
        let (_, errors) = app.addons.entries_with_errors()?;
        ids.extend(errors.into_iter().map(|(id, _)| id));
    }
    app.addons = app.addons.with_engine_ids(ids);
    Ok((app, configuration.scope.revision))
}

pub(crate) fn validate_revision(app: &App, profile: i64, expected: u64) -> Result<(), ApiError> {
    let db = app
        .db
        .lock()
        .map_err(|_| ApiError::from("Database unavailable"))?;
    validate_revision_locked(app, &db, profile, expected)
}

pub(super) fn validate_revision_locked(
    app: &App,
    db: &Connection,
    profile: i64,
    expected: u64,
) -> Result<(), ApiError> {
    app.require_profile(db, profile)?;
    let current: u64 = db
        .query_row(
            "SELECT revision FROM engine_profile_configuration WHERE profile_id=?1",
            [profile],
            |r| r.get(0),
        )
        .optional()
        .map_err(db_error)?
        .unwrap_or(0);
    if current != expected {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "Profile configuration changed".into(),
        ));
    }
    Ok(())
}

pub(crate) fn read(
    app: &App,
    lease: &ResourceLease,
    profile: i64,
) -> Result<(ProfileConfiguration, Vec<IntegrationConnection>), ApiError> {
    read_inner(app, lease, profile, None)
}
pub(crate) fn read_parent(
    app: &App,
    parent: &crate::kids::parent_scope::ParentScope,
) -> Result<(ProfileConfiguration, Vec<IntegrationConnection>), ApiError> {
    read_inner(app, parent.lease(), parent.profile(), Some(parent))
}
fn read_inner(
    app: &App,
    lease: &ResourceLease,
    profile: i64,
    parent: Option<&crate::kids::parent_scope::ParentScope>,
) -> Result<(ProfileConfiguration, Vec<IntegrationConnection>), ApiError> {
    let account = lease.principal.account_id().ok_or_else(auth::forbidden)?;
    let mut connections = app.addons.engine_connections(account)?;
    let db = app
        .db
        .lock()
        .map_err(|_| ApiError::from("Database unavailable"))?;
    if let Some(parent) = parent {
        if parent.profile() != profile {
            return Err(auth::forbidden());
        }
        parent.validate(&db)?;
    } else {
        app.require_profile(&db, profile)?;
    }
    let simkl_listed = app.simkl.configured() && app.secret_vault.is_some();
    if simkl_listed {
        connections.extend(crate::simkl::connections(&db, account, profile)?);
    }
    connections.extend(super::source_integrations::connections(
        &db, account, profile,
    )?);
    connections.extend(super::live::connections(&db, account, profile)?);
    let (name, setup_complete): (String, bool) = db
        .query_row(
            "SELECT name,presentation_complete FROM profiles WHERE id=?1",
            [profile],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(db_error)?;
    let stored: Option<(u64, String)> = db
        .query_row(
            "SELECT revision,value FROM engine_profile_configuration WHERE profile_id=?1 AND account_id=?2",
            params![profile, account],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(db_error)?;
    let mut configuration: ProfileConfiguration = if let Some((revision, value)) = stored {
        let mut configuration: ProfileConfiguration = serde_json::from_str(&value)
            .map_err(|_| ApiError::from("Profile configuration unavailable"))?;
        let listed = configuration.assignments.len();
        configuration.assignments.retain(|assignment| {
            !listed_by_this_server(&assignment.connection_id, simkl_listed)
                || connections.iter().any(|c| c.id == assignment.connection_id)
        });
        // A parent scope pins the configuration revision it was opened at.
        if parent.is_none() && configuration.assignments.len() != listed {
            configuration.scope.revision = revision
                .checked_add(1)
                .ok_or_else(|| ApiError::from("Configuration revision unavailable"))?;
            let pruned = serde_json::to_string(&configuration)
                .map_err(|_| ApiError::from("Invalid profile configuration"))?;
            db.execute(
                "UPDATE engine_profile_configuration SET revision=?3,value=?4 WHERE profile_id=?1 AND account_id=?2 AND revision=?5",
                params![profile, account, configuration.scope.revision, pruned, revision],
            )
            .map_err(db_error)?;
        }
        configuration
            .assignments
            .retain(|assignment| connections.iter().any(|c| c.id == assignment.connection_id));
        configuration
    } else {
        ProfileConfiguration {
            scope: scope(lease, profile, 0),
            mode: ExecutionMode::Server,
            name: name.clone(),
            avatar_id: None,
            avatar_style: None,
            avatar_choice: None,
            setup_complete,
            browsing_plugin: "stremio".into(),
            assignments: connections
                .iter()
                .map(|c| ProfileAssignment {
                    connection_id: c.id.clone(),
                    enabled: c.capabilities.clone(),
                })
                .collect(),
        }
    };
    clamp_assignments(&mut configuration, &connections);
    configuration.name = name;
    configuration.setup_complete = setup_complete;
    let avatar = super::profiles::avatar_record(&db, profile)?.ok_or_else(auth::forbidden)?;
    avatar.project_into(&mut configuration);
    // Legacy profiles selecting Simkl as the browsing plugin now browse stremio.
    if configuration.browsing_plugin == "simkl" {
        configuration.browsing_plugin = "stremio".into();
    }
    Ok((configuration, connections))
}

pub(crate) fn addon_digest(db: &Connection, account: i64, profile: i64) -> Result<String, ApiError> {
    let stored: Option<String> = db
        .query_row(
            "SELECT value FROM engine_profile_configuration WHERE profile_id=?1 AND account_id=?2",
            params![profile, account],
            |r| r.get(0),
        )
        .optional()
        .map_err(db_error)?;
    let assignments: Option<Vec<ProfileAssignment>> = stored
        .map(|value| serde_json::from_str::<ProfileConfiguration>(&value).map(|c| c.assignments))
        .transpose()
        .map_err(|_| ApiError::from("Profile configuration unavailable"))?;
    let rows = db
        .prepare_cached("SELECT id,enabled FROM addons WHERE enabled=1 AND account_id=?1 ORDER BY id")
        .and_then(|mut q| {
            q.query_map([account], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, bool>(1)?)))
                .and_then(|rows| rows.collect::<rusqlite::Result<Vec<_>>>())
        })
        .map_err(db_error)?;
    let listed = rows
        .into_iter()
        .filter(|(id, _)| {
            assignments.as_ref().is_none_or(|assignments| {
                assignments
                    .iter()
                    .any(|a| a.connection_id == format!("addon:{id}") && !a.enabled.is_empty())
            })
        })
        .map(|(id, enabled)| format!("{id}:{}\n", u8::from(enabled)))
        .collect::<String>();
    let digest = Sha256::digest(listed.as_bytes());
    Ok(digest[..16].iter().map(|b| format!("{b:02x}")).collect())
}

fn listed_by_this_server(connection: &str, simkl_listed: bool) -> bool {
    match connection.split_once(':').map(|(kind, _)| kind) {
        Some("simkl") => simkl_listed,
        Some("xtream" | "m3u") => cfg!(feature = "live-runtime"),
        Some("vsources") => cfg!(feature = "vsources-runtime"),
        _ => true,
    }
}

pub(crate) fn unassign_everywhere(
    db: &Connection,
    account: i64,
    connection: &str,
) -> rusqlite::Result<()> {
    let present: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='engine_profile_configuration')",
        [],
        |row| row.get(0),
    )?;
    if !present {
        return Ok(());
    }
    let profiles = db
        .prepare("SELECT profile_id,revision,value FROM engine_profile_configuration WHERE account_id=?1")?
        .query_map([account], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, u64>(1)?, row.get::<_, String>(2)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (profile, revision, value) in profiles {
        let Ok(mut configuration) = serde_json::from_str::<ProfileConfiguration>(&value) else {
            continue;
        };
        let listed = configuration.assignments.len();
        configuration
            .assignments
            .retain(|assignment| assignment.connection_id != connection);
        if configuration.assignments.len() == listed {
            continue;
        }
        configuration.scope.revision = revision.saturating_add(1);
        let Ok(value) = serde_json::to_string(&configuration) else {
            continue;
        };
        db.execute(
            "UPDATE engine_profile_configuration SET revision=?3,value=?4 WHERE profile_id=?1 AND account_id=?2",
            params![profile, account, configuration.scope.revision, value],
        )?;
    }
    Ok(())
}

fn clamp_assignments(
    configuration: &mut ProfileConfiguration,
    connections: &[IntegrationConnection],
) {
    for assignment in &mut configuration.assignments {
        if let Some(connection) = connections
            .iter()
            .find(|connection| connection.id == assignment.connection_id)
        {
            assignment
                .enabled
                .retain(|capability| connection.capabilities.contains(capability));
        }
    }
}

pub(crate) async fn get(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(profile): Path<i64>,
) -> ApiResult {
    let app = app.with_lease(lease.clone());
    let (configuration, connections) = read(&app, &lease, profile)?;
    Ok(axum::Json(
        json!({"configuration":configuration,"connections":connections}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Update {
    revision: u64,
    browsing_plugin: String,
    assignments: Vec<ProfileAssignment>,
}

pub(crate) async fn update(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(profile): Path<i64>,
    axum::Json(update): axum::Json<Update>,
) -> ApiResult {
    let app = app.with_lease(lease.clone());
    let (mut configuration, connections) = read(&app, &lease, profile)?;
    if update.assignments.len() > 128
        || !matches!(update.browsing_plugin.as_str(), "stremio" | "simkl")
    {
        return Err("Integration is not available".into());
    }
    configuration.browsing_plugin = if update.browsing_plugin == "simkl" {
        "stremio".into()
    } else {
        update.browsing_plugin
    };
    configuration.assignments = update.assignments;
    clamp_assignments(&mut configuration, &connections);
    Registry::builtin()
        .validate(&configuration, &connections)
        .map_err(|_| ApiError::from("Invalid integration assignments"))?;
    let mut db = app
        .db
        .lock()
        .map_err(|_| ApiError::from("Database unavailable"))?;
    app.require_profile(&db, profile)?;
    kids::require_parent(&db, &lease.principal)?;
    let tx = db.transaction().map_err(db_error)?;
    let revision: u64 = tx
        .query_row(
            "SELECT revision FROM engine_profile_configuration WHERE profile_id=?1",
            [profile],
            |r| r.get(0),
        )
        .optional()
        .map_err(db_error)?
        .unwrap_or(0);
    if revision != update.revision {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "Profile configuration changed".into(),
        ));
    }
    crate::simkl::retain_unlinked_capabilities(&tx, profile, &mut configuration)?;
    configuration.scope.revision = revision
        .checked_add(1)
        .ok_or_else(|| ApiError::from("Configuration revision unavailable"))?;
    let stored = serde_json::to_string(&configuration)
        .map_err(|_| ApiError::from("Invalid profile configuration"))?;
    tx.execute("INSERT INTO engine_profile_configuration VALUES(?1,?2,?3,?4) ON CONFLICT(profile_id) DO UPDATE SET revision=excluded.revision,value=excluded.value",params![profile,lease.principal.account_id(),configuration.scope.revision,stored]).map_err(db_error)?;
    tx.commit().map_err(db_error)?;
    drop(db);
    app.addons.tracking_queue.purge_profile(profile);
    clamp_assignments(&mut configuration, &connections);
    Ok(axum::Json(json!({"configuration":configuration})))
}
