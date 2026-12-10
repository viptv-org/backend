use super::{credentials_v2::Credentials, *};
use crate::{
    account_api::{self, Error},
    App, ResourceLease,
};
use axum::{
    extract::{
        rejection::{JsonRejection, QueryRejection},
        Path, Query, State,
    },
    Extension, Json,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::Deserialize;
use zeroize::{Zeroize, Zeroizing};

fn enabled() -> bool {
    true
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Input {
    name: String,
    url: String,
    username: String,
    password: String,
    #[serde(default = "enabled")]
    enabled: bool,
    #[serde(default = "enabled")]
    enable_live: bool,
    #[serde(default = "enabled")]
    enable_movies: bool,
    #[serde(default = "enabled")]
    enable_series: bool,
    #[serde(default = "enabled")]
    filter_adult: bool,
}
impl Drop for Input {
    fn drop(&mut self) {
        self.url.zeroize();
        self.username.zeroize();
        self.password.zeroize();
    }
}
fn storage(_: rusqlite::Error) -> Error {
    Error::Code("provider_storage_unavailable")
}
fn text_valid(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.len() <= max && !value.chars().any(char::is_control)
}
fn own(db: &Connection, account: i64, id: i64) -> Result<(), Error> {
    let exists:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM providers p JOIN provider_ownership o ON o.provider_id=p.id WHERE p.id=?1 AND o.account_id=?2)",params![id,account],|r|r.get(0)).map_err(storage)?;
    if exists {
        Ok(())
    } else {
        Err(Error::Code("provider_not_found"))
    }
}
fn record(db: &Connection, account: i64, id: i64) -> Result<Value, Error> {
    own(db, account, id)?;
    let mut result=db.query_row("SELECT p.id,p.name,p.enabled,p.enable_live,p.enable_movies,p.enable_series,p.credentials_version,p.filter_adult,p.max_connections,i.status,i.exp_date,i.is_trial,i.active_cons,i.max_connections,i.created_at,i.allowed_output_formats,i.server_host,i.server_protocol,i.server_timezone,i.checked_at FROM providers p LEFT JOIN provider_account_info_v2 i ON i.provider_id=p.id WHERE p.id=?1",[id],|r|{
        let checked_at: Option<i64> = r.get(19)?;
        let account_info = if checked_at.is_some() {
            Some(json!({
                "status": r.get::<_, Option<String>>(9)?,
                "exp_date": r.get::<_, Option<i64>>(10)?,
                "is_trial": r.get::<_, bool>(11)?,
                "active_cons": r.get::<_, Option<i64>>(12)?,
                "max_connections": r.get::<_, Option<i64>>(13)?,
                "created_at": r.get::<_, Option<i64>>(14)?,
                "allowed_output_formats": r.get::<_, Option<String>>(15)?.and_then(|value| serde_json::from_str::<Value>(&value).ok()).unwrap_or_else(|| json!([])),
                "server_host": r.get::<_, Option<String>>(16)?,
                "server_protocol": r.get::<_, Option<String>>(17)?,
                "server_timezone": r.get::<_, Option<String>>(18)?,
                "checked_at": checked_at,
            }))
        } else {
            None
        };
        Ok(json!({
            "id":r.get::<_,i64>(0)?,
            "name":r.get::<_,String>(1)?,
            "enabled":r.get::<_,bool>(2)?,
            "enable_live":r.get::<_,bool>(3)?,
            "enable_movies":r.get::<_,bool>(4)?,
            "enable_series":r.get::<_,bool>(5)?,
            "credentials_encrypted":r.get::<_,i64>(6)?==1,
            "filter_adult":r.get::<_,bool>(7)?,
            "max_connections":r.get::<_,i64>(8)?.max(0) as usize,
            "account_info":account_info,
        }))
    }).map_err(storage)?;
    result["refresh"] = refresh_v2::status(db, id)?;
    Ok(result)
}
pub(super) fn managed(db: &Connection, account: i64, id: i64) -> Result<(), Error> {
    own(db, account, id)?;
    let version: i64 = db
        .query_row(
            "SELECT credentials_version FROM providers WHERE id=?1",
            [id],
            |r| r.get(0),
        )
        .map_err(storage)?;
    if version != 1 {
        return Err(Error::Code("provider_encryption_required"));
    }
    Ok(())
}
fn seal(
    vault: &crate::secret_store::Vault,
    account: i64,
    id: i64,
    credentials: &Credentials,
) -> Result<String, Error> {
    let bytes = Zeroizing::new(
        serde_json::to_vec(credentials).map_err(|_| Error::Code("secret_encryption_failed"))?,
    );
    Ok(vault.seal(account, "xtream", &id.to_string(), &bytes)?)
}

fn provider_capabilities(live: bool) -> Vec<viptv_engine::capabilities::Capability> {
    let mut capabilities = vec![viptv_engine::capabilities::Capability::Sources];
    if live {
        capabilities.insert(0, viptv_engine::capabilities::Capability::LiveTv);
    }
    capabilities
}

fn update_profile_assignments(
    db: &Connection,
    account: i64,
    connection: &str,
    capabilities: Option<Vec<viptv_engine::capabilities::Capability>>,
) -> Result<(), Error> {
    let present: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='engine_profile_configuration')",
            [],
            |row| row.get(0),
        )
        .map_err(storage)?;
    if !present {
        return Ok(());
    }
    let profiles = db
        .prepare("SELECT profile_id,revision,value FROM engine_profile_configuration WHERE account_id=?1")
        .map_err(storage)?
        .query_map([account], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(storage)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(storage)?;
    for (profile, revision, value) in profiles {
        let Ok(mut configuration) =
            serde_json::from_str::<viptv_engine::profile::ProfileConfiguration>(&value)
        else {
            continue;
        };
        match &capabilities {
            Some(enabled) => {
                if let Some(assignment) = configuration
                    .assignments
                    .iter_mut()
                    .find(|assignment| assignment.connection_id == connection)
                {
                    assignment.enabled = enabled.clone();
                } else {
                    configuration
                        .assignments
                        .push(viptv_engine::profile::ProfileAssignment {
                            connection_id: connection.to_owned(),
                            enabled: enabled.clone(),
                        });
                }
            }
            None => configuration
                .assignments
                .retain(|assignment| assignment.connection_id != connection),
        }
        configuration.scope.revision = (revision as u64).saturating_add(1);
        db.execute(
            "UPDATE engine_profile_configuration SET revision=?3,value=?4 WHERE profile_id=?1 AND account_id=?2",
            params![
                profile,
                account,
                configuration.scope.revision as i64,
                serde_json::to_string(&configuration)
                    .map_err(|_| Error::Code("provider_storage_unavailable"))?
            ],
        )
        .map_err(storage)?;
    }
    Ok(())
}

