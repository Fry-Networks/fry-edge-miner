//! R12 RED->GREEN integration tests for Linux cross-platform & headless daemon support:
//! - POSIX storage path validation (keeping Windows inline tests byte-identical)
//! - Unix non-crashing hardening / MSI-probe / firewall / VC-redist / orphan-sweep no-ops
//! - OS/arch partner binary capability matrix + graceful Windows-only partner gating
//! - Unix `ManagedProcess` process-group (`setpgid`) + graceful `SIGTERM` -> `SIGKILL` stop
//! - Live `fem-daemon` HTTP `/health`, `/api/*`, UI static asset serving, traversal rejection & config load

#[cfg(unix)]
use std::path::{Path, PathBuf};
#[cfg(feature = "daemon")]
use std::sync::atomic::{AtomicUsize, Ordering};
#[cfg(feature = "daemon")]
use std::sync::Arc;
#[cfg(any(unix, feature = "daemon"))]
use std::time::Duration;

#[cfg(feature = "daemon")]
use fem_core::daemon::{
    build_router, init_daemon_app, is_safe_relative_asset_path, shutdown_daemon, spawn_poc_loop,
    DaemonConfig,
};
#[cfg(unix)]
use fem_core::elevation_gate::ElevationTrigger;
#[cfg(unix)]
use fem_core::integrations::aem::AemIntegration;
#[cfg(unix)]
use fem_core::integrations::firewall::{ensure_program_rules, verify_program_rules, RuleVerdict};
#[cfg(unix)]
use fem_core::integrations::platform_matrix::{
    capability_matrix, partner_capability, PartnerSupport, TargetArch, TargetOs,
};
#[cfg(unix)]
use fem_core::integrations::space_acres::SpaceAcresIntegration;
#[cfg(unix)]
use fem_core::integrations::titan::vc_redist_missing;
#[cfg(unix)]
use fem_core::integrations::{Integration, IntegrationRegistry};
#[cfg(unix)]
use fem_core::security_setup::{check_hardening, HardeningDecision};
#[cfg(unix)]
use fem_core::storage_location::{
    storage_root_for, validate_pure_for_platform, validate_pure_posix, StorageDirError,
};
#[cfg(unix)]
use fem_core::supervisor::process::ManagedProcess;
#[cfg(unix)]
use fem_core::updater_auto::{kill_startup_orphans, probe_msi_ownership, MsiProbe};

#[cfg(unix)]
#[test]
fn r12_unix_hardening_firewall_msi_and_vcredist_are_safe_noops() {
    let (inb, outb) = verify_program_rules("FEM-FryNode", "/usr/local/bin/frynode");
    assert_eq!(
        (inb, outb),
        (RuleVerdict::Admitted, RuleVerdict::Admitted),
        "Unix has no Windows Firewall rules — verify_program_rules must not shell out to PowerShell/netsh"
    );

    let (decision, _recipe) = check_hardening(
        Path::new("/usr/local/bin/frynode"),
        None,
        None,
        env!("CARGO_PKG_VERSION"),
    );
    assert_eq!(
        decision,
        HardeningDecision::Skip,
        "Unix must skip Windows Firewall hardening instead of failing with Unreadable -> Run"
    );

    ensure_program_rules(
        "FEM-FryNode",
        Path::new("/usr/local/bin/frynode"),
        "fryvpn",
        ElevationTrigger::Automatic,
    )
    .expect("Unix ensure_program_rules must succeed cleanly as a no-op");

    assert!(
        matches!(probe_msi_ownership(), MsiProbe::NotFound),
        "Unix has no Windows MSI registry — probe_msi_ownership must return NotFound, not Inconclusive"
    );

    assert!(
        !vc_redist_missing(),
        "Unix does not require Windows VC++ redistributable DLLs"
    );

    // Must complete cleanly without invoking PowerShell or taskkill.
    kill_startup_orphans();
}

