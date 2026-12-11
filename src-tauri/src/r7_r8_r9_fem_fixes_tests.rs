//! RED -> GREEN verification tests for R7 (zero-ALGO off-chain mining),
//! R8 (proactive multi-PC lease + token auto-renewal + 0600 atomic storage),
//! R9 (Windows Firewall canonicalization, auto-clear, and monotonic hardening epoch),
//! and R10 (Olostep 0-byte download rejection + retry).

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use crate::api::client::ApiClient;
use crate::commands::device::{
    attempt_token_recovery, compute_renewal_jitter, next_lease_renewal_delay,
    renew_or_acquire_lease_with_recovery, LeaseRenewalOutcome,
};
use crate::commands::hardening::{
    advance_hardening_epoch, current_hardening_epoch, get_hardening_status_with_probe,
};
use crate::config::store::ConfigStore;
use crate::integrations::firewall::{
    combine_program_rule_verdicts, netsh_rule_verdicts, normalize_program,
    rule_listing_by_program_script, RuleVerdict,
};
#[cfg(unix)]
use crate::integrations::fryvpn::{funding_notice, set_offchain_no_algo_mode, FryVpnIntegration};
use crate::integrations::fryvpn::{
    is_rule_parked, park_rule_if_epoch_unchanged, production_offchain_no_algo_default_from,
};
use crate::integrations::HealthStatus;
#[cfg(unix)]
use crate::integrations::{Integration, IntegrationRegistry};

#[cfg(unix)]
const R7_CHILD_VAR: &str = "FEM_R7_OFFCHAIN_CHILD";
#[cfg(unix)]
const R7_CHILD_DONE: &str = "FEM-R7-OFFCHAIN-DONE";

#[test]
fn r7_production_default_enables_offchain_no_algo_mode_unless_legacy_override() {
    assert!(production_offchain_no_algo_default_from(None));
    assert!(production_offchain_no_algo_default_from(Some("")));
    assert!(production_offchain_no_algo_default_from(Some("0")));
    assert!(production_offchain_no_algo_default_from(Some("false")));
    assert!(!production_offchain_no_algo_default_from(Some("1")));
    assert!(!production_offchain_no_algo_default_from(Some("true")));
    assert!(!production_offchain_no_algo_default_from(Some("TRUE")));

    let main_src = include_str!("main.rs");
    assert!(
        main_src.contains("production_offchain_no_algo_default()"),
        "main.rs must compute production_offchain_no_algo_default()"
    );
    assert!(
        main_src.contains("set_offchain_no_algo_mode("),
        "main.rs must enable off-chain no-ALGO mode on production startup"
    );
}