fn assign_provider(
    db: &Connection,
    account: i64,
    provider: i64,
    live: bool,
) -> Result<(), Error> {
    update_profile_assignments(
        db,
        account,
        &format!("iptv:{provider}"),
        Some(provider_capabilities(live)),
    )
}

fn unassign_provider(db: &Connection, account: i64, provider: i64) -> Result<(), Error> {
    update_profile_assignments(db, account, &format!("iptv:{provider}"), None)
}

#[derive(Clone, Debug, Default)]
pub(crate) struct XtreamAccountInfo {
    pub(crate) status: Option<String>,
    pub(crate) exp_date: Option<i64>,
    pub(crate) is_trial: bool,
    pub(crate) active_cons: Option<i64>,
    pub(crate) max_connections: Option<i64>,
    pub(crate) created_at: Option<i64>,
    pub(crate) allowed_output_formats: Vec<String>,
    pub(crate) server_host: Option<String>,
    pub(crate) server_protocol: Option<String>,
    pub(crate) server_timezone: Option<String>,
    pub(crate) checked_at: i64,
}

fn scalar_i64(value: Option<&Value>) -> Option<i64> {
    let value = value?;
    value
        .as_i64()
        .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
}

fn scalar_bool(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(value)) => *value,
        Some(Value::Number(value)) => value.as_i64() == Some(1),
        Some(Value::String(value)) => {
            let value = value.trim();
            value == "1" || value.eq_ignore_ascii_case("true")
        }
        _ => false,
    }
}