#[cfg(unix)]
#[test]
fn r12_unix_posix_storage_path_validation_and_root_resolution() {
    let install = Path::new("/opt/fry-edge-miner");

    assert_eq!(
        validate_pure_for_platform("/var/lib/fry-edge-miner", install),
        Ok(())
    );
    assert_eq!(
        validate_pure_posix("/opt/fry-edge-miner-data", install),
        Ok(()),
        "sibling prefix directory must not be treated as inside install dir"
    );

    assert_eq!(
        validate_pure_for_platform("", install),
        Err(StorageDirError::NotAbsolute)
    );
    assert_eq!(
        validate_pure_for_platform("relative/path", install),
        Err(StorageDirError::NotAbsolute)
    );
    assert_eq!(
        validate_pure_for_platform("//nas/share/fem", install),
        Err(StorageDirError::NetworkPath)
    );
    assert_eq!(
        validate_pure_for_platform(r"\\nas\share\fem", install),
        Err(StorageDirError::NetworkPath)
    );
    assert!(matches!(
        validate_pure_for_platform("/opt/fry-edge-miner/data", install),
        Err(StorageDirError::InsideInstallDir(_))
    ));
    assert!(matches!(
        validate_pure_for_platform("/opt/fry-edge-miner", install),
        Err(StorageDirError::InsideInstallDir(_))
    ));

    assert_eq!(
        storage_root_for("/"),
        PathBuf::from("/FryEdgeMiner/partners"),
        "storage_root_for(\"/\") must stay absolute, not collapse to relative FryEdgeMiner/partners"
    );
    assert_eq!(
        storage_root_for("/var/lib/fry-edge-miner"),
        PathBuf::from("/var/lib/fry-edge-miner/FryEdgeMiner/partners")
    );
    assert_eq!(
        storage_root_for("/var/lib/fry-edge-miner/FryEdgeMiner/partners"),
        PathBuf::from("/var/lib/fry-edge-miner/FryEdgeMiner/partners"),
        "storage_root_for must remain idempotent for POSIX paths"
    );
}

#[cfg(unix)]
#[test]
fn r12_os_arch_partner_capability_matrix_and_windows_only_gating() {
    // fryvpn supported across Windows x86_64 + Linux x86_64 / aarch64 / armv7
    for (os, arch, expected_bin) in [
        (TargetOs::Windows, TargetArch::X86_64, "frynode.exe"),
        (TargetOs::Linux, TargetArch::X86_64, "frynode"),
        (TargetOs::Linux, TargetArch::Aarch64, "frynode"),
        (TargetOs::Linux, TargetArch::Armv7, "frynode"),
    ] {
        match partner_capability("fryvpn", os, arch) {
            PartnerSupport::NativeBinary { binary_name, .. } => {
                assert_eq!(binary_name, expected_bin);
            }
            other => panic!("fryvpn must be NativeBinary on {os:?}/{arch:?}, got {other:?}"),
        }
    }

    // Olostep (`aem`), SpaceAcres, and Windows-only installers (mysterium, titan, storj, iagon)
    // are honestly gated on Linux/ARM so available_count() never docks Linux miners.
    for arch in [TargetArch::X86_64, TargetArch::Aarch64, TargetArch::Armv7] {
        for win_only in ["aem", "space_acres", "mysterium", "titan", "storj", "iagon"] {
            assert!(
                !partner_capability(win_only, TargetOs::Linux, arch).is_supported(),
                "{win_only} must be gated Unsupported on Linux/{arch:?}"
            );
        }
    }
    assert!(partner_capability("aem", TargetOs::Windows, TargetArch::X86_64).is_supported());
    assert!(partner_capability("mysterium", TargetOs::Windows, TargetArch::X86_64).is_supported());

    // Linux 64-bit supports fryvpn + Docker partners (diiisco, pawns, sentinel)
    for arch in [TargetArch::X86_64, TargetArch::Aarch64] {
        for ok_id in ["fryvpn", "diiisco", "pawns", "sentinel"] {
            assert!(
                partner_capability(ok_id, TargetOs::Linux, arch).is_supported(),
                "{ok_id} must be supported on Linux/{arch:?}"
            );
        }
    }

    // 32-bit armv7 cleanly gates 64-bit-only Docker partners (diiisco, sentinel) while keeping fryvpn & pawns
    assert!(!partner_capability("diiisco", TargetOs::Linux, TargetArch::Armv7).is_supported());
    assert!(!partner_capability("sentinel", TargetOs::Linux, TargetArch::Armv7).is_supported());
    assert!(partner_capability("pawns", TargetOs::Linux, TargetArch::Armv7).is_supported());
    assert!(partner_capability("fryvpn", TargetOs::Linux, TargetArch::Armv7).is_supported());

    // Matrix lists all 10 partners
    let rows = capability_matrix(TargetOs::Linux, TargetArch::Aarch64);
    assert_eq!(rows.len(), 10);

    // Live check_requirements() on Linux cleanly excludes Windows-only partners from available_count()
    let aem = AemIntegration::default();
    assert!(
        aem.check_requirements().is_err(),
        "Olostep (aem) must return a clear Err on Linux"
    );
    let sa = SpaceAcresIntegration::default();
    assert!(
        sa.check_requirements().is_err(),
        "SpaceAcres must return a clear Err on Linux"
    );

    let mut reg = IntegrationRegistry::new();
    reg.register(std::sync::Arc::new(aem));
    reg.register(std::sync::Arc::new(sa));
    assert_eq!(reg.total_count(), 2);
    assert_eq!(
        reg.available_count(),
        0,
        "Windows-only partners must be excluded from Linux available_count denominator"
    );
}

