//! Headless Fry Edge Miner daemon (`fem-daemon`) for native Linux (`x86_64`,
//! `aarch64`, `armv7`), multi-arch Docker, and multi-instance deployments.

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;

use fem_core::daemon::{
    build_router, init_daemon_app_with_instance, shutdown_daemon, spawn_partner_lifecycle_tasks,
    spawn_poc_loop, DaemonApp, DaemonConfig, DaemonInstanceOptions,
};
use fem_core::instance::{
    parse_network_from_env, set_active_instance, validate_instance_id, validate_unicast_mac,
    InstancePaths, InstancePorts,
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
         \t--instance <ID>           Multi-instance ID (env: FEM_INSTANCE_ID; omit for single-instance mode)\n\
         \t--bind <ADDR>             HTTP/WS listen address (env: FEM_BIND_ADDR, default: 127.0.0.1:9191)\n\
         \t--bind-ip <IP>            Source IP for outbound sockets & local bind (env: FEM_BIND_IP)\n\
         \t--bind-interface <IFACE>  Linux egress interface for SO_BINDTODEVICE (env: FEM_BIND_INTERFACE)\n\
         \t--mac <MAC>               Unicast MAC identity for this instance (env: FEM_MAC_ADDRESS)\n\
         \t--external-ip <IP>        External IP advertised in leases/sidecars (env: FEM_EXTERNAL_IP)\n\
         \t--hostname <NAME>         Synthetic hostname for this instance (env: FEM_HOSTNAME)\n\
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

fn parse_args() -> Result<Option<(DaemonConfig, DaemonInstanceOptions)>, String> {
    let mut explicit_bind = std::env::var("FEM_BIND_ADDR")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let mut explicit_config_dir = std::env::var("FEM_CONFIG_DIR")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let mut data_dir = std::env::var("FEM_DATA_DIR")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let mut ui_dir = DaemonConfig::default_ui_dir();
    let mut dry_run_poc = env_flag("FEM_DRY_RUN_POC");
    let mut autostart_partners = !env_flag("FEM_NO_AUTOSTART_PARTNERS");

    let mut instance_id = std::env::var("FEM_INSTANCE_ID")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(|raw| validate_instance_id(&raw))
        .transpose()?;
    let mut network = parse_network_from_env().map_err(|e| e.to_string())?;
    let mut hostname = std::env::var("FEM_HOSTNAME")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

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
            "--instance" => {
                let raw = args.next().ok_or("--instance requires an argument")?;
                instance_id = Some(validate_instance_id(&raw)?);
            }
            "--bind" => {
                explicit_bind = Some(args.next().ok_or("--bind requires an argument")?);
            }
            "--bind-ip" => {
                let raw = args.next().ok_or("--bind-ip requires an argument")?;
                let ip: IpAddr = raw
                    .parse()
                    .map_err(|e| format!("invalid --bind-ip '{raw}': {e}"))?;
                network.bind_ip = Some(ip);
            }
            "--bind-interface" => {
                network.bind_interface =
                    Some(args.next().ok_or("--bind-interface requires an argument")?);
            }
            "--mac" => {
                let raw = args.next().ok_or("--mac requires an argument")?;
                network.mac_address = Some(validate_unicast_mac(&raw)?);
            }
            "--external-ip" => {
                network.external_ip =
                    Some(args.next().ok_or("--external-ip requires an argument")?);
            }
            "--hostname" => {
                hostname = Some(args.next().ok_or("--hostname requires an argument")?);
            }
            "--config-dir" => {
                explicit_config_dir = Some(PathBuf::from(
                    args.next().ok_or("--config-dir requires an argument")?,
                ));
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
                if let Some(rest) = other.strip_prefix("--instance=") {
                    instance_id = Some(validate_instance_id(rest)?);
                } else {
                    return Err(format!("unknown argument: {other}"));
                }
            }
        }
    }

    let (config_dir, resolved_data_dir, bind_addr) = if let Some(ref id) = instance_id {
        let base = DaemonConfig::default_config_dir();
        let inst_paths = InstancePaths::for_instance(&base, id);
        let cfg_dir = explicit_config_dir.unwrap_or(inst_paths.config_dir);
        let d_dir = data_dir.or(Some(inst_paths.data_dir));
        let ports = InstancePorts::for_instance(Some(id));
        let bind = explicit_bind.unwrap_or_else(|| {
            let host = network
                .bind_ip
                .map(|ip| ip.to_string())
                .unwrap_or_else(|| "127.0.0.1".to_string());
            format!("{host}:{}", ports.daemon_http_port)
        });
        (cfg_dir, d_dir, bind)
    } else {
        // 100% single-instance backwards-compatible defaults.
        let cfg_dir = explicit_config_dir.unwrap_or_else(DaemonConfig::default_config_dir);
        let bind = explicit_bind.unwrap_or_else(|| "127.0.0.1:9191".to_string());
        (cfg_dir, data_dir, bind)
    };

    Ok(Some((
        DaemonConfig {
            bind_addr,
            config_dir,
            data_dir: resolved_data_dir,
            ui_dir,
            dry_run_poc,
            autostart_partners,
        },
        DaemonInstanceOptions {
            instance_id,
            network,
            hostname,
        },
    )))
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let env_filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(env_filter).init();

    let (cfg, inst_opts) = match parse_args() {
        Ok(Some(pair)) => pair,
        Ok(None) => return Ok(()),
        Err(e) => {
            eprintln!("fem-daemon: {e}");
            std::process::exit(2);
        }
    };

    let app = init_daemon_app_with_instance(&cfg, Some(&inst_opts))?;
    // Publish active instance globally for sidecar env injection & heartbeats.
    set_active_instance(app.instance.clone());

    let poc_handle = spawn_poc_loop(app.clone());
    let lifecycle_handle = spawn_partner_lifecycle_tasks(app.clone());

    let addr: SocketAddr = cfg.bind_addr.parse()?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let router = build_router(app.clone());

    info!(
        version = env!("CARGO_PKG_VERSION"),
        os = std::env::consts::OS,
        arch = std::env::consts::ARCH,
        instance_id = ?inst_opts.instance_id,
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
