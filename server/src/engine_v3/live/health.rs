use super::*;
use crate::engine_v3::live::matcher::QualityRank;
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    OnceLock,
};
use tokio::sync::Semaphore;

pub(crate) fn init(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS live_stream_health(
            source_id TEXT NOT NULL,
            raw_channel_id TEXT NOT NULL,
            status TEXT NOT NULL,
            width INTEGER,
            height INTEGER,
            fps REAL,
            video_codec TEXT,
            audio_codec TEXT,
            bitrate_kbps INTEGER,
            checked_at INTEGER NOT NULL,
            last_alive_at INTEGER,
            error_code TEXT,
            PRIMARY KEY(source_id, raw_channel_id)
        );",
    )
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct HealthJobStatus {
    pub state: String,
    pub checked: usize,
    pub total: usize,
    pub alive: usize,
    pub dead: usize,
    pub skipped: usize,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
}

impl HealthJobStatus {
    pub(crate) fn idle() -> Self {
        Self {
            state: "idle".into(),
            ..Default::default()
        }
    }
}

#[derive(Default)]
pub(crate) struct Jobs {
    states: Mutex<HashMap<i64, HealthJobStatus>>,
    cancels: Mutex<HashMap<i64, Arc<AtomicBool>>>,
}

impl Jobs {
    pub(crate) fn status(&self, account_id: i64) -> HealthJobStatus {
        self.states
            .lock()
            .ok()
            .and_then(|map| map.get(&account_id).cloned())
            .unwrap_or_else(HealthJobStatus::idle)
    }

    fn try_start(
        &self,
        account_id: i64,
        total: usize,
        started_at: i64,
        scope: Option<String>,
    ) -> Option<(HealthJobStatus, Arc<AtomicBool>)> {
        let mut map = self.states.lock().ok()?;
        if map
            .get(&account_id)
            .is_some_and(|s| s.state == "running")
        {
            return None;
        }
        let status = HealthJobStatus {
            state: "running".into(),
            checked: 0,
            total,
            alive: 0,
            dead: 0,
            skipped: 0,
            started_at: Some(started_at),
            finished_at: None,
            scope,
        };
        map.insert(account_id, status.clone());
        let cancel = Arc::new(AtomicBool::new(false));
        if let Ok(mut cancels) = self.cancels.lock() {
            cancels.insert(account_id, cancel.clone());
        }
        Some((status, cancel))
    }

    pub(crate) fn cancel(&self, account_id: i64) -> HealthJobStatus {
        if let Ok(cancels) = self.cancels.lock() {
            if let Some(flag) = cancels.get(&account_id) {
                flag.store(true, Ordering::SeqCst);
            }
        }
        if let Ok(mut map) = self.states.lock() {
            if let Some(status) = map.get_mut(&account_id) {
                if status.state == "running" {
                    status.state = "cancelled".into();
                    status.finished_at = Some(util::now());
                }
                return status.clone();
            }
        }
        HealthJobStatus::idle()
    }

    fn cancel_flag(&self, account_id: i64) -> Arc<AtomicBool> {
        self.cancels
            .lock()
            .ok()
            .and_then(|map| map.get(&account_id).cloned())
            .unwrap_or_else(|| Arc::new(AtomicBool::new(false)))
    }

    fn record_step(&self, account_id: i64, outcome: &ProbeOutcome) {
        if let Ok(mut map) = self.states.lock() {
            if let Some(status) = map.get_mut(&account_id) {
                status.checked += 1;
                match outcome {
                    ProbeOutcome::Alive { .. } => status.alive += 1,
                    ProbeOutcome::Dead { .. } => status.dead += 1,
                    ProbeOutcome::Skipped { .. } => status.skipped += 1,
                }
            }
        }
    }