fn output_formats(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| item.as_str())
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .map(str::to_owned)
            .collect(),
        Some(Value::String(value)) => value
            .split(',')
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    }
}

fn parse_account_info(value: &Value, checked_at: i64) -> XtreamAccountInfo {
    let user = &value["user_info"];
    let server = &value["server_info"];
    XtreamAccountInfo {
        status: user
            .get("status")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|status| !status.is_empty())
            .map(str::to_owned),
        exp_date: scalar_i64(user.get("exp_date")),
        is_trial: scalar_bool(user.get("is_trial")),
        active_cons: scalar_i64(user.get("active_cons")),
        max_connections: scalar_i64(user.get("max_connections")).map(|limit| limit.max(0)),
        created_at: scalar_i64(user.get("created_at")),
        allowed_output_formats: output_formats(user.get("allowed_output_formats")),
        server_host: server
            .get("url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|host| !host.is_empty())
            .map(str::to_owned),
        server_protocol: server
            .get("server_protocol")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|protocol| !protocol.is_empty())
            .map(str::to_owned),
        server_timezone: server
            .get("timezone")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|timezone| !timezone.is_empty())
            .map(str::to_owned),
        checked_at,
    }
}

pub(super) async fn login(
    service: &ProviderService,
    credentials: &Credentials,
) -> Result<XtreamAccountInfo, Error> {
    let _permit = service
        .semaphore
        .clone()
        .try_acquire_owned()
        .map_err(|_| Error::Code("provider_checks_busy"))?;
    let mut url = transport_v2::base(&credentials.url, service.fixture_transport())?
        .join("player_api.php")
        .map_err(|_| Error::Code("invalid_provider_endpoint"))?;
    url.query_pairs_mut()
        .append_pair("username", &credentials.username)
        .append_pair("password", &credentials.password);
    let value = service
        .protected_json(url, 256 * 1024)
        .await
        .map_err(|code| provider_error(&code))?;
    let user = &value["user_info"];
    let expiry = user["exp_date"]
        .as_i64()
        .or_else(|| user["exp_date"].as_str().and_then(|s| s.parse().ok()));
    if !(user["auth"] == 1 || user["auth"] == "1" || user["auth"] == true)
        || expiry.is_some_and(|at| at > 0 && at <= crate::util::now())
        || user
            .get("status")
            .is_some_and(|s| s.as_str().is_none_or(|s| !s.eq_ignore_ascii_case("active")))
    {
        return Err(Error::Code("provider_credentials_rejected"));
    }
    let info = parse_account_info(&value, crate::util::now());
    if info.max_connections.is_some_and(|limit| limit > 1_000_000) {
        return Err(Error::Code("provider_protocol_invalid"));
    }
    Ok(info)
}

fn store_account_info(
    db: &Connection,
    id: i64,
    info: &XtreamAccountInfo,
) -> Result<(), Error> {
    db.execute(
        "INSERT INTO provider_account_info_v2(provider_id,status,exp_date,is_trial,active_cons,max_connections,created_at,allowed_output_formats,server_host,server_protocol,server_timezone,checked_at)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)
         ON CONFLICT(provider_id) DO UPDATE SET status=excluded.status,exp_date=excluded.exp_date,is_trial=excluded.is_trial,active_cons=excluded.active_cons,max_connections=excluded.max_connections,created_at=excluded.created_at,allowed_output_formats=excluded.allowed_output_formats,server_host=excluded.server_host,server_protocol=excluded.server_protocol,server_timezone=excluded.server_timezone,checked_at=excluded.checked_at",
        params![
            id,
            info.status,
            info.exp_date,
            info.is_trial,
            info.active_cons,
            info.max_connections,
            info.created_at,
            serde_json::to_string(&info.allowed_output_formats)
                .map_err(|_| Error::Code("provider_storage_unavailable"))?,
            info.server_host,
            info.server_protocol,
            info.server_timezone,
            info.checked_at
        ],
    )
    .map_err(storage)?;
    if let Some(limit) = info.max_connections {
        db.execute(
            "UPDATE providers SET max_connections=?2 WHERE id=?1",
            params![id, limit],
        )
        .map_err(storage)?;
    }
    Ok(())
}