#[cfg(unix)]
#[test]
fn r7_offchain_mode_mines_with_zero_algo_zero_algod_reads_and_unregistered_frynode_healthy() {
    let out = std::process::Command::new(std::env::current_exe().expect("current test exe"))
        .args([
            "r7_r8_r9_fem_fixes_tests::r7_offchain_child",
            "--exact",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(R7_CHILD_VAR, "1")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("no_proxy", "127.0.0.1,localhost")
        .output()
        .expect("spawn r7 child test");

    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.status.success() && text.contains(R7_CHILD_DONE),
        "r7 off-chain child scenario failed:\n{text}"
    );
}

#[cfg(unix)]
#[test]
#[ignore = "child entry point for r7_offchain_mode_mines_with_zero_algo_zero_algod_reads_and_unregistered_frynode_healthy"]
fn r7_offchain_child() {
    use std::os::unix::fs::PermissionsExt;

    if std::env::var(R7_CHILD_VAR).is_err() {
        return;
    }

    let tmp = tempfile::tempdir().expect("tempdir");
    std::env::set_var("XDG_DATA_HOME", tmp.path().join("data"));
    let storage = tmp.path().join("storage");
    std::fs::create_dir_all(&storage).unwrap();
    let _ = crate::integrations::download::init_storage_root(Some(&storage.to_string_lossy()));

    // Decoy algod + hardwareapi that counts every algod read.
    let algod_hits = Arc::new(AtomicUsize::new(0));
    let algod_hits_srv = algod_hits.clone();
    let algod_stop = Arc::new(AtomicBool::new(false));
    let algod_stop_srv = algod_stop.clone();
    let algod_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let algod_port = algod_listener.local_addr().unwrap().port();
    let algod_thread = std::thread::spawn(move || {
        for conn in algod_listener.incoming() {
            if algod_stop_srv.load(Ordering::SeqCst) {
                break;
            }
            let Ok(mut stream) = conn else { continue };
            let mut buf = [0u8; 2048];
            let Ok(n) = stream.read(&mut buf) else {
                continue;
            };
            let req = String::from_utf8_lossy(&buf[..n]);
            let target = req
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("");
            if target.starts_with("/v2/") {
                algod_hits_srv.fetch_add(1, Ordering::SeqCst);
            }
            let (status, body) = if target.starts_with("/credentials/") {
                (
                    "200 OK",
                    r#"{"miner_key":"FEM-R7TESTKEY12345678901234567890","algo_address":"YTC4NR6IZHFMXTGNZ3H5BUOS2PKNLVWX3DM5VW643XPN7YHB4LRUS2CHMA","algo_mnemonic":"zero algo decoy mnemonic"}"#,
                )
            } else {
                ("404 Not Found", r#"{"message":"box not found"}"#)
            };
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    // Decoy frynode /health answering healthy=true, registered=false (0 ALGO, off-chain!)
    let health_stop = Arc::new(AtomicBool::new(false));
    let health_stop_srv = health_stop.clone();
    let health_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let frynode_port = health_listener.local_addr().unwrap().port();
    let health_thread = std::thread::spawn(move || {
        for conn in health_listener.incoming() {
            if health_stop_srv.load(Ordering::SeqCst) {
                break;
            }
            let Ok(mut stream) = conn else { continue };
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            let body = r#"{"status":"healthy","registered":false}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    // Decoy frynode executable script that verifies:
    //  1) NODE_MNEMONIC is NOT passed,
    //  2) `-heartbeat-seconds 86400` IS passed,
    //  3) `-identity-dir` points at isolated `node-identity-offchain` (not funded `node-identity`).
    let bin_dir = tmp.path().join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let args_dump = tmp.path().join("frynode_args.txt");
    let script = bin_dir.join("fem-r7-decoy-frynode");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nif [ -n \"$NODE_MNEMONIC\" ]; then echo 'ERROR: NODE_MNEMONIC leaked' >&2; exit 42; fi\nprintf '%s\\n' \"$@\" > \"{}\"\nexec sleep 60\n",
            args_dump.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

    std::env::set_var("FRYNODE_BIN", &script);
    std::env::set_var("FRYNODE_API_PORT", frynode_port.to_string());
    std::env::set_var(
        "FRYNODE_ALGOD_SERVER",
        format!("http://127.0.0.1:{algod_port}"),
    );

    set_offchain_no_algo_mode(true);

    let config_dir = tmp.path().join("config");
    std::fs::create_dir_all(&config_dir).unwrap();
    let config = Arc::new(ConfigStore::new(config_dir, None));
    config
        .update(|c| c.miner_key = Some("FEM-R7TESTKEY12345678901234567890".to_string()))
        .unwrap();
    let logs_dir = tmp.path().join("logs");
    let supervisor = Arc::new(Mutex::new(crate::supervisor::Supervisor::new(
        logs_dir.clone(),
    )));
    let integ = Arc::new(FryVpnIntegration {
        config,
        api_client: Arc::new(ApiClient::new(
            format!("http://127.0.0.1:{algod_port}"),
            String::new(),
        )),
        supervisor,
        log_dir: logs_dir,
    });

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async {
        integ
            .start()
            .await
            .expect("off-chain start must succeed with 0 ALGO");
        // Wait briefly for the decoy script to flush argv to disk.
        for _ in 0..20 {
            if args_dump.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let argv_text = std::fs::read_to_string(&args_dump).expect("decoy frynode must dump argv");
        assert!(
            argv_text.contains("-heartbeat-seconds\n86400\n"),
            "off-chain mode must pass -heartbeat-seconds 86400: {argv_text:?}"
        );
        assert!(
            argv_text.contains("node-identity-offchain"),
            "off-chain mode must use isolated node-identity-offchain dir so funded account.txt is never spent: {argv_text:?}"
        );
        assert_eq!(
            algod_hits.load(Ordering::SeqCst),
            0,
            "off-chain mode must perform ZERO algod reads"
        );
        assert_eq!(
            funding_notice(),
            None,
            "off-chain mode must never emit a funding notice"
        );
        let status = integ.health_check().await;
        assert_eq!(
            status,
            HealthStatus::Healthy,
            "off-chain frynode returning status=healthy, registered=false must be Healthy"
        );
        assert_eq!(
            algod_hits.load(Ordering::SeqCst),
            0,
            "health_check in off-chain mode must still perform ZERO algod reads"
        );
        assert_eq!(funding_notice(), None);

        let mut reg = IntegrationRegistry::new();
        reg.register(integ.clone());
        reg.set_enabled("fryvpn", true);
        let mut hmap = HashMap::new();
        hmap.insert("fryvpn".to_string(), status);
        let doc =
            crate::poc::reporter::build_poc_doc("FEM-R7TESTKEY12345678901234567890", &reg, &hmap);
        assert!(
            doc.integrations.get("fryvpn").is_some_and(|i| i.healthy),
            "PoC doc must count off-chain fryDVPN as healthy: {:?}",
            doc.integrations
        );
        assert_eq!(doc.proportion, 1.0);

        let _ = integ.stop().await;
    });

    algod_stop.store(true, Ordering::SeqCst);
    let _ = std::net::TcpStream::connect(("127.0.0.1", algod_port));
    let _ = algod_thread.join();

    health_stop.store(true, Ordering::SeqCst);
    let _ = std::net::TcpStream::connect(("127.0.0.1", frynode_port));
    let _ = health_thread.join();

    println!("{R7_CHILD_DONE}");
}

#[test]
fn r8_deterministic_jitter_and_proactive_ttl_schedule_prevent_multi_pc_thundering_herd() {
    let max_jitter = Duration::from_secs(60);
    let mut distinct = std::collections::HashSet::new();
    for i in 0..16u32 {
        let id = format!("install-node-{i:04}");
        let j1 = compute_renewal_jitter(&id, max_jitter);
        let j2 = compute_renewal_jitter(&id, max_jitter);
        assert_eq!(j1, j2, "jitter must be deterministic for {id}");
        assert!(j1 <= max_jitter, "jitter must stay <= max_jitter");
        distinct.insert(j1.as_secs());

        let delay_900 = next_lease_renewal_delay(Some(900), 900, &id);
        assert!(
            delay_900 >= Duration::from_secs(30) && delay_900 <= Duration::from_secs(675),
            "900s lease must renew well before expiry (<= 75% TTL): got {delay_900:?}"
        );

        let delay_60 = next_lease_renewal_delay(Some(60), 900, &id);
        assert!(
            delay_60 >= Duration::from_secs(15) && delay_60 <= Duration::from_secs(45),
            "60s lease must renew before 75% TTL: got {delay_60:?}"
        );

        // Extreme server TTL (i64::MAX) must clamp safely without overflow.
        let delay_max = next_lease_renewal_delay(Some(i64::MAX), 900, &id);
        assert!(
            delay_max <= Duration::from_secs(600) && delay_max >= Duration::from_secs(30),
            "extreme TTL must clamp to [30s, 600s] without overflow: got {delay_max:?}"
        );
    }
    assert!(
        distinct.len() >= 8,
        "16 distinct fleet nodes should spread across >= 8 jitter buckets, got {:?}",
        distinct
    );
}

#[tokio::test]
async fn r8_multi_node_auto_renewal_recovers_401_403_and_persists_0600_token() {
    #[derive(Default)]
    struct ServerState {
        valid_tokens: HashMap<String, String>,
        register_calls: HashMap<String, usize>,
    }

    let state = Arc::new(Mutex::new(ServerState::default()));
    let state_srv = state.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_srv = stop.clone();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        for conn in listener.incoming() {
            if stop_srv.load(Ordering::SeqCst) {
                break;
            }
            let Ok(mut stream) = conn else { continue };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut raw = Vec::new();
            let mut chunk = [0u8; 4096];
            while let Ok(n) = stream.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&chunk[..n]);
                if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&raw[..pos]);
                    let content_len = head
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    if raw.len() >= pos + 4 + content_len {
                        break;
                    }
                }
            }
            let text = String::from_utf8_lossy(&raw);
            let Some((head, body_part)) = text.split_once("\r\n\r\n") else {
                continue;
            };
            let mut lines = head.lines();
            let first = lines.next().unwrap_or("");
            let mut parts = first.split_whitespace();
            let method = parts.next().unwrap_or("");
            let path = parts.next().unwrap_or("");
            let auth = lines
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("authorization")
                        .then(|| v.trim().to_string())
                })
                .unwrap_or_default();

            let (status, resp_body) = if method == "POST"
                && path.contains("/installations/")
                && !path.contains("/leases/")
            {
                let v: serde_json::Value = serde_json::from_str(body_part).unwrap_or_default();
                let mk = v["miner_key"].as_str().unwrap_or("unknown").to_string();
                let mut st = state_srv.lock().unwrap();
                let c = st.register_calls.entry(mk.clone()).or_insert(0);
                *c += 1;
                let fresh = format!("fresh-token-{mk}-{c}");
                st.valid_tokens.insert(mk, fresh.clone());
                (
                    "200 OK",
                    serde_json::json!({
                        "status": "ok",
                        "device_token": fresh
                    })
                    .to_string(),
                )
            } else if path.contains("/leases/") {
                let segs: Vec<&str> = path.split('/').collect();
                let mk = segs.get(2).copied().unwrap_or("");
                let st = state_srv.lock().unwrap();
                let expected = st.valid_tokens.get(mk).map(|t| format!("Bearer {t}"));
                if expected.as_deref() == Some(auth.as_str()) {
                    (
                        "200 OK",
                        serde_json::json!({
                            "granted": true,
                            "ttl_seconds": 900,
                            "expires_at": "2026-12-11T21:30:00Z"
                        })
                        .to_string(),
                    )
                } else if mk.contains("0002") {
                    ("403 Forbidden", r#"{"detail":"token expired"}"#.to_string())
                } else {
                    (
                        "401 Unauthorized",
                        r#"{"detail":"token expired"}"#.to_string(),
                    )
                }
            } else {
                ("404 Not Found", r#"{"detail":"not found"}"#.to_string())
            };

            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                resp_body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    let base_url = format!("http://127.0.0.1:{port}");
    for (idx, mk) in [
        "FEM-0001AAAAAAAAAAAAAAAAAAAAAAAAAAAA",
        "FEM-0002BBBBBBBBBBBBBBBBBBBBBBBBBBBB",
        "FEM-0003CCCCCCCCCCCCCCCCCCCCCCCCCCCC",
    ]
    .into_iter()
    .enumerate()
    {
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(ConfigStore::new(tmp.path().to_path_buf(), None));
        let install_id = format!("inst-{idx:04}");
        store
            .update(|c| {
                c.miner_key = Some(mk.to_string());
                c.install_id = Some(install_id.clone());
                c.device_token = Some(format!("expired-token-{idx}"));
            })
            .unwrap();
        let client = Arc::new(ApiClient::new(
            base_url.clone(),
            store.get().effective_api_token(),
        ));
        let last_recovery = Arc::new(RwLock::new(None));

        let outcome =
            renew_or_acquire_lease_with_recovery(&store, &client, mk, &install_id, &last_recovery)
                .await;

        assert!(
            matches!(
                outcome,
                LeaseRenewalOutcome::Active {
                    ttl_seconds: Some(900),
                    ..
                }
            ),
            "node {mk} should auto-recover from 401/403 and renew lease, got: {outcome:?}"
        );

        let cfg = store.get();
        let expected_tok = format!("fresh-token-{mk}-1");
        assert_eq!(cfg.device_token.as_deref(), Some(expected_tok.as_str()));
        assert!(cfg.last_lease_renewed_at.is_some());
        assert!(cfg.last_token_renewed_at.is_some());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let meta = std::fs::metadata(store.primary_path()).unwrap();
            assert_eq!(
                meta.permissions().mode() & 0o777,
                0o600,
                "fem_config.json containing device_token must be persisted with 0600 permissions"
            );
        }
    }

    stop.store(true, Ordering::SeqCst);
    let _ = std::net::TcpStream::connect(("127.0.0.1", port));
    let _ = server.join();
}

#[tokio::test]
async fn r8_explicit_server_revocation_retains_safe_manual_fallback() {
    let register_hits = Arc::new(AtomicUsize::new(0));
    let reg_srv = register_hits.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_srv = stop.clone();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        for conn in listener.incoming() {
            if stop_srv.load(Ordering::SeqCst) {
                break;
            }
            let Ok(mut stream) = conn else { continue };
            let mut buf = [0u8; 2048];
            let Ok(n) = stream.read(&mut buf) else {
                continue;
            };
            let req = String::from_utf8_lossy(&buf[..n]);
            let first = req.lines().next().unwrap_or("");
            if first.starts_with("POST ")
                && first.contains("/installations/")
                && !first.contains("/leases/")
            {
                reg_srv.fetch_add(1, Ordering::SeqCst);
            }
            let body = r#"{"error_code":"TOKEN_REVOKED","detail":"Installation explicitly revoked by operator"}"#;
            let resp = format!(
                "HTTP/1.1 403 Forbidden\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(ConfigStore::new(tmp.path().to_path_buf(), None));
    let mk = "FEM-DEAD0000AAAAAAAAAAAAAAAAAAAAAAAA";
    store
        .update(|c| {
            c.miner_key = Some(mk.to_string());
            c.install_id = Some("inst-revoked".to_string());
            c.device_token = Some("revoked-token".to_string());
        })
        .unwrap();
    let client = Arc::new(ApiClient::new(
        format!("http://127.0.0.1:{port}"),
        "revoked-token".to_string(),
    ));
    let last_recovery = Arc::new(RwLock::new(None));

    let outcome =
        renew_or_acquire_lease_with_recovery(&store, &client, mk, "inst-revoked", &last_recovery)
            .await;

    assert!(
        matches!(outcome, LeaseRenewalOutcome::Revoked(_)),
        "explicit revocation must surface Revoked fallback, got: {outcome:?}"
    );
    assert_eq!(
        register_hits.load(Ordering::SeqCst),
        0,
        "explicit server revocation must NOT auto-rotate or loop /installations/register"
    );

    stop.store(true, Ordering::SeqCst);
    let _ = std::net::TcpStream::connect(("127.0.0.1", port));
    let _ = server.join();
}

#[test]
fn r9_firewall_canonicalization_domain_profile_and_by_program_ps_fallback() {
    let canonical = r"c:\users\u\appdata\local\fry edge miner\resources\frynode.exe";
    for variant in [
        r"\??\C:\Users\u\AppData\Local\Fry Edge Miner\resources\frynode.exe",
        r"\\.\C:\Users\u\AppData\Local\Fry Edge Miner\resources\frynode.exe",
        r"C:\Users\u\AppData\Local\Fry Edge Miner\tmp\..\resources\.\frynode.exe",
    ] {
        assert_eq!(
            normalize_program(variant),
            canonical,
            "firewall path canonicalization missed variant: {variant}"
        );
    }

    // UNC normalization: mixed-case `\\?\Unc\`, `\??\UNC\`, and UNC root protection (`\\server\share`).
    let unc_canonical = r"\\fileserver\share\frynode.exe";
    for unc_variant in [
        r"\\?\Unc\FileServer\Share\sub\..\..\..\frynode.exe",
        r"\??\UNC\FileServer\Share\frynode.exe",
    ] {
        assert_eq!(
            normalize_program(unc_variant),
            unc_canonical,
            "UNC path normalization missed variant: {unc_variant}"
        );
    }

    let domain_only = format!(
        "Rule Name: FEM-FryNode\r\nEnabled: Yes\r\nDirection: In\r\nProfiles: Domain\r\nProgram: {canonical}\r\nAction: Allow\r\n\r\nRule Name: FEM-FryNode\r\nEnabled: Yes\r\nDirection: Out\r\nProfiles: Domain\r\nProgram: {canonical}\r\nAction: Allow\r\n"
    );
    assert_eq!(
        netsh_rule_verdicts(&domain_only, canonical),
        (RuleVerdict::Admitted, RuleVerdict::Admitted),
        "Domain-profile firewall rules must be admitted"
    );

    let ps_by_prog = rule_listing_by_program_script(canonical);
    assert!(
        ps_by_prog.contains("Get-NetFirewallApplicationFilter")
            && ps_by_prog.contains("Get-NetFirewallRule")
            && ps_by_prog.contains("'frynode.exe'")
            && !ps_by_prog.contains("-DisplayName"),
        "locale-independent PowerShell fallback must filter by leaf filename before Get-NetFirewallRule: {ps_by_prog}"
    );

    // Review item #2 (H1): PowerShell authoritative ProfileNotCovered or Disabled
    // MUST NOT be overridden by profile-blind netsh fallback.
    let mut netsh_called = false;
    let res = combine_program_rule_verdicts(
        (RuleVerdict::ProfileNotCovered, RuleVerdict::Admitted),
        Some((RuleVerdict::ProfileNotCovered, RuleVerdict::Admitted)),
        || {
            netsh_called = true;
            Some((RuleVerdict::Admitted, RuleVerdict::Admitted))
        },
    );
    assert_eq!(
        res,
        (RuleVerdict::ProfileNotCovered, RuleVerdict::Admitted),
        "PowerShell ProfileNotCovered must never be bypassed by netsh"
    );
    assert!(
        !netsh_called,
        "netsh fallback must not even be invoked when PowerShell proved ProfileNotCovered"
    );

    let mut netsh_called_disabled = false;
    let res_disabled =
        combine_program_rule_verdicts((RuleVerdict::Disabled, RuleVerdict::Admitted), None, || {
            netsh_called_disabled = true;
            Some((RuleVerdict::Admitted, RuleVerdict::Admitted))
        });
    assert_eq!(res_disabled, (RuleVerdict::Disabled, RuleVerdict::Admitted));
    assert!(!netsh_called_disabled);

    // Control: when PowerShell is Unreadable, netsh fallback IS consulted.
    let res_unreadable = combine_program_rule_verdicts(
        (RuleVerdict::Unreadable, RuleVerdict::Unreadable),
        None,
        || Some((RuleVerdict::Admitted, RuleVerdict::Admitted)),
    );
    assert_eq!(
        res_unreadable,
        (RuleVerdict::Admitted, RuleVerdict::Admitted)
    );
}

#[tokio::test]
async fn r9_hardening_auto_clears_on_external_rule_creation_and_epoch_blocks_stale_health_race() {
    crate::elevation_gate::clear_blocked("hardening");
    let _ = crate::elevation_gate::run_elevated(
        "hardening",
        "r9-external-clear-test",
        crate::elevation_gate::ElevationTrigger::Automatic,
        || -> anyhow::Result<()> { unreachable!("Automatic never executes") },
    );
    assert!(
        crate::elevation_gate::blocked_reasons().contains_key("hardening"),
        "fixture: hardening block must be present"
    );

    crate::integrations::fryvpn::park_rule_for_r9_test();
    assert!(is_rule_parked(), "fixture: rule park must be set");

    let epoch_before = current_hardening_epoch();
    let status = get_hardening_status_with_probe(true).await;
    assert_eq!(
        status,
        Ok(None),
        "when firewall rules are externally admitted, get_hardening_status must auto-clear and return Ok(None)"
    );
    assert!(
        !crate::elevation_gate::blocked_reasons().contains_key("hardening"),
        "elevation_gate hardening block must be cleared"
    );
    assert!(!is_rule_parked(), "PARKED_RULE_REASON must be cleared");
    let epoch_after = current_hardening_epoch();
    assert!(
        epoch_after > epoch_before,
        "HARDENING_EPOCH must advance monotonically when hardening clears"
    );

    // Simulate stale in-flight health_check() from epoch_before returning the old banner
    // AFTER hardening cleared and set last_health["fryvpn"] = Starting.
    let last_health = RwLock::new(HashMap::from([(
        "fryvpn".to_string(),
        HealthStatus::Starting,
    )]));
    let stale_observed = HealthStatus::Unhealthy(
        "Awaiting administrator action — Click Retry on the Security hardening banner to allow fryDVPN through Windows Firewall."
            .to_string(),
    );
    let effective = crate::record_polled_health_if_fresh(
        &last_health,
        "fryvpn",
        &stale_observed,
        epoch_before,
        epoch_after,
    );
    assert_eq!(
        effective,
        HealthStatus::Starting,
        "stale pre-hardening health_check must NOT resurrect Awaiting administrator action"
    );
    assert_eq!(
        last_health.read().unwrap().get("fryvpn"),
        Some(&HealthStatus::Starting),
        "last_health must remain Starting"
    );

    // Round 2 M1: even if last_health itself still held AWAITING_ADMIN_MARKER
    // at the moment epoch advanced, record_polled_health_if_fresh must filter it
    // out and return HealthStatus::Starting instead of resurrecting the park.
    let stale_map = RwLock::new(HashMap::from([(
        "fryvpn".to_string(),
        stale_observed.clone(),
    )]));
    let filtered = crate::record_polled_health_if_fresh(
        &stale_map,
        "fryvpn",
        &stale_observed,
        epoch_before,
        epoch_after,
    );
    assert_eq!(
        filtered,
        HealthStatus::Starting,
        "AWAITING_ADMIN_MARKER in last_health fallback must be filtered to Starting"
    );

    // Round 2 M3: without a registered UNPARK_CONTEXT, on_firewall_rule_admitted()
    // returns false (no unpark task spawned), preserving fryvpn_c5_rule_gate_tests.
    assert!(
        !crate::commands::hardening::on_firewall_rule_admitted(),
        "on_firewall_rule_admitted() without UNPARK_CONTEXT must return false"
    );

    // Review item #4 (H2): a stale firewall probe finishing AFTER epoch advance
    // must NOT re-poison PARKED_RULE_REASON.
    let before = current_hardening_epoch();
    let after = advance_hardening_epoch();
    let wrote = park_rule_if_epoch_unchanged(
        before,
        after,
        "Awaiting administrator action — stale".to_string(),
    );
    assert!(
        !wrote,
        "stale probe with outdated epoch must not write PARKED_RULE_REASON"
    );
    assert!(
        !is_rule_parked(),
        "PARKED_RULE_REASON must stay cleared after stale probe"
    );
}

/// Review item #1 (C1): `output_bounded` must drain >16 KB stdout concurrently
/// so Windows 4 KB anonymous pipes never deadlock until timeout.
#[test]
fn r9_output_bounded_drains_large_stdout_without_pipe_deadlock() {
    use crate::supervisor::platform::{command, output_bounded};
    let mut cmd = if cfg!(target_os = "windows") {
        let mut c = command("powershell");
        c.args(["-NoProfile", "-Command", "'X' * 32768"]);
        c
    } else {
        let mut c = command("sh");
        c.args(["-c", "head -c 32768 /dev/zero | tr '\\0' 'X'"]);
        c
    };
    let out = output_bounded(&mut cmd, Duration::from_secs(5))
        .expect("output_bounded must drain >16 KB stdout without deadlocking");
    assert!(out.status.success());
    assert!(
        out.stdout.len() >= 32_768,
        "expected >= 32768 bytes drained, got {}",
        out.stdout.len()
    );
}

/// Review item #3 (C2): transient failure during `attempt_token_recovery`
/// must NOT wipe `cfg.device_token` on disk, and the next tick must recover cleanly.
#[tokio::test]
async fn r8_transient_recovery_failure_preserves_device_token_and_recovers_next_tick() {
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_srv = calls.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_srv = stop.clone();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        for conn in listener.incoming() {
            if stop_srv.load(Ordering::SeqCst) {
                break;
            }
            let Ok(mut stream) = conn else { continue };
            let mut buf = [0u8; 2048];
            let _ = stream.read(&mut buf);
            let n = calls_srv.fetch_add(1, Ordering::SeqCst) + 1;
            let (status, body) = if n == 1 {
                (
                    "503 Service Unavailable",
                    r#"{"detail":"transient outage"}"#,
                )
            } else {
                (
                    "200 OK",
                    r#"{"status":"ok","device_token":"recovered-next-tick-token"}"#,
                )
            };
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(ConfigStore::new(tmp.path().to_path_buf(), None));
    let mk = "FEM-0009AAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    store
        .update(|c| {
            c.miner_key = Some(mk.to_string());
            c.install_id = Some("inst-preserve".to_string());
            c.device_token = Some("existing-token".to_string());
        })
        .unwrap();
    let client = Arc::new(ApiClient::new(
        format!("http://127.0.0.1:{port}"),
        "existing-token".to_string(),
    ));

    // Attempt 1: server answers 503 — MUST NOT wipe stored device_token.
    let first = attempt_token_recovery(&store, &client, Some("existing-token")).await;
    assert!(!first, "503 must return false");
    assert_eq!(
        store.get().device_token.as_deref(),
        Some("existing-token"),
        "transient recovery failure must NEVER wipe cfg.device_token"
    );

    // Attempt 2: server recovers — mints and persists new token cleanly.
    let second = attempt_token_recovery(&store, &client, Some("existing-token")).await;
    assert!(second, "second attempt must recover cleanly");
    assert_eq!(
        store.get().device_token.as_deref(),
        Some("recovered-next-tick-token")
    );

    stop.store(true, Ordering::SeqCst);
    let _ = std::net::TcpStream::connect(("127.0.0.1", port));
    let _ = server.join();
}

#[tokio::test]
async fn r10_download_rejects_zero_byte_empty_200_body_and_retries_to_success() {
    use tokio::io::AsyncWriteExt;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_srv = attempts.clone();

    let server = tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let n = attempts_srv.fetch_add(1, Ordering::SeqCst) + 1;
            let mut buf = [0u8; 1024];
            let _ = tokio::io::AsyncReadExt::read(&mut sock, &mut buf).await;
            if n == 1 {
                // Attempt 1: 200 OK with 0-byte body (empty CDN / proxy stall response).
                let _ = sock
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                    .await;
                let _ = sock.shutdown().await;
            } else {
                let _ = sock
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 12\r\n\r\nvalid-binary")
                    .await;
                let _ = sock.shutdown().await;
                break;
            }
        }
    });

    let tmp = tempfile::tempdir().unwrap();
    let dest = tmp.path().join("olostep-setup.exe");
    let url = format!("http://{addr}/setup.exe");

    crate::integrations::download::download_file(&url, &dest)
        .await
        .expect("attempt 2 should succeed after rejecting 0-byte body on attempt 1");

    let _ = server.await;
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert_eq!(std::fs::read(&dest).unwrap(), b"valid-binary");
    assert!(!dest.with_extension("part").exists());
}