    fn finish(&self, account_id: i64, state: &str, finished_at: i64) {
        if let Ok(mut map) = self.states.lock() {
            if let Some(status) = map.get_mut(&account_id) {
                if status.state == "running" {
                    status.state = state.into();
                    status.finished_at = Some(finished_at);
                }
            }
        }
        if let Ok(mut cancels) = self.cancels.lock() {
            cancels.remove(&account_id);
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HealthCheckRequest {
    #[serde(default)]
    pub source_ids: Option<Vec<String>>,
    #[serde(default)]
    pub category_ids: Option<Vec<String>>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub scope: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct StreamHealthRecord {
    pub status: String,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub fps: Option<f64>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub bitrate_kbps: Option<i64>,
    pub checked_at: i64,
    pub last_alive_at: Option<i64>,
    pub error_code: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ProbeOutcome {
    Alive {
        width: Option<i64>,
        height: Option<i64>,
        fps: Option<f64>,
        video_codec: Option<String>,
        audio_codec: Option<String>,
        bitrate_kbps: Option<i64>,
    },
    Dead {
        error_code: String,
    },
    Skipped {
        error_code: String,
    },
}

pub(crate) fn health_sort_rank(status: Option<&str>) -> u8 {
    match status {
        Some("alive") => 2,
        Some("dead") => 0,
        _ => 1,
    }
}

pub(crate) fn effective_quality_rank(name_rank: i32, record: Option<&StreamHealthRecord>) -> i32 {
    if let Some(height) = record.and_then(|r| r.height).filter(|&h| h > 0) {
        QualityRank::from_height(height).as_i32()
    } else {
        name_rank
    }
}

pub(crate) fn load_health_map(
    db: &Connection,
    keys: &[(String, String)],
) -> Result<HashMap<(String, String), StreamHealthRecord>, ApiError> {
    let mut out = HashMap::new();
    if keys.is_empty() {
        return Ok(out);
    }
    let mut stmt = db
        .prepare(
            "SELECT status, width, height, fps, video_codec, audio_codec, bitrate_kbps,
                    checked_at, last_alive_at, error_code
             FROM live_stream_health
             WHERE source_id=?1 AND raw_channel_id=?2",
        )
        .map_err(db_error)?;
    for (source_id, raw_channel_id) in keys {
        if let Some(record) = stmt
            .query_row(params![source_id, raw_channel_id], |r| {
                Ok(StreamHealthRecord {
                    status: r.get(0)?,
                    width: r.get(1)?,
                    height: r.get(2)?,
                    fps: r.get(3)?,
                    video_codec: r.get(4)?,
                    audio_codec: r.get(5)?,
                    bitrate_kbps: r.get(6)?,
                    checked_at: r.get(7)?,
                    last_alive_at: r.get(8)?,
                    error_code: r.get(9)?,
                })
            })
            .optional()
            .map_err(db_error)?
        {
            out.insert((source_id.clone(), raw_channel_id.clone()), record);
        }
    }
    Ok(out)
}

pub(crate) fn record_outcome(
    db: &Connection,
    source_id: &str,
    raw_channel_id: &str,
    outcome: &ProbeOutcome,
    now: i64,
) -> rusqlite::Result<()> {
    match outcome {
        ProbeOutcome::Alive {
            width,
            height,
            fps,
            video_codec,
            audio_codec,
            bitrate_kbps,
        } => {
            db.execute(
                "INSERT INTO live_stream_health(
                    source_id, raw_channel_id, status, width, height, fps,
                    video_codec, audio_codec, bitrate_kbps, checked_at, last_alive_at, error_code
                 ) VALUES(?1, ?2, 'alive', ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9, NULL)
                 ON CONFLICT(source_id, raw_channel_id) DO UPDATE SET
                    status='alive',
                    width=COALESCE(excluded.width, live_stream_health.width),
                    height=COALESCE(excluded.height, live_stream_health.height),
                    fps=COALESCE(excluded.fps, live_stream_health.fps),
                    video_codec=COALESCE(excluded.video_codec, live_stream_health.video_codec),
                    audio_codec=COALESCE(excluded.audio_codec, live_stream_health.audio_codec),
                    bitrate_kbps=COALESCE(excluded.bitrate_kbps, live_stream_health.bitrate_kbps),
                    checked_at=excluded.checked_at,
                    last_alive_at=excluded.last_alive_at,
                    error_code=NULL",
                params![
                    source_id,
                    raw_channel_id,
                    width,
                    height,
                    fps,
                    video_codec,
                    audio_codec,
                    bitrate_kbps,
                    now,
                ],
            )?;
        }
        ProbeOutcome::Dead { error_code } => {
            db.execute(
                "INSERT INTO live_stream_health(
                    source_id, raw_channel_id, status, checked_at, last_alive_at, error_code
                 ) VALUES(?1, ?2, 'dead', ?3, NULL, ?4)
                 ON CONFLICT(source_id, raw_channel_id) DO UPDATE SET
                    status='dead',
                    checked_at=excluded.checked_at,
                    error_code=excluded.error_code",
                params![source_id, raw_channel_id, now, error_code],
            )?;
        }
        ProbeOutcome::Skipped { error_code } => {
            db.execute(
                "INSERT INTO live_stream_health(
                    source_id, raw_channel_id, status, checked_at, last_alive_at, error_code
                 ) VALUES(?1, ?2, 'skipped', ?3, NULL, ?4)
                 ON CONFLICT(source_id, raw_channel_id) DO UPDATE SET
                    status='skipped',
                    checked_at=excluded.checked_at,
                    error_code=excluded.error_code",
                params![source_id, raw_channel_id, now, error_code],
            )?;
        }
    }
    Ok(())
}

pub(crate) fn classify_http_status(status: u16) -> ProbeOutcome {
    if (200..300).contains(&status) {
        ProbeOutcome::Alive {
            width: None,
            height: None,
            fps: None,
            video_codec: None,
            audio_codec: None,
            bitrate_kbps: None,
        }
    } else if matches!(status, 429 | 503 | 509) {
        ProbeOutcome::Skipped {
            error_code: format!("http_{status}"),
        }
    } else {
        ProbeOutcome::Dead {
            error_code: format!("http_{status}"),
        }
    }
}

fn parse_frame_rate(raw: &str) -> Option<f64> {
    if let Some((num, den)) = raw.split_once('/') {
        let n: f64 = num.trim().parse().ok()?;
        let d: f64 = den.trim().parse().ok()?;
        if d > 0.0 && n > 0.0 {
            let v = n / d;
            if v.is_finite() && v <= 240.0 {
                return Some((v * 100.0).round() / 100.0);
            }
        }
        return None;
    }
    let v: f64 = raw.trim().parse().ok()?;
    (v.is_finite() && v > 0.0 && v <= 240.0).then(|| (v * 100.0).round() / 100.0)
}

pub(crate) fn parse_ffprobe_json(bytes: &[u8]) -> Option<ProbeOutcome> {
    let value: Value = serde_json::from_slice(bytes).ok()?;
    let streams = value.get("streams")?.as_array()?;
    let video = streams
        .iter()
        .find(|s| s["codec_type"].as_str() == Some("video"));
    let audio = streams
        .iter()
        .find(|s| s["codec_type"].as_str() == Some("audio"));

    if video.is_none() && audio.is_some() {
        return Some(ProbeOutcome::Skipped {
            error_code: "audio_only".into(),
        });
    }
    let video = video?;
    let width = video["width"].as_i64().filter(|&w| w > 0);
    let height = video["height"].as_i64().filter(|&h| h > 0);
    let fps = video["avg_frame_rate"]
        .as_str()
        .and_then(parse_frame_rate)
        .or_else(|| video["r_frame_rate"].as_str().and_then(parse_frame_rate));
    let video_codec = video["codec_name"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let audio_codec = audio
        .and_then(|a| a["codec_name"].as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let bitrate_kbps = value["format"]["bit_rate"]
        .as_str()
        .and_then(|s| s.parse::<i64>().ok())
        .or_else(|| video["bit_rate"].as_str().and_then(|s| s.parse::<i64>().ok()))
        .filter(|&b| b > 0)
        .map(|b| b / 1000);

    Some(ProbeOutcome::Alive {
        width,
        height,
        fps,
        video_codec,
        audio_codec,
        bitrate_kbps,
    })
}

static HAS_FFPROBE: OnceLock<bool> = OnceLock::new();

fn ffprobe_available() -> bool {
    *HAS_FFPROBE.get_or_init(|| {
        std::process::Command::new("ffprobe")
            .arg("-version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    })
}

async fn run_ffprobe(url: &str) -> Option<ProbeOutcome> {
    if !ffprobe_available() {
        return None;
    }
    let output = tokio::time::timeout(
        Duration::from_secs(6),
        tokio::process::Command::new("ffprobe")
            .args([
                "-v",
                "quiet",
                "-print_format",
                "json",
                "-show_streams",
                "-show_format",
                "-analyzeduration",
                "2000000",
                "-probesize",
                "500000",
                url,
            ])
            .output(),
    )
    .await
    .ok()?
    .ok()?;

    if !output.status.success() {
        return None;
    }
    parse_ffprobe_json(&output.stdout)
}

pub(crate) async fn probe_url(client: &reqwest::Client, url: &str) -> ProbeOutcome {
    let http_result = tokio::time::timeout(
        Duration::from_secs(6),
        client
            .get(url)
            .header(header::USER_AGENT, "VIPTV/1.0")
            .send(),
    )
    .await;

    let response = match http_result {
        Err(_) => {
            return ProbeOutcome::Skipped {
                error_code: "timeout".into(),
            };
        }
        Ok(Err(err)) => {
            if err.is_timeout() {
                return ProbeOutcome::Skipped {
                    error_code: "timeout".into(),
                };
            }
            return ProbeOutcome::Dead {
                error_code: "connect_failed".into(),
            };
        }
        Ok(Ok(resp)) => resp,
    };

    let status = response.status().as_u16();
    let classified = classify_http_status(status);
    if !matches!(classified, ProbeOutcome::Alive { .. }) {
        return classified;
    }
    drop(response);

    if let Some(probed) = run_ffprobe(url).await {
        return probed;
    }

    classified
}

#[derive(Clone, Debug)]
pub(crate) struct ProbeTarget {
    pub source_id: String,
    pub raw_channel_id: String,
    pub url: String,
    pub max_connections: usize,
}

pub(crate) fn collect_targets(
    app: &App,
    live_cache: &HashMap<String, Cache>,
    account_id: i64,
    req: &HealthCheckRequest,
) -> Result<(Vec<ProbeTarget>, String), ApiError> {
    let source_filter: Option<HashSet<String>> = req
        .source_ids
        .as_ref()
        .filter(|v| !v.is_empty())
        .map(|v| v.iter().cloned().collect());
    let category_filter: Option<HashSet<String>> = req
        .category_ids
        .as_ref()
        .filter(|v| !v.is_empty())
        .map(|v| v.iter().cloned().collect());

    let requested_scope = req
        .scope
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase());
    let active_lineup_id: Option<String> = {
        let db = app
            .db
            .lock()
            .map_err(|_| ApiError::from("Database unavailable"))?;
        let settings = crate::engine_v3::live::categories::get_settings(&db, account_id)?;
        if settings.mode == "lineup" {
            settings.active_lineup_id
        } else {
            None
        }
    };
    let use_lineup_scope = match requested_scope.as_deref() {
        Some("lineup") => active_lineup_id.is_some(),
        Some("all") => false,
        _ => {
            source_filter.is_none()
                && category_filter.is_none()
                && active_lineup_id.is_some()
        }
    };

    let limit = req
        .limit
        .unwrap_or(if use_lineup_scope { 2000 } else { 200 })
        .clamp(1, 5000);
    let scoped_providers = app.providers.for_account(account_id);
    let mut targets = Vec::new();
    let mut seen_keys: HashSet<(String, String)> = HashSet::new();

    if use_lineup_scope {
        if let Some(ref lineup_id) = active_lineup_id {
            let (lineup_rows, conn_caps): (Vec<(String, String)>, HashMap<i64, i64>) = {
                let db = app
                    .db
                    .lock()
                    .map_err(|_| ApiError::from("Database unavailable"))?;
                let mut stmt = db
                    .prepare(
                        "SELECT s.source_id, s.raw_channel_id
                         FROM live_lineup_channel_streams s
                         JOIN live_lineup_channels c ON c.id = s.channel_id
                         WHERE c.account_id=?1 AND c.lineup_id=?2
                         ORDER BY c.channel_number, c.id, s.priority, s.source_id, s.raw_channel_id",
                    )
                    .map_err(db_error)?;
                let streams = stmt
                    .query_map(params![account_id, lineup_id], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                    })
                    .map_err(db_error)?
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(db_error)?;
                let mut cap_stmt = db
                    .prepare(
                        "SELECT p.id, p.max_connections
                         FROM providers p
                         JOIN provider_ownership o ON o.provider_id=p.id
                         WHERE o.account_id=?1 AND p.enabled=1 AND p.enable_live=1",
                    )
                    .map_err(db_error)?;
                let caps = cap_stmt
                    .query_map([account_id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))
                    .map_err(db_error)?
                    .collect::<rusqlite::Result<HashMap<_, _>>>()
                    .map_err(db_error)?;
                (streams, caps)
            };

            for (source_id, raw_id) in lineup_rows {
                if targets.len() >= limit {
                    break;
                }
                if !seen_keys.insert((source_id.clone(), raw_id.clone())) {
                    continue;
                }
                if let Some(provider_id) = source_id
                    .strip_prefix("iptv:")
                    .and_then(|s| s.parse::<i64>().ok())
                {
                    let Some(&max_conn) = conn_caps.get(&provider_id) else {
                        continue;
                    };
                    if let Ok((url, _)) = scoped_providers.channel_source(&raw_id) {
                        // Leave 1 slot of headroom when max_connections > 1 so active viewing isn't starved.
                        let conn_cap = if max_conn > 1 {
                            usize::try_from(max_conn - 1).unwrap_or(1).clamp(1, 3)
                        } else {
                            1
                        };
                        targets.push(ProbeTarget {
                            source_id,
                            raw_channel_id: raw_id,
                            url,
                            max_connections: conn_cap,
                        });
                    }
                } else if let Some(cache) = live_cache.get(&source_id) {
                    if let Some(src) = cache
                        .channels
                        .iter()
                        .find(|c| c.channel.id == raw_id)
                        .and_then(|c| c.sources.first())
                    {
                        targets.push(ProbeTarget {
                            source_id,
                            raw_channel_id: raw_id,
                            url: src.url.clone(),
                            max_connections: 1,
                        });
                    }
                }
            }
            if !targets.is_empty() {
                return Ok((targets, "lineup".into()));
            }
        }
    }

    let rows: Vec<(i64, String, Option<String>, i64)> = {
        let db = app
            .db
            .lock()
            .map_err(|_| ApiError::from("Database unavailable"))?;
        let mut stmt = db
            .prepare(
                "SELECT l.provider_id, l.id, l.category_id, p.max_connections
                 FROM provider_live l
                 JOIN providers p ON p.id=l.provider_id
                 JOIN provider_ownership o ON o.provider_id=p.id
                 WHERE o.account_id=?1 AND p.enabled=1 AND p.enable_live=1
                 ORDER BY l.provider_id, l.ordinal, l.id",
            )
            .map_err(db_error)?;
        let collected = stmt
            .query_map([account_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })
            .map_err(db_error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db_error)?;
        collected
    };

    for (provider_id, raw_id, cat_id, max_conn) in rows {
        if targets.len() >= limit {
            break;
        }
        let source_id = format!("iptv:{provider_id}");
        if let Some(ref sf) = source_filter {
            if !sf.contains(&source_id) {
                continue;
            }
        }
        if let Some(ref cf) = category_filter {
            let scoped_cat = cat_id
                .as_deref()
                .map(|c| format!("{source_id}::{c}"));
            let matches = cat_id.as_deref().is_some_and(|c| cf.contains(c))
                || scoped_cat.as_deref().is_some_and(|c| cf.contains(c));
            if !matches {
                continue;
            }
        }
        if !seen_keys.insert((source_id.clone(), raw_id.clone())) {
            continue;
        }
        if let Ok((url, _)) = scoped_providers.channel_source(&raw_id) {
            let conn_cap = if max_conn > 1 {
                usize::try_from(max_conn - 1).unwrap_or(1).clamp(1, 3)
            } else {
                1
            };
            targets.push(ProbeTarget {
                source_id,
                raw_channel_id: raw_id,
                url,
                max_connections: conn_cap,
            });
        }
    }

    if targets.len() < limit {
        let private_ids: Vec<String> = {
            let db = app
                .db
                .lock()
                .map_err(|_| ApiError::from("Database unavailable"))?;
            let mut ids = Vec::new();
            for (table, prefix) in [
                ("engine_m3u_connections", "m3u"),
                ("engine_xtream_connections", "xtream"),
            ] {
                let mut stmt = db
                    .prepare(&format!(
                        "SELECT id FROM {table} WHERE account_id=?1 AND enabled=1 ORDER BY id"
                    ))
                    .map_err(db_error)?;
                let found = stmt
                    .query_map([account_id], |r| r.get::<_, i64>(0))
                    .map_err(db_error)?
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(db_error)?;
                for id in found {
                    ids.push(format!("{prefix}:{id}"));
                }
            }
            ids
        };

        for source_id in private_ids {
            if targets.len() >= limit {
                break;
            }
            if let Some(ref sf) = source_filter {
                if !sf.contains(&source_id) {
                    continue;
                }
            }
            let Some(cache) = live_cache.get(&source_id) else {
                continue;
            };
            for ch in &cache.channels {
                if targets.len() >= limit {
                    break;
                }
                if let Some(ref cf) = category_filter {
                    let matches = ch
                        .channel
                        .group_id
                        .as_deref()
                        .is_some_and(|g| cf.contains(g) || cf.contains(&format!("{source_id}::{g}")));
                    if !matches {
                        continue;
                    }
                }
                if !seen_keys.insert((source_id.clone(), ch.channel.id.clone())) {
                    continue;
                }
                if let Some(src) = ch.sources.first() {
                    targets.push(ProbeTarget {
                        source_id: source_id.clone(),
                        raw_channel_id: ch.channel.id.clone(),
                        url: src.url.clone(),
                        max_connections: 1,
                    });
                }
            }
        }
    }

    Ok((targets, "all".into()))
}

pub(crate) async fn run_targets_with_prober<F, Fut>(
    db: Arc<Mutex<Connection>>,
    jobs: Arc<Jobs>,
    account_id: i64,
    targets: Vec<ProbeTarget>,
    prober: Arc<F>,
) where
    F: Fn(ProbeTarget) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ProbeOutcome> + Send + 'static,
{
    let cancel = jobs.cancel_flag(account_id);
    let global_gate = Arc::new(Semaphore::new(6));
    let mut source_gates: HashMap<String, Arc<Semaphore>> = HashMap::new();
    for target in &targets {
        source_gates
            .entry(target.source_id.clone())
            .or_insert_with(|| Arc::new(Semaphore::new(target.max_connections.clamp(1, 3))));
    }

    let mut handles = Vec::with_capacity(targets.len());
    for target in targets {
        let global = global_gate.clone();
        let source_gate = source_gates
            .get(&target.source_id)
            .cloned()
            .unwrap_or_else(|| Arc::new(Semaphore::new(1)));
        let db = db.clone();
        let jobs = jobs.clone();
        let prober = prober.clone();
        let cancel = cancel.clone();
        handles.push(tokio::spawn(async move {
            if cancel.load(Ordering::SeqCst) {
                return;
            }
            let _global_permit = global.acquire_owned().await.ok();
            let _source_permit = source_gate.acquire_owned().await.ok();
            if cancel.load(Ordering::SeqCst) {
                return;
            }
            let source_id = target.source_id.clone();
            let raw_channel_id = target.raw_channel_id.clone();
            let outcome = prober(target).await;
            if cancel.load(Ordering::SeqCst) {
                return;
            }
            let now = util::now();
            if let Ok(guard) = db.lock() {
                let _ = record_outcome(&guard, &source_id, &raw_channel_id, &outcome, now);
            }
            jobs.record_step(account_id, &outcome);
        }));
    }

    for handle in handles {
        let _ = handle.await;
    }
    let final_state = if cancel.load(Ordering::SeqCst) {
        "cancelled"
    } else {
        "completed"
    };
    jobs.finish(account_id, final_state, util::now());
}

pub(crate) async fn start_check(
    app: App,
    account_id: i64,
    req: HealthCheckRequest,
) -> Result<HealthJobStatus, ApiError> {
    if let Some(limit) = req.limit {
        if limit == 0 || limit > 5000 {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "Limit must be between 1 and 5000".into(),
            ));
        }
    }
    let live_cache = app.live_cache.lock().await.clone();
    let (targets, effective_scope) = collect_targets(&app, &live_cache, account_id, &req)?;
    let now = util::now();
    let Some((initial, _cancel)) =
        app.live_health_jobs
            .try_start(account_id, targets.len(), now, Some(effective_scope))
    else {
        return Ok(app.live_health_jobs.status(account_id));
    };

    if targets.is_empty() {
        app.live_health_jobs.finish(account_id, "completed", now);
        return Ok(app.live_health_jobs.status(account_id));
    }

    let db = app.db.clone();
    let jobs = app.live_health_jobs.clone();
    let client = app.providers.client.clone();
    let prober = Arc::new(move |target: ProbeTarget| {
        let client = client.clone();
        async move { probe_url(&client, &target.url).await }
    });

    tokio::spawn(async move {
        run_targets_with_prober(db, jobs, account_id, targets, prober).await;
    });

    Ok(initial)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn classifies_http_status_and_ffprobe_metadata_and_never_marks_skipped_as_dead() {
        assert!(matches!(classify_http_status(200), ProbeOutcome::Alive { .. }));
        assert!(matches!(classify_http_status(429), ProbeOutcome::Skipped { .. }));
        assert!(matches!(classify_http_status(503), ProbeOutcome::Skipped { .. }));
        assert!(matches!(classify_http_status(509), ProbeOutcome::Skipped { .. }));
        assert!(matches!(classify_http_status(404), ProbeOutcome::Dead { .. }));
        assert!(matches!(classify_http_status(410), ProbeOutcome::Dead { .. }));

        let ffprobe_video = br#"{
            "streams": [
                {"codec_type": "video", "codec_name": "h264", "width": 1920, "height": 1080, "avg_frame_rate": "60000/1001"},
                {"codec_type": "audio", "codec_name": "aac"}
            ],
            "format": {"bit_rate": "4500000"}
        }"#;
        let parsed = parse_ffprobe_json(ffprobe_video).expect("parsed video");
        assert_eq!(
            parsed,
            ProbeOutcome::Alive {
                width: Some(1920),
                height: Some(1080),
                fps: Some(59.94),
                video_codec: Some("h264".into()),
                audio_codec: Some("aac".into()),
                bitrate_kbps: Some(4500),
            }
        );

        let ffprobe_radio = br#"{"streams": [{"codec_type": "audio", "codec_name": "mp3"}]}"#;
        assert!(matches!(
            parse_ffprobe_json(ffprobe_radio),
            Some(ProbeOutcome::Skipped { .. })
        ));
    }

    #[test]
    fn self_heals_dead_stream_and_preserves_metadata_on_skipped() {
        let db = Connection::open_in_memory().unwrap();
        init(&db).unwrap();

        let alive_4k = ProbeOutcome::Alive {
            width: Some(3840),
            height: Some(2160),
            fps: Some(60.0),
            video_codec: Some("hevc".into()),
            audio_codec: Some("eac3".into()),
            bitrate_kbps: Some(12000),
        };
        record_outcome(&db, "iptv:1", "ch-1", &alive_4k, 1000).unwrap();

        record_outcome(
            &db,
            "iptv:1",
            "ch-1",
            &ProbeOutcome::Dead {
                error_code: "http_404".into(),
            },
            2000,
        )
        .unwrap();
        let map = load_health_map(&db, &[("iptv:1".into(), "ch-1".into())]).unwrap();
        let rec = &map[&("iptv:1".into(), "ch-1".into())];
        assert_eq!(rec.status, "dead");
        assert_eq!(rec.last_alive_at, Some(1000));
        assert_eq!(health_sort_rank(Some(&rec.status)), 0);

        // Self-heal when it comes back alive
        record_outcome(&db, "iptv:1", "ch-1", &alive_4k, 3000).unwrap();
        let map = load_health_map(&db, &[("iptv:1".into(), "ch-1".into())]).unwrap();
        let rec = &map[&("iptv:1".into(), "ch-1".into())];
        assert_eq!(rec.status, "alive");
        assert_eq!(rec.last_alive_at, Some(3000));
        assert_eq!(rec.error_code, None);
        assert_eq!(rec.height, Some(2160));
        assert_eq!(health_sort_rank(Some(&rec.status)), 2);

        // Skipped on rate-limit never becomes dead and keeps probed height
        record_outcome(
            &db,
            "iptv:1",
            "ch-1",
            &ProbeOutcome::Skipped {
                error_code: "http_429".into(),
            },
            4000,
        )
        .unwrap();
        let map = load_health_map(&db, &[("iptv:1".into(), "ch-1".into())]).unwrap();
        let rec = &map[&("iptv:1".into(), "ch-1".into())];
        assert_eq!(rec.status, "skipped");
        assert_eq!(rec.height, Some(2160));
        assert_eq!(health_sort_rank(Some(&rec.status)), 1);
    }

    #[tokio::test]
    async fn respects_per_provider_max_connections_concurrency_cap() {
        let db = Connection::open_in_memory().unwrap();
        init(&db).unwrap();
        let db = Arc::new(Mutex::new(db));
        let jobs = Arc::new(Jobs::default());
        let targets: Vec<ProbeTarget> = (0..5)
            .map(|i| ProbeTarget {
                source_id: "iptv:1".into(),
                raw_channel_id: format!("ch-{i}"),
                url: format!("http://example.invalid/{i}"),
                max_connections: 1,
            })
            .collect();
        jobs.try_start(1, targets.len(), 100, Some("all".into()));

        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let active_c = active.clone();
        let peak_c = peak.clone();

        let prober = Arc::new(move |t: ProbeTarget| {
            let active = active_c.clone();
            let peak = peak_c.clone();
            async move {
                let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(current, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(10)).await;
                active.fetch_sub(1, Ordering::SeqCst);
                if t.raw_channel_id == "ch-4" {
                    ProbeOutcome::Skipped {
                        error_code: "http_429".into(),
                    }
                } else {
                    ProbeOutcome::Alive {
                        width: Some(1280),
                        height: Some(720),
                        fps: Some(30.0),
                        video_codec: Some("h264".into()),
                        audio_codec: Some("aac".into()),
                        bitrate_kbps: Some(2500),
                    }
                }
            }
        });

        run_targets_with_prober(db.clone(), jobs.clone(), 1, targets, prober).await;
        assert_eq!(peak.load(Ordering::SeqCst), 1);
        let status = jobs.status(1);
        assert_eq!(status.state, "completed");
        assert_eq!(status.checked, 5);
        assert_eq!(status.alive, 4);
        assert_eq!(status.dead, 0);
        assert_eq!(status.skipped, 1);
    }

    #[tokio::test]
    async fn cancelling_health_job_stops_remaining_probes() {
        let db = Connection::open_in_memory().unwrap();
        init(&db).unwrap();
        let db = Arc::new(Mutex::new(db));
        let jobs = Arc::new(Jobs::default());
        let targets: Vec<ProbeTarget> = (0..6)
            .map(|i| ProbeTarget {
                source_id: "iptv:1".into(),
                raw_channel_id: format!("ch-{i}"),
                url: format!("http://example.invalid/{i}"),
                max_connections: 1,
            })
            .collect();
        jobs.try_start(1, targets.len(), 100, Some("lineup".into()));
        let jobs_c = jobs.clone();
        let prober = Arc::new(move |_t: ProbeTarget| {
            let jobs = jobs_c.clone();
            async move {
                jobs.cancel(1);
                ProbeOutcome::Alive {
                    width: None,
                    height: None,
                    fps: None,
                    video_codec: None,
                    audio_codec: None,
                    bitrate_kbps: None,
                }
            }
        });
        run_targets_with_prober(db, jobs.clone(), 1, targets, prober).await;
        let status = jobs.status(1);
        assert_eq!(status.state, "cancelled");
        assert!(status.checked < 6);
    }
}
