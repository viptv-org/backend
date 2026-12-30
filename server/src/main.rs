use std::{path::PathBuf, time::Duration};
use viptv_server::{router_with_viewers, App};
fn install_tracing(log_layer: Option<service_telemetry::logs::LogLayer>) {
    use tracing_subscriber::{filter::filter_fn, layer::SubscriberExt, util::SubscriberInitExt, Layer};
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        tracing_subscriber::EnvFilter::new("viptv_server=info,service_telemetry=warn")
    });
    let fmt = tracing_subscriber::fmt::layer()
        .with_ansi(false)
        .with_filter(filter_fn(viptv_server::stdout_event_enabled));
    match log_layer {
        Some(logs) => tracing_subscriber::registry()
            .with(filter)
            .with(fmt)
            .with(logs)
            .init(),
        None => tracing_subscriber::registry()
            .with(filter)
            .with(fmt)
            .init(),
    }
}
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let database = std::env::var("VIPTV_DATABASE").unwrap_or_else(|_| "data/viptv.sqlite".into());
    if std::env::args().nth(1).as_deref() == Some("devices") {
        print!("{}", viptv_server::auth::devices_report_read_only(std::path::Path::new(&database))?);
        return Ok(());
    }
    if let Some(parent) = std::path::Path::new(&database).parent() {
        if !parent.as_os_str().is_empty() {
            tokio::fs::create_dir_all(parent).await?;
        }
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(25))
        .connect_timeout(Duration::from_secs(8))
        .user_agent("VIPTV/0.1")
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 5
                || viptv_server::util::validate_url(attempt.url().as_str()).is_err()
            {
                attempt.stop()
            } else {
                attempt.follow()
            }
        }))
        .build()?;
    let db = rusqlite::Connection::open(&database)?;
    #[cfg(unix)]
    if database != ":memory:" {
        use std::os::unix::fs::PermissionsExt;
        tokio::fs::set_permissions(&database, std::fs::Permissions::from_mode(0o600)).await?;
    }
    let app = App::new(db, client)?;
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    if args
        .first()
        .is_some_and(|argument| argument == "create-admin")
    {
        if args.len() != 3 {
            return Err(
                "usage: viptv-server create-admin USERNAME DISPLAY_NAME (password on stdin)".into(),
            );
        }
        use std::io::Read;
        let mut password = String::new();
        std::io::stdin().read_to_string(&mut password)?;
        let password = password.trim_end_matches(['\r', '\n']);
        let recovery = {
            let mut database = app.db.lock().map_err(|_| "Database lock failed")?;
            viptv_server::auth::create_owner_offline(&mut database, &args[1], &args[2], password)
                .map_err(|error| format!("admin creation failed: {}", error.1))?
        };
        println!("Owner created. Store this one-time recovery code securely: {recovery}");
        return Ok(());
    }
    if !args.is_empty() {
        return Err("unknown command".into());
    }
    let tv_dashboard = std::env::var_os("VIPTV_TV_DIST")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    if let Some(path) = &tv_dashboard {
        if let Err(problem) = viptv_server::validate_tv_dist(path) {
            return Err(
                format!("VIPTV_TV_DIST is not a complete viewing bundle: {problem}").into(),
            );
        }
    }
    let bind = std::env::var("VIPTV_BIND").unwrap_or_else(|_| "0.0.0.0:8080".into());
    let listener = bind_high_backlog_listener(&bind).await?;
    let budget_path = std::path::Path::new(&database)
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."))
        .join("observability-budget.json");
    let initialized = service_telemetry::Telemetry::initialize(
        service_telemetry::Service::Api,
        std::env::current_dir()?.join(budget_path),
    )
    .await;
    let (telemetry, observability_warning) = match initialized {
        Ok(telemetry) => (telemetry, None),
        Err(reason) => (service_telemetry::Telemetry::default(), Some(reason)),
    };
    install_tracing(telemetry.log_layer());
    if let Some(reason) = observability_warning {
        tracing::warn!(?reason, "Optional observability disabled");
    }
    tracing::info!(
        observability_enabled = telemetry.enabled(),
        "Optional observability configured"
    );
    tracing::info!("VIPTV server listening");
    viptv_server::start_anime_show_migration(app.clone());
    viptv_server::start_card_art_backfill(app.clone());
    let router =
        router_with_viewers(app, tv_dashboard).layer(axum::middleware::from_fn_with_state(
            telemetry.clone(),
            service_telemetry::middleware::observe,
        ));
    let result = axum::serve(listener, router)
        .with_graceful_shutdown(async {
            #[cfg(unix)]
            {
                let mut term =
                    tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                        .expect("signal handler");
                tokio::select! {_=tokio::signal::ctrl_c()=>{},_=term.recv()=>{}}
            }
            #[cfg(not(unix))]
            {
                let _ = tokio::signal::ctrl_c().await;
            }
        })
        .await;
    telemetry.shutdown().await;
    result?;
    Ok(())
}

/// Bind a TCP listener with a 4,096-connection listen backlog (vs Tokio/std default 128)
/// so bursts of 1,000+ simultaneous connections do not overflow the kernel SYN queue.
async fn bind_high_backlog_listener(
    bind: &str,
) -> std::io::Result<tokio::net::TcpListener> {
    let mut last_err = None;
    for addr in tokio::net::lookup_host(bind).await? {
        let socket = match addr {
            std::net::SocketAddr::V4(_) => tokio::net::TcpSocket::new_v4(),
            std::net::SocketAddr::V6(_) => tokio::net::TcpSocket::new_v6(),
        };
        match socket.and_then(|s| {
            let _ = s.set_reuseaddr(true);
            s.bind(addr)?;
            s.listen(4096)
        }) {
            Ok(listener) => return Ok(listener),
            Err(e) => last_err = Some(e),
        }
    }
    match last_err {
        Some(e) => Err(e),
        None => tokio::net::TcpListener::bind(bind).await,
    }
}