pub(super) fn persist_account_info(
    db: &Connection,
    id: i64,
    info: &XtreamAccountInfo,
) -> Result<(), Error> {
    store_account_info(db, id, info)
}
fn provider_error(code: &str) -> Error {
    Error::Code(crate::service_errors::provider(code).unwrap_or("provider_unavailable"))
}
pub(crate) async fn create(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    body: Result<Json<Input>, JsonRejection>,
) -> Result<Json<Value>, Error> {
    let Json(value) = body.map_err(|_| Error::Code("invalid_provider_configuration"))?;
    account_api::run(app.clone(), lease.clone(), |_, account| Ok(account)).await?;
    let vault = app
        .secret_vault
        .clone()
        .ok_or(Error::Code("secret_store_not_configured"))?;
    if !text_valid(&value.name, 200)
        || !text_valid(&value.username, 512)
        || !text_valid(&value.password, 2048)
    {
        return Err(Error::Code("invalid_provider_configuration"));
    }
    let base = transport_v2::base(&value.url, app.providers.fixture_transport())?;
    let credentials = Credentials {
        url: base.as_str().trim_end_matches('/').into(),
        username: value.username.clone(),
        password: value.password.clone(),
    };
    let connection_limit = login(&app.providers, &credentials).await?;
    account_api::work(app,lease,move |db,account| {
        let tx=db.unchecked_transaction().map_err(storage)?;
        let count:i64=tx.query_row("SELECT count(*) FROM provider_ownership WHERE account_id=?1",[account],|r|r.get(0)).map_err(storage)?;
        if count>=64 {return Err(Error::Code("too_many_providers"));}
        let ids=tx.prepare("SELECT p.id FROM providers p JOIN provider_ownership o ON o.provider_id=p.id WHERE o.account_id=?1").map_err(storage)?.query_map([account],|r|r.get::<_,i64>(0)).map_err(storage)?.collect::<rusqlite::Result<Vec<_>>>().map_err(storage)?;
        for id in ids {
            let old=read_credentials(&tx,&vault,account,id)?;
            if old.url.trim_end_matches('/')==credentials.url && old.username==credentials.username {return Err(Error::Code("provider_already_configured"));}
        }
        tx.execute("INSERT INTO providers(name,url,username,password,enabled,enable_live,enable_movies,enable_series,credentials_version,max_connections,filter_adult) VALUES(?1,'','','',?2,?3,?4,?5,1,?6,?7)",params![value.name,value.enabled,value.enable_live,value.enable_movies,value.enable_series,connection_limit.max_connections.unwrap_or(0),value.filter_adult]).map_err(storage)?;
        let id=tx.last_insert_rowid();
        tx.execute("INSERT INTO provider_ownership VALUES(?1,?2)",params![id,account]).map_err(storage)?;
        tx.execute("INSERT INTO provider_credentials_v2 VALUES(?1,?2,?3)",params![id,account,seal(&vault,account,id,&credentials)?]).map_err(storage)?;
        store_account_info(&tx,id,&connection_limit)?;
        if value.enabled {
            assign_provider(&tx,account,id,value.enable_live)?;
        }
        v2::live_catalog(&tx,account,None)?;
        refresh_v2::enqueue(&tx,account,id,false)?;
        let result=record(&tx,account,id)?;
        tx.commit().map_err(storage)?;
        Ok(result)
    }).await
}
fn read_credentials(
    db: &Connection,
    vault: &crate::secret_store::Vault,
    account: i64,
    id: i64,
) -> Result<Credentials, Error> {
    own(db, account, id)?;
    let mut provider = db
        .query_row(
            "SELECT name,url,username,password FROM providers WHERE id=?1",
            [id],
            |r| {
                Ok(Provider {
                    id,
                    name: r.get(0)?,
                    url: r.get(1)?,
                    username: r.get(2)?,
                    password: r.get(3)?,
                    sealed: None,
                })
            },
        )
        .map_err(storage)?;
    credentials_v2::read(db, Some(vault), &mut provider)
        .map_err(|_| Error::Code("secret_authentication_failed"))?;
    Ok(Credentials {
        url: provider.url,
        username: provider.username,
        password: provider.password,
    })
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PageQuery {
    cursor: Option<String>,
    #[serde(default = "page_size")]
    limit: usize,
}
fn page_size() -> usize {
    50
}
pub(crate) async fn list(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    query: Result<Query<PageQuery>, QueryRejection>,
) -> Result<Json<Value>, Error> {
    let Query(q) = query.map_err(|_| Error::Code("invalid_catalog_query"))?;
    if !(1..=200).contains(&q.limit) {
        return Err(Error::Code("invalid_catalog_query"));
    }
    account_api::work(app,lease,move |db,account| {
        let after=if let Some(cursor)=q.cursor {if cursor.len()>256 {return Err(Error::Code("invalid_cursor"));} let (owner,id):(i64,i64)=serde_json::from_slice(&URL_SAFE_NO_PAD.decode(cursor).map_err(|_|Error::Code("invalid_cursor"))?).map_err(|_|Error::Code("invalid_cursor"))?;if owner!=account || id<0 {return Err(Error::Code("invalid_cursor"));}id} else {0};
        let mut ids=db.prepare("SELECT provider_id FROM provider_ownership WHERE account_id=?1 AND provider_id>?2 ORDER BY provider_id LIMIT ?3").map_err(storage)?.query_map(params![account,after,q.limit+1],|r|r.get::<_,i64>(0)).map_err(storage)?.collect::<rusqlite::Result<Vec<_>>>().map_err(storage)?;
        let more=ids.len()>q.limit;ids.truncate(q.limit);
        let cursor=if more {Some(URL_SAFE_NO_PAD.encode(serde_json::to_vec(&(account,ids.last())).map_err(|_|Error::Code("invalid_cursor"))?))}else{None};
        let items=ids.into_iter().map(|id|record(db,account,id)).collect::<Result<Vec<_>,_>>()?;
        Ok(json!({"items":items,"next_cursor":cursor}))
    }).await
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Patch {
    name: Option<String>,
    enabled: Option<bool>,
    enable_live: Option<bool>,
    enable_movies: Option<bool>,
    enable_series: Option<bool>,
    filter_adult: Option<bool>,
}
pub(crate) async fn update(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(id): Path<i64>,
    body: Result<Json<Patch>, JsonRejection>,
) -> Result<Json<Value>, Error> {
    let Json(p) = body.map_err(|_| Error::Code("invalid_provider_configuration"))?;
    if p.name.as_ref().is_some_and(|n| !text_valid(n, 200))
        || (p.name.is_none()
            && p.enabled.is_none()
            && p.enable_live.is_none()
            && p.enable_movies.is_none()
            && p.enable_series.is_none()
            && p.filter_adult.is_none())
    {
        return Err(Error::Code("invalid_provider_configuration"));
    }
    account_api::work(app,lease,move |db,account| {
        let tx=db.unchecked_transaction().map_err(storage)?;
        managed(&tx,account,id)?;
        tx.execute("UPDATE providers SET name=COALESCE(?2,name),enabled=COALESCE(?3,enabled),enable_live=COALESCE(?4,enable_live),enable_movies=COALESCE(?5,enable_movies),enable_series=COALESCE(?6,enable_series),filter_adult=COALESCE(?7,filter_adult) WHERE id=?1",params![id,p.name,p.enabled,p.enable_live,p.enable_movies,p.enable_series,p.filter_adult]).map_err(storage)?;
        if p.enabled == Some(true) || p.enable_live == Some(true) {
            let live:bool=tx.query_row("SELECT enabled=1 AND enable_live=1 FROM providers WHERE id=?1",[id],|r|r.get(0)).map_err(storage)?;
            assign_provider(&tx,account,id,live)?;
        }
        v2::live_catalog(&tx,account,None)?;
        if p.enabled.is_some() || p.enable_live.is_some() || p.enable_movies.is_some() || p.enable_series.is_some() {refresh_v2::enqueue(&tx,account,id,true)?;}
        let result=record(&tx,account,id)?;tx.commit().map_err(storage)?;Ok(result)
    }).await
}
pub(crate) async fn delete(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, Error> {
    let gates = app.providers.playback_gates.clone();
    account_api::work(app, lease, move |db, account| {
        let tx = db.unchecked_transaction().map_err(storage)?;
        managed(&tx, account, id)?;
        let legacy_pool:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='provider_pools')",[],|row|row.get(0)).map_err(storage)?;
        if legacy_pool {tx.execute("DELETE FROM provider_pools WHERE provider_id=?1", [id]).map_err(storage)?;}
        unassign_provider(&tx, account, id)?;
        tx.execute("DELETE FROM providers WHERE id=?1", [id])
            .map_err(storage)?;
        v2::live_catalog(&tx, account, None)?;
        tx.commit().map_err(storage)?;
        if let Ok(mut gates) = gates.lock() {
            gates.remove(&-id);
        }
        Ok(json!({"ok":true}))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Renewal {
    password: String,
}
impl Drop for Renewal {
    fn drop(&mut self) {
        self.password.zeroize();
    }
}
pub(crate) async fn renew(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(id): Path<i64>,
    body: Result<Json<Renewal>, JsonRejection>,
) -> Result<Json<Value>, Error> {
    let Json(value) = body.map_err(|_| Error::Code("invalid_provider_configuration"))?;
    if !text_valid(&value.password, 2048) {
        return Err(Error::Code("invalid_provider_configuration"));
    }
    account_api::run(app.clone(), lease.clone(), |_, account| Ok(account)).await?;
    let vault = app
        .secret_vault
        .clone()
        .ok_or(Error::Code("secret_store_not_configured"))?;
    let reading = vault.clone();
    let (mut credentials, prior) =
        account_api::run(app.clone(), lease.clone(), move |db, account| {
            managed(db, account, id)?;
            let prior: String = db
                .query_row(
                    "SELECT secret FROM provider_credentials_v2 WHERE provider_id=?1",
                    [id],
                    |r| r.get(0),
                )
                .map_err(storage)?;
            Ok((read_credentials(db, &reading, account, id)?, prior))
        })
        .await?;
    credentials.password.zeroize();
    credentials.password = value.password.clone();
    let limit = login(&app.providers, &credentials).await?;
    account_api::work(app,lease,move |db,account| {
        let tx=db.unchecked_transaction().map_err(storage)?;managed(&tx,account,id)?;
        let changed=tx.execute("UPDATE provider_credentials_v2 SET secret=?3 WHERE provider_id=?1 AND account_id=?2 AND secret=?4",params![id,account,seal(&vault,account,id,&credentials)?,prior]).map_err(storage)?;
        if changed!=1 {return Err(Error::Code("source_configuration_changed"));}
        store_account_info(&tx,id,&limit)?;
        tx.execute("DELETE FROM provider_cache WHERE provider_id=?1",[id]).map_err(storage)?;
        refresh_v2::enqueue(&tx,account,id,true)?;
        let result=record(&tx,account,id)?;tx.commit().map_err(storage)?;Ok(result)
    }).await
}

pub(crate) async fn check(
    State(app): State<App>,
    Extension(lease): Extension<ResourceLease>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, Error> {
    account_api::run(app.clone(), lease.clone(), move |db, account| {
        managed(db, account, id)
    })
    .await?;
    let vault = app
        .secret_vault
        .clone()
        .ok_or(Error::Code("secret_store_not_configured"))?;
    let reading = vault.clone();
    let credentials = account_api::run(app.clone(), lease.clone(), move |db, account| {
        managed(db, account, id)?;
        read_credentials(db, &reading, account, id)
    })
    .await?;
    let info = login(&app.providers, &credentials).await?;
    account_api::work(app, lease, move |db, account| {
        let tx = db.unchecked_transaction().map_err(storage)?;
        managed(&tx, account, id)?;
        store_account_info(&tx, id, &info)?;
        let result = record(&tx, account, id)?;
        tx.commit().map_err(storage)?;
        Ok(result)
    })
    .await
}
