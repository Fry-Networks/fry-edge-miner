//! Discord Bug #8 (NAP): Windows Firewall Retry quoting & immediate Fry dVPN unpark/start.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use anyhow::Result;
use async_trait::async_trait;

use crate::integrations::{HealthStatus, Integration, IntegrationRegistry, PocGateData};

#[test]
fn manual_and_elevated_hardening_scripts_quote_entire_program_argument_for_powershell() {
    let install_dir = PathBuf::from(r"C:\Users\O'Brien\AppData\Local\Fry Edge Miner");
    let frynode = install_dir.join("resources").join("frynode.exe");
    let expected_arg = format!(
        "'program={}'",
        frynode.to_string_lossy().replace('\'', "''")
    );

    let manual = crate::security_setup::manual_hardening_command(
        &install_dir,
        &["fry-edge-miner.exe", "frynode.exe"],
    );
    assert!(
        manual.contains(&expected_arg),
        "PowerShell splits unquoted program='C:\\...\\Fry Edge Miner\\...' on spaces; expected {expected_arg} in: {manual}"
    );
    assert!(
        !manual.contains("program='"),
        "broken bareword program='...' quoting must not be emitted: {manual}"
    );

    let elevated = crate::security_setup::build_elevated_hardening_script(&frynode);
    assert!(
        elevated.contains(&expected_arg),
        "elevated script must single-quote the full program=... argument: {elevated}"
    );
    assert!(
        !elevated.contains("program='"),
        "elevated script must not emit broken bareword program='...': {elevated}"
    );
    assert!(
        elevated.contains("$LASTEXITCODE = 0"),
        "elevated script must reset exit code after best-effort delete rule: {elevated}"
    );
    assert!(
        elevated.contains("if ($LASTEXITCODE -ne 0)"),
        "elevated script must fail loudly if netsh add rule exits non-zero: {elevated}"
    );
}

#[test]
fn firewall_normalize_program_handles_quotes_duplicate_slashes_and_case() {
    let canonical = r"c:\users\u\appdata\local\fry edge miner\resources\frynode.exe";
    for variant in [
        r#""C:\Users\u\AppData\Local\Fry Edge Miner\resources\frynode.exe""#,
        r"'C:\Users\u\AppData\Local\Fry Edge Miner\resources\frynode.exe'",
        r"C:\Users\u\\AppData\Local\Fry Edge Miner\resources\frynode.exe\",
        r"\\?\C:/Users/u/AppData/Local/Fry Edge Miner/resources/FRYNODE.EXE",
    ] {
        assert_eq!(
            crate::integrations::firewall::normalize_program(variant),
            canonical,
            "variant {variant:?} failed to normalize"
        );
    }
}

struct MockFryVpn {
    starts: Arc<AtomicUsize>,
    checks: Arc<AtomicUsize>,
}

#[async_trait]
impl Integration for MockFryVpn {
    fn id(&self) -> &str {
        "fryvpn"
    }
    fn display_name(&self) -> &str {
        "Fry dVPN"
    }
    async fn install(&self) -> Result<()> {
        Ok(())
    }
    async fn start(&self) -> Result<()> {
        self.starts.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    async fn stop(&self) -> Result<()> {
        Ok(())
    }
    async fn health_check(&self) -> HealthStatus {
        self.checks.fetch_add(1, Ordering::SeqCst);
        HealthStatus::Healthy
    }
    async fn check_update(&self) -> Result<Option<String>> {
        Ok(None)
    }
    fn collect_poc_data(&self) -> PocGateData {
        PocGateData::default()
    }
}

#[tokio::test]
async fn post_hardening_immediately_unparks_fryvpn_clears_stale_admin_banner_and_starts() {
    let starts = Arc::new(AtomicUsize::new(0));
    let checks = Arc::new(AtomicUsize::new(0));

    let mut reg = IntegrationRegistry::new();
    reg.register(Arc::new(MockFryVpn {
        starts: starts.clone(),
        checks: checks.clone(),
    }));
    reg.set_enabled("fryvpn", true);
    let registry = Arc::new(Mutex::new(reg));

    let last_health = Arc::new(RwLock::new(HashMap::from([(
        "fryvpn".to_string(),
        HealthStatus::Unhealthy(
            "Awaiting administrator action — Click Retry on the Security hardening banner to allow fryDVPN through Windows Firewall."
                .to_string(),
        ),
    )])));
    let last_err = Arc::new(RwLock::new(HashMap::from([(
        "fryvpn".to_string(),
        Some("Needs administrator approval — Retry".to_string()),
    )])));

    let handle =
        super::post_hardening_unpark_and_start(registry, last_health.clone(), last_err.clone())
            .await;

    // Immediately after hardening succeeds, the stale "Awaiting administrator action"
    // status and stale error must already be cleared (card is no longer stuck!).
    assert!(
        last_err.read().unwrap().get("fryvpn").is_none(),
        "stale elevation error must be cleared immediately"
    );
    let immediate = last_health.read().unwrap().get("fryvpn").cloned();
    assert!(
        matches!(
            immediate,
            Some(HealthStatus::Starting) | Some(HealthStatus::Healthy)
        ),
        "fryvpn must immediately leave Awaiting administrator action, got: {immediate:?}"
    );

    let join = handle.expect("enabled fryvpn must spawn an immediate start task");
    join.await.expect("start task must finish cleanly");

    assert_eq!(
        starts.load(Ordering::SeqCst),
        1,
        "fryvpn.start() must be called immediately after hardening succeeds"
    );
    assert_eq!(
        checks.load(Ordering::SeqCst),
        1,
        "fryvpn.health_check() must refresh last_health immediately after start"
    );
    assert_eq!(
        last_health.read().unwrap().get("fryvpn"),
        Some(&HealthStatus::Healthy),
        "fryvpn must transition to Healthy without waiting for the 30s health loop"
    );
}
