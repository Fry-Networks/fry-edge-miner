//! Headless Fry Edge Miner daemon (`fem-daemon`) for native Linux (`x86_64`,
//! `aarch64`, `armv7`) and multi-arch Docker deployments.

use std::net::SocketAddr;
use std::path::PathBuf;

use fem_core::daemon::{
    build_router, init_daemon_app, shutdown_daemon, spawn_partner_lifecycle_tasks, spawn_poc_loop,
    DaemonApp, DaemonConfig,
};
use tracing::info;

fn print_help() {
    println!(
        "fem-daemon {} — Headless Fry Edge Miner ({}/{})\n\
         \n\
         USAGE:\n\
         \tfem-daemon [OPTIONS]\n\
         \n\
         OPTIONS:\n\
         \t--bind <ADDR>             HTTP/WS listen address (env: FEM_BIND_ADDR, default: 127.0.0.1:9191)\n\
         \t--config-dir <PATH>       Config & UTC PoC cache directory (env: FEM_CONFIG_DIR)\n\
         \t--data-dir <PATH>         Partner storage directory (env: FEM_DATA_DIR)\n\
         \t--ui-dir <PATH>           Built Vite UI assets directory (env: FEM_UI_DIR)\n\
         \t--dry-run-poc             Evaluate PoC locally without sending live PUTs (env: FEM_DRY_RUN_POC=1)\n\
         \t--no-autostart-partners   Skip auto-starting saved partners on boot (env: FEM_NO_AUTOSTART_PARTNERS=1)\n\
         \t-V, --version             Print version and exit\n\
         \t-h, --help                Print help and exit",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH
    );
}

fn env_flag(name: &str) -> bool {
    std::env::var(name)
        .ok()
        .map(|v| {
            let t = v.trim().to_ascii_lowercase();
            matches!(t.as_str(), "1" | "true" | "yes")
        })
        .unwrap_or(false)
}

fn parse_args() -> Result<Option<DaemonConfig>, String> {
    // C2: Default to loopback on native hosts; Docker sets FEM_BIND_ADDR=0.0.0.0:9191.
    let mut bind_addr = std::env::var("FEM_BIND_ADDR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "127.0.0.1:9191".to_string());
    let mut config_dir = DaemonConfig::default_config_dir();
    let mut data_dir = std::env::var("FEM_DATA_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from);
    let mut ui_dir = DaemonConfig::default_ui_dir();
    let mut dry_run_poc = env_flag("FEM_DRY_RUN_POC");
    let mut autostart_partners = !env_flag("FEM_NO_AUTOSTART_PARTNERS");

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print_help();
                return Ok(None);
            }
            "-V" | "--version" => {
                println!(
                    "fem-daemon {} ({}/{})",
                    env!("CARGO_PKG_VERSION"),
                    std::env::consts::OS,
                    std::env::consts::ARCH
                );
                return Ok(None);
            }
            "--bind" => {
                bind_addr = args.next().ok_or("--bind requires an argument")?;
            }
            "--config-dir" => {
                config_dir = PathBuf::from(args.next().ok_or("--config-dir requires an argument")?);
            }
            "--data-dir" => {
                data_dir = Some(PathBuf::from(
                    args.next().ok_or("--data-dir requires an argument")?,
                ));
            }
            "--ui-dir" => {
                ui_dir = PathBuf::from(args.next().ok_or("--ui-dir requires an argument")?);
            }
            "--dry-run-poc" => {
                dry_run_poc = true;
            }
            "--no-autostart-partners" => {
                autostart_partners = false;
            }
            other => {
                return Err(format!("unknown argument: {other}"));
            }
        }
    }

    Ok(Some(DaemonConfig {
        bind_addr,
        config_dir,
        data_dir,
        ui_dir,
        dry_run_poc,
        autostart_partners,
    }))
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let env_filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(env_filter).init();

    let cfg = match parse_args() {
        Ok(Some(c)) => c,
        Ok(None) => return Ok(()),
        Err(e) => {
            eprintln!("fem-daemon: {e}");
            std::process::exit(2);
        }
    };

    let app = init_daemon_app(&cfg)?;
    let poc_handle = spawn_poc_loop(app.clone());
    let lifecycle_handle = spawn_partner_lifecycle_tasks(app.clone());

    let addr: SocketAddr = cfg.bind_addr.parse()?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let router = build_router(app.clone());

    info!(
        version = env!("CARGO_PKG_VERSION"),
        os = std::env::consts::OS,
        arch = std::env::consts::ARCH,
        bind = %addr,
        config_dir = %cfg.config_dir.display(),
        ui_dir = %cfg.ui_dir.display(),
        dry_run_poc = cfg.dry_run_poc,
        autostart_partners = cfg.autostart_partners,
        "fem-daemon listening"
    );

    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown_signal(app.clone()))
        .await?;

    poc_handle.abort();
    if let Some(h) = lifecycle_handle {
        h.abort();
    }
    shutdown_daemon(&app).await;
    info!("fem-daemon shutdown complete");
    Ok(())
}

async fn shutdown_signal(app: DaemonApp) {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    // H1: Signal active WebSocket connections & background loops immediately.
    app.trigger_shutdown();
}