#[cfg(unix)]
#[test]
fn r12_unix_managed_process_uses_setpgid_and_graceful_sigterm_stop() {
    let dir = tempfile::tempdir().expect("tempdir");
    // Spawn a shell process that traps SIGTERM and exits cleanly with code 0.
    let mut proc = ManagedProcess::spawn_full(
        "sigterm-test",
        "/bin/sh",
        &[
            "-c",
            "trap 'echo CAUGHT_SIGTERM; exit 0' TERM; echo READY; sleep 30 & wait $!",
        ],
        dir.path(),
        Some(dir.path()),
        &[],
    )
    .expect("spawn managed unix child");

    assert!(proc.is_running());
    std::thread::sleep(Duration::from_millis(150));

    let started = std::time::Instant::now();
    proc.stop(Duration::from_secs(3)).expect("graceful stop");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "SIGTERM handler should exit promptly well before SIGKILL escalation"
    );
    assert!(!proc.is_running());

    let stdout = std::fs::read_to_string(dir.path().join("sigterm-test_stdout.log"))
        .expect("stdout log exists");
    assert!(
        stdout.contains("CAUGHT_SIGTERM"),
        "child should receive SIGTERM gracefully; stdout was: {stdout:?}"
    );
}

#[cfg(feature = "daemon")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r12_fem_daemon_http_health_ui_serving_capabilities_and_config_load() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let config_dir = tmp.path().join("config");
    let data_dir = tmp.path().join("data");
    let ui_dir = tmp.path().join("ui");
    std::fs::create_dir_all(ui_dir.join("assets")).expect("create ui dir");
    std::fs::write(
        ui_dir.join("index.html"),
        "<!doctype html><html><head><title>Fry Edge Miner</title></head><body><div id=\"root\"></div></body></html>",
    )
    .expect("write index.html");
    std::fs::write(ui_dir.join("assets/app.js"), "console.log('fem-ui');").expect("write js");

    // Pre-seed a config with sensitive fields & ghost legacy key to prove scrubbing (C2) & ghost filtering (H3).
    std::fs::create_dir_all(&config_dir).expect("create config dir");
    std::fs::write(
        config_dir.join("fem_config.json"),
        r#"{
            "miner_key": "FEM-QA-DRYRUN-001",
            "install_id": "inst-secret-999999",
            "wallet_address": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAY5HFKQ",
            "device_token": "super-secret-device-token-must-never-leak",
            "linked_legacy_keys": ["FRY-LEGACY-SECRET-777"],
            "integrations_enabled": {"presearch": true, "fryvpn": false},
            "api_base_url": "https://hardwareapi.frynetworks.com"
        }"#,
    )
    .expect("seed config");

    let cfg = DaemonConfig {
        bind_addr: "127.0.0.1:0".to_string(),
        config_dir,
        data_dir: Some(data_dir),
        ui_dir,
        dry_run_poc: true,
        autostart_partners: false,
    };

    let app = init_daemon_app(&cfg).expect("init_daemon_app");
    let router = build_router(app);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral port");
    let addr = listener.local_addr().expect("local_addr");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    // 1. GET /health
    let health_resp = client.get(format!("{base}/health")).send().await.unwrap();
    assert_eq!(health_resp.status(), 200);
    let health: serde_json::Value = health_resp.json().await.unwrap();
    assert_eq!(health["status"], "ok");
    assert_eq!(health["service"], "fem-daemon");
    assert_eq!(health["os"], std::env::consts::OS);
    assert_eq!(health["arch"], std::env::consts::ARCH);
    assert_eq!(health["dry_run_poc"], true);
    assert_eq!(health["miner_key_present"], true);
    assert_eq!(health["ui_available"], true);
    assert_eq!(health["integrations_total"], 10);

    // 2. GET / serves UI HTML
    let ui_resp = client.get(format!("{base}/")).send().await.unwrap();
    assert_eq!(ui_resp.status(), 200);
    let ct = ui_resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(ct.contains("text/html"), "unexpected content-type: {ct}");
    let html = ui_resp.text().await.unwrap();
    assert!(html.contains("Fry Edge Miner"));

    // 3. GET /assets/app.js serves JS
    let js_resp = client
        .get(format!("{base}/assets/app.js"))
        .send()
        .await
        .unwrap();
    assert_eq!(js_resp.status(), 200);
    assert!(js_resp.text().await.unwrap().contains("fem-ui"));

    // 4. Path traversal guard rejects ..
    assert!(!is_safe_relative_asset_path("../etc/passwd"));
    assert!(!is_safe_relative_asset_path("/etc/passwd"));
    let trav_resp = client
        .get(format!("{base}/..%2Fetc%2Fpasswd"))
        .send()
        .await
        .unwrap();
    assert_ne!(trav_resp.status(), 200, "path traversal must never succeed");

    // 5. GET /api/config scrubs sensitive fields (NEVER leaks raw miner_key, device_token, install_id, or linked_legacy_keys)
    let cfg_resp = client
        .get(format!("{base}/api/config"))
        .send()
        .await
        .unwrap();
    assert_eq!(cfg_resp.status(), 200);
    let cfg_text = cfg_resp.text().await.unwrap();
    assert!(
        !cfg_text.contains("FEM-QA-DRYRUN-001"),
        "raw miner_key must NEVER be exposed by unauthenticated /api/config: {cfg_text}"
    );
    assert!(
        !cfg_text.contains("super-secret-device-token"),
        "device_token must never be exposed by /api/config"
    );
    assert!(
        !cfg_text.contains("inst-secret-999999"),
        "raw install_id must never be exposed by /api/config"
    );
    assert!(
        !cfg_text.contains("FRY-LEGACY-SECRET-777"),
        "raw linked_legacy_keys must never be exposed by /api/config"
    );
    let cfg_json: serde_json::Value = serde_json::from_str(&cfg_text).unwrap();
    assert_eq!(cfg_json["miner_key_present"], true);
    assert_eq!(cfg_json["miner_key_masked"], "FEM-…-001");
    assert_eq!(cfg_json["install_id_present"], true);
    assert_eq!(cfg_json["linked_legacy_keys_count"], 1);

    // 6. GET /api/capabilities returns all 10 partners
    let caps_resp = client
        .get(format!("{base}/api/capabilities"))
        .send()
        .await
        .unwrap();
    assert_eq!(caps_resp.status(), 200);
    let caps: serde_json::Value = caps_resp.json().await.unwrap();
    assert_eq!(caps["partners"].as_array().unwrap().len(), 10);

    // 7. POST /api/integrations/aem/toggle on Linux cleanly rejects Windows-only partner (HTTP 400)
    #[cfg(unix)]
    {
        let toggle_resp = client
            .post(format!("{base}/api/integrations/aem/toggle"))
            .json(&serde_json::json!({ "enabled": true }))
            .send()
            .await
            .unwrap();
        assert_eq!(toggle_resp.status(), 400);
        let body: serde_json::Value = toggle_resp.json().await.unwrap();
        assert!(body["error"]
            .as_str()
            .unwrap_or("")
            .contains("Windows-only"));
    }

    // 8. GET /api/poc/slots returns 144 UTC slots AND rejects date path-traversal attempts (C1)
    let slots_resp = client
        .get(format!("{base}/api/poc/slots"))
        .send()
        .await
        .unwrap();
    assert_eq!(slots_resp.status(), 200);
    let slots: serde_json::Value = slots_resp.json().await.unwrap();
    assert_eq!(slots.as_array().unwrap().len(), 144);

    for bad_date in [
        "/etc/passwd",
        "../../../etc/hosts",
        "2026-13-45",
        "2026-12-15/../../x",
    ] {
        let resp = client
            .get(format!("{base}/api/poc/slots"))
            .query(&[("date", bad_date)])
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            400,
            "malformed/traversal date {bad_date:?} MUST return 400 Bad Request"
        );
    }

    server.abort();
}

#[cfg(feature = "daemon")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r12_dry_run_poc_sends_zero_http_puts_to_backend() {
    let put_hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = put_hits.clone();
    let mock_router = axum::Router::new().fallback(move || {
        let hits = hits_clone.clone();
        async move {
            hits.fetch_add(1, Ordering::SeqCst);
            (axum::http::StatusCode::OK, r#"{"ok":true}"#)
        }
    });
    let mock_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock backend");
    let mock_addr = mock_listener.local_addr().unwrap();
    let mock_srv = tokio::spawn(async move {
        let _ = axum::serve(mock_listener, mock_router).await;
    });

    let tmp = tempfile::tempdir().expect("tempdir");
    let config_dir = tmp.path().join("config");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(
        config_dir.join("fem_config.json"),
        format!(r#"{{"miner_key":"FEM-DRYRUN-MOCK-KEY","api_base_url":"http://{mock_addr}"}}"#),
    )
    .unwrap();

    let cfg = DaemonConfig {
        bind_addr: "127.0.0.1:0".to_string(),
        config_dir,
        data_dir: Some(tmp.path().join("data")),
        ui_dir: tmp.path().join("ui"),
        dry_run_poc: true,
        autostart_partners: false,
    };

    let app = init_daemon_app(&cfg).expect("init_daemon_app");
    let poc_handle = spawn_poc_loop(app.clone());

    // Wait for first dry-run PoC tick to complete.
    let mut ticked = false;
    for _ in 0..40 {
        if app
            .state
            .reporting_status
            .read()
            .unwrap()
            .last_tick_at
            .is_some()
        {
            ticked = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(ticked, "dry-run PoC loop must evaluate its first tick");
    assert_eq!(
        put_hits.load(Ordering::SeqCst),
        0,
        "FEM_DRY_RUN_POC=1 MUST send 0 HTTP requests to backend"
    );

    shutdown_daemon(&app).await;
    poc_handle.abort();
    mock_srv.abort();
}
