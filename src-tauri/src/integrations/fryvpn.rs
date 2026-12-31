use super::{HealthStatus, Integration, PocGateData};
use crate::config::store::ConfigStore;
use anyhow::Result;
use async_trait::async_trait;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tracing::{info, warn};

const ALGOD_SERVER: &str = "https://mainnet-api.algonode.cloud";
/// Discord Bug #7: automatic Nodely mainnet fallback when `ALGOD_SERVER` fails
/// DNS lookup or connection (e.g. `lookup mainnet-api.algonode.cloud: no such host`).
const ALGOD_FALLBACK_SERVER: &str = "https://mainnet-api.4160.nodely.dev";
/// Remembers a fallback server that succeeded after the primary failed so
/// `frynode` can be spawned against the working endpoint too.
static LAST_WORKING_ALGOD_SERVER: Mutex<Option<String>> = Mutex::new(None);
/// The preferred port frynode is started on (`-api-port`) and the one FEM probes.
const FRYNODE_API_PORT: u16 = 8088;
const FRYNODE_API_PORT_FALLBACK_MAX: u16 = 8120;
static ACTIVE_API_PORT: AtomicU16 = AtomicU16::new(0);
const FRYNODE_VERSION: &str = "0.1.0";

/// Upper bound of the fallback port range for `preferred_port`.
/// Single-instance default (`8088`) preserves `FRYNODE_API_PORT_FALLBACK_MAX` (`8120`);
/// multi-instance or overridden ports probe `preferred + 1..=preferred + 32`
/// instead of an inverted empty range against `8120`.
pub fn api_port_fallback_max(preferred_port: u16) -> u16 {
    if preferred_port == FRYNODE_API_PORT {
        FRYNODE_API_PORT_FALLBACK_MAX
    } else {
        preferred_port.saturating_add(32)
    }
}

/// R7: Production off-chain no-ALGO mining mode.
///
/// Defaults to `false` for unit/scenario tests that construct `FryVpnIntegration`
/// directly so all Gate 1 legacy tests run unchanged; `main.rs` enables it on
/// startup via `set_offchain_no_algo_mode(production_offchain_no_algo_default())`
/// unless `FEM_LEGACY_ONCHAIN_DVPN_GATE=1` is explicitly set.
static OFFCHAIN_NO_ALGO_MODE: AtomicBool = AtomicBool::new(false);

/// PURE (R7): production default is `true` (zero ALGO required to mine) unless
/// an operator explicitly opts into the legacy on-chain dVPN funding gate via
/// `FEM_LEGACY_ONCHAIN_DVPN_GATE=1` or `true`.
pub fn production_offchain_no_algo_default_from(raw: Option<&str>) -> bool {
    !raw.map(str::trim)
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

pub fn production_offchain_no_algo_default() -> bool {
    let raw = std::env::var("FEM_LEGACY_ONCHAIN_DVPN_GATE").ok();
    production_offchain_no_algo_default_from(raw.as_deref())
}

pub fn set_offchain_no_algo_mode(enabled: bool) {
    OFFCHAIN_NO_ALGO_MODE.store(enabled, Ordering::SeqCst);
    if enabled {
        *PARKED_FUNDING_REASON.lock().unwrap() = None;
        *AWAITING_REGISTRY_READ.lock().unwrap() = false;
        WALLET_WATCH.lock().unwrap().heartbeat_shortfall = None;
    }
}

pub(crate) fn is_offchain_no_algo_mode() -> bool {
    OFFCHAIN_NO_ALGO_MODE.load(Ordering::SeqCst)
}

pub fn resolve_active_api_port(stored: u16, preferred: u16) -> u16 {
    if stored == 0 {
        preferred
    } else {
        stored
    }
}

pub(crate) fn active_api_port() -> u16 {
    resolve_active_api_port(
        ACTIVE_API_PORT.load(Ordering::Relaxed),
        preferred_api_port(),
    )
}

fn preferred_api_port() -> u16 {
    std::env::var("FRYNODE_API_PORT")
        .ok()
        .and_then(|s| s.trim().parse::<u16>().ok())
        .filter(|&p| p > 0)
        .or_else(|| crate::instance::active_instance().map(|rt| rt.ports.frynode_api_port))
        .unwrap_or(FRYNODE_API_PORT)
}

fn preferred_wg_port() -> u16 {
    std::env::var("FRYNODE_WG_PORT")
        .ok()
        .and_then(|s| s.trim().parse::<u16>().ok())
        .filter(|&p| p > 0)
        .or_else(|| crate::instance::active_instance().map(|rt| rt.ports.frynode_wg_port))
        .unwrap_or(51820)
}

/// Select the preferred API port if free, otherwise the first free port in `fallback_range`.
pub(crate) fn select_api_port(
    preferred: u16,
    fallback_range: std::ops::RangeInclusive<u16>,
    mut is_free: impl FnMut(u16) -> bool,
) -> Option<u16> {
    if is_free(preferred) {
        return Some(preferred);
    }
    fallback_range
        .into_iter()
        .find(|&p| p != preferred && is_free(p))
}

async fn is_frynode_health_endpoint(port: u16) -> bool {
    let url = format!("http://127.0.0.1:{port}/health");
    let Ok(Ok(resp)) = tokio::time::timeout(
        Duration::from_millis(300),
        reqwest::Client::new().get(&url).send(),
    )
    .await
    else {
        return false;
    };
    if !resp.status().is_success() {
        return false;
    }
    resp.json::<serde_json::Value>()
        .await
        .ok()
        .is_some_and(|v| v.get("registered").and_then(|r| r.as_bool()).is_some())
}

/// BUG 6: dedicated Windows Firewall rule name for frynode.exe, same pattern
/// as `firewall::OLOSTEP_RULE_NAME`.
pub const FRYNODE_RULE_NAME: &str = "FEM-FryNode";

pub struct FryVpnIntegration {
    pub config: Arc<ConfigStore>,
    /// BUG 6: needed to fetch this device's provisioned Algorand credentials
    /// (`GET /credentials/{miner_key}`) so frynode registers with a FUNDED
    /// account instead of generating a fresh 0-ALGO one. Same field Diiisco
    /// and Mysterium already carry.
    pub api_client: Arc<crate::api::client::ApiClient>,
    pub supervisor: Arc<Mutex<crate::supervisor::Supervisor>>,
    /// BUG 6: base log directory (same one the Supervisor writes
    /// `<log_dir>/fryvpn/fryvpn_stderr.log` under) — needed so a crashed
    /// process can report why instead of a bare "Stopped".
    pub log_dir: PathBuf,
}

impl FryVpnIntegration {
    fn binary_name() -> &'static str {
        if cfg!(target_os = "windows") {
            "frynode.exe"
        } else {
            "frynode"
        }
    }

    /// Where the bundled resource actually lands: alongside the running
    /// executable, under `resources/` (Windows & native Linux tarball), next to
    /// the daemon binary, or in `/usr/local/bin/frynode` (Linux/Docker).
    fn bundled_candidate() -> Option<PathBuf> {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let in_resources = dir.join("resources").join(Self::binary_name());
                #[cfg(target_os = "windows")]
                return Some(in_resources);
                #[cfg(not(target_os = "windows"))]
                {
                    if in_resources.exists() {
                        return Some(in_resources);
                    }
                    let sibling = dir.join(Self::binary_name());
                    if sibling.exists() {
                        return Some(sibling);
                    }
                    let usr_local = PathBuf::from("/usr/local/bin").join(Self::binary_name());
                    if usr_local.exists() {
                        return Some(usr_local);
                    }
                    return Some(in_resources);
                }
            }
        }
        None
    }

    /// Pure precedence, so the ordering is testable without touching the disk.
    /// `resource` is passed only when it exists.
    fn resolve_binary(env_override: Option<String>, resource: Option<PathBuf>) -> String {
        if let Some(o) = env_override.filter(|s| !s.trim().is_empty()) {
            return o;
        }
        match resource {
            Some(p) => p.to_string_lossy().to_string(),
            // Last resort: a bare name, so a frynode installed on PATH still runs.
            None => Self::binary_name().to_string(),
        }
    }

    /// frynode refuses to start without a region ("failed to load config:
    /// REGION is required") and FEM has no region concept of its own, so this
    /// supplies a default that `FRYNODE_REGION` can override.
    fn region() -> String {
        std::env::var("FRYNODE_REGION")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "us".to_string())
    }

    /// The other config frynode insists on: "CAPACITY_MBPS is required
    /// (must be > 0)". Probing the binary directly showed region plus a
    /// non-zero capacity is the complete required set — price-per-gb is
    /// optional. Overridable via `FRYNODE_CAPACITY_MBPS`.
    fn capacity_mbps() -> u32 {
        std::env::var("FRYNODE_CAPACITY_MBPS")
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .filter(|v| *v > 0)
            .unwrap_or(100)
    }

    /// The algod endpoint FEM reads the device wallet from, and the one it
    /// hands frynode. Defaults to the shipped mainnet endpoint, so nothing
    /// changes for existing users; the override exists so the registration
    /// path can be exercised against AlgoKit LocalNet, and so a throttled or
    /// blocked public endpoint can be redirected without a rebuild. Same shape
    /// as `region()`/`capacity_mbps()`/`binary_path()`.
    fn algod_server() -> String {
        std::env::var("FRYNODE_ALGOD_SERVER")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| ALGOD_SERVER.to_string())
    }

    /// Fallback algod endpoint used ONLY when the primary fails DNS/connect or
    /// returns an unparseable/5xx answer. Defaults to Nodely when using the
    /// shipped mainnet default, and stays `None` for explicit custom/LocalNet
    /// `FRYNODE_ALGOD_SERVER` overrides unless `FRYNODE_ALGOD_FALLBACK_SERVER`
    /// is explicitly set.
    fn algod_fallback_server() -> Option<String> {
        if let Ok(raw) = std::env::var("FRYNODE_ALGOD_FALLBACK_SERVER") {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        let custom_primary = std::env::var("FRYNODE_ALGOD_SERVER")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        match custom_primary.as_deref() {
            None => Some(ALGOD_FALLBACK_SERVER.to_string()),
            Some(s) if s.trim_end_matches('/') == ALGOD_SERVER => {
                Some(ALGOD_FALLBACK_SERVER.to_string())
            }
            Some(_) => None,
        }
    }

    /// Server string to hand `frynode` via `-algod-server`: if default mainnet
    /// `ALGOD_SERVER` just failed and Nodely fallback succeeded, hand Nodely to
    /// `frynode` so it doesn't hit the same DNS failure on startup.
    fn algod_server_for_frynode() -> String {
        if let Some(fallback) = LAST_WORKING_ALGOD_SERVER.lock().unwrap().clone() {
            return fallback;
        }
        Self::algod_server()
    }

    fn algod_port() -> String {
        std::env::var("FRYNODE_ALGOD_PORT")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "443".to_string())
    }

    /// Empty by default — algonode is tokenless. LocalNet is not.
    fn algod_token() -> String {
        std::env::var("FRYNODE_ALGOD_TOKEN").unwrap_or_default()
    }

    fn registry_app_id() -> String {
        std::env::var("FRYNODE_REGISTRY_APP_ID")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "3636586918".to_string())
    }

    /// Resolve the frynode binary: `FRYNODE_BIN` → the bundled resource next to
    /// the executable → the bare name on PATH.
    ///
    /// This used to return the bare name unconditionally, so `Command::new`
    /// searched `%PATH%`, found nothing, and every start failed with
    /// "program not found" — even though the binary ships with the app.
    fn binary_path() -> Result<String> {
        let resource = Self::bundled_candidate().filter(|p| p.exists());
        Ok(Self::resolve_binary(
            std::env::var("FRYNODE_BIN").ok(),
            resource,
        ))
    }
}

/// BUG 6: reason shown when frynode's process is not running, instead of a
/// bare `HealthStatus::Stopped` (which the frontend's lifecycle derivation
/// renders as "Starting" for an ENABLED integration — this is only ever
/// called when the integration is enabled, so a not-running process here
/// means it crashed or never started, not that it was intentionally
/// stopped). Pure so it is testable without touching the filesystem; the
/// caller passes an already-bounded stderr tail (or an empty string when
/// there was nothing to read).
fn process_not_running_reason(stderr_tail: &str) -> String {
    if stderr_tail.trim().is_empty() {
        "frynode process is not running".to_string()
    } else {
        format!("frynode process is not running: {stderr_tail}")
    }
}

/// B11: where frynode's node identity lives.
///
/// Anchored to the DEFAULT partners base, never to `partners_base_dir()`.
/// frynode resolved its identity directory relative to its working directory,
/// which FEM sets from the user-configurable storage root — so moving the
/// storage root moved the identity, and frynode silently generated a brand new
/// Algorand account at the new location. That account is the one the node
/// registers and is paid to, so it must not follow a preference.
///
/// Pure, so the anchoring is testable without touching the disk or the
/// `STORAGE_ROOT` global.
pub(crate) fn node_identity_dir(default_partners: &std::path::Path) -> PathBuf {
    default_partners.join("fryvpn").join("node-identity")
}

/// R7: dedicated off-chain identity directory so previously funded on-chain
/// `node-identity/account.txt` files are never loaded or spent by `frynode`
/// when running in production off-chain no-ALGO mode.
pub(crate) fn offchain_node_identity_dir(default_partners: &std::path::Path) -> PathBuf {
    default_partners
        .join("fryvpn")
        .join("node-identity-offchain")
}

/// The identity files frynode keeps. `account.txt` may hold user funds.
const IDENTITY_FILES: [&str; 3] = ["account.txt", "wg.key", "wg.pub"];

/// B11: bring an identity created under a CUSTOM storage root to the anchored
/// location, once, by COPY.
///
/// Installs that already moved their storage root have their only copy of the
/// node account under that root. Anchoring the directory without this would
/// look exactly like the bug it fixes: a fresh account at a new path.
///
/// Copies only into gaps — an existing destination file is never overwritten —
/// and never moves or deletes the source, because the source may be the only
/// copy of an account holding funds.
pub(crate) fn adopt_identity(from: &std::path::Path, to: &std::path::Path) -> Vec<String> {
    let mut adopted = Vec::new();
    if from == to || !from.join("account.txt").exists() {
        return adopted;
    }
    if to.join("account.txt").exists() {
        return adopted;
    }
    if let Err(e) = std::fs::create_dir_all(to) {
        warn!(error = %e, path = ?to, "Could not create the anchored fryDVPN identity directory");
        return adopted;
    }
    for name in IDENTITY_FILES {
        let src = from.join(name);
        let dst = to.join(name);
        if !src.exists() || dst.exists() {
            continue;
        }
        match std::fs::copy(&src, &dst) {
            Ok(_) => adopted.push(name.to_string()),
            Err(e) => warn!(error = %e, file = name, "Could not adopt a fryDVPN identity file"),
        }
    }
    adopted
}

/// B9: lines frynode writes while stopping ON PURPOSE.
///
/// Go's stdlib logger writes to stderr, so an orderly shutdown lands in the
/// same `fryvpn_stderr.log` FEM tails for a crash reason. The card therefore
/// reported a clean stop as `frynode process is not running: shutting down...
/// | warning: failed to deregister node: ... | shutdown complete`, and the
/// supervisor escalated that to "automatic restarts paused" over a stop that
/// had worked.
///
/// Kept fryvpn-LOCAL on purpose: adding these to the shared
/// `integrations::awaits_user_action` markers would make every partner's
/// graceful-shutdown text un-restartable, including a Titan crash that says
/// "graceful shutting down".
const SHUTDOWN_MARKERS: [&str; 7] = [
    "shutting down...",
    "received shutdown signal",
    "received local shutdown request",
    "shutdown: ",
    "failed to deregister node",
    "node deregistered on-chain",
    "shutdown complete",
];

/// PURE: the reason to show when frynode is not running, built from its stderr.
///
/// Drops the shutdown sequence first, so only lines that could actually
/// explain a FAILURE survive. When everything is filtered out the reason is
/// the plain "frynode process is not running", with nothing misattributed.
fn not_running_reason_from_stderr(stderr: &str) -> String {
    let kept: Vec<&str> = stderr
        .lines()
        .filter(|line| !SHUTDOWN_MARKERS.iter().any(|m| line.contains(m)))
        .collect();
    let tail = super::stderr_tail(&kept.join("\n"), 3);
    let tail = if tail == "no error output" {
        String::new()
    } else {
        tail
    };
    process_not_running_reason(&tail)
}

/// Ask a locally running frynode to stop in an orderly way (B9).
///
/// `true` when it accepted. Never an error: this is a courtesy before the hard
/// stop, and a frynode without the endpoint simply answers 404.
async fn request_graceful_shutdown(port: u16, budget: Duration) -> bool {
    let url = format!("http://127.0.0.1:{port}/shutdown");
    match tokio::time::timeout(budget, reqwest::Client::new().post(&url).send()).await {
        Ok(Ok(resp)) => resp.status().is_success(),
        _ => false,
    }
}

/// What the card says when frynode is alive but reports itself unregistered.
const NOT_REGISTERED_REASON: &str = "dVPN not registered on-chain";

/// One HTTP probe of the local frynode `/health` endpoint. Extracted so the
/// health check can retry across the warm-up window (F5).
async fn probe_health_once(port: u16) -> HealthStatus {
    let client = reqwest::Client::new();
    let health_url = format!("http://127.0.0.1:{port}/health");

    match tokio::time::timeout(Duration::from_secs(5), client.get(health_url).send()).await {
        Ok(Ok(resp)) if resp.status().is_success() => {
            match resp.json::<serde_json::Value>().await {
                Ok(body) => {
                    let is_healthy = body
                        .get("status")
                        .and_then(|v| v.as_str())
                        .map(|s| s == "healthy")
                        .unwrap_or(false);
                    let is_registered = body
                        .get("registered")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);

                    if is_healthy && (is_registered || is_offchain_no_algo_mode()) {
                        HealthStatus::Healthy
                    } else if !is_healthy {
                        HealthStatus::Unhealthy("dVPN health check: status != healthy".to_string())
                    } else {
                        HealthStatus::Unhealthy(NOT_REGISTERED_REASON.to_string())
                    }
                }
                Err(e) => {
                    warn!(error = %e, "Failed to parse health response");
                    HealthStatus::Unhealthy("Invalid health response format".to_string())
                }
            }
        }
        Ok(Ok(_)) => HealthStatus::Unhealthy("Health check returned non-200".to_string()),
        Ok(Err(e)) => {
            warn!(error = %e, "Health check request failed");
            HealthStatus::Unhealthy(format!("Health check error: {}", e))
        }
        Err(_) => {
            warn!("Health check timeout");
            HealthStatus::Unhealthy("Health check timeout".to_string())
        }
    }
}

/// D-C4-2: keep the funding notice of a RUNNING node that frynode reports
/// healthy and registered up to date. frynode keeps its own heartbeat cadence
/// and the chain rejects each unaffordable one without spending anything, so
/// the notice is the only thing that changes: the wallet is re-read on the
/// bounded backoff, and a failed read keeps the last verdict.
async fn refresh_funding_notice() {
    let due = {
        let mut watch = WALLET_WATCH.lock().unwrap();
        watch.address.clone().filter(|_| watch.read_due())
    };
    if let Some(address) = due {
        if let Ok((amount, min_balance)) = FryVpnIntegration::read_wallet_balance(&address).await {
            let mut watch = WALLET_WATCH.lock().unwrap();
            // BUG LOOP 2: a stop while the read was in flight reset the
            // watch; its answer belongs to a node that is no longer running.
            if watch.address.as_deref() == Some(address.as_str()) {
                watch.set_heartbeat_shortfall(heartbeat_shortfall_message(
                    amount,
                    min_balance,
                    &address,
                ));
            }
        }
    }
}

/// D-C4-2: the UI-only notice for a registered node whose wallet cannot pay its
/// next heartbeat, or `None`. `get_integrations` shows it in the card's error
/// line. It is deliberately NOT part of `health_check`: a registered node's
/// health is frynode's own, exactly as on 0.4.33, so the PoC health map and
/// the reward scalars built from it never see the balance.
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
pub(crate) fn funding_notice() -> Option<String> {
    if is_offchain_no_algo_mode() {
        return None;
    }
    WALLET_WATCH.lock().unwrap().heartbeat_shortfall.clone()
}

/// Test-only: put D-C4-2's notice in place, for card tests that run in a
/// child process of their own.
#[cfg(test)]
pub(crate) fn set_funding_notice_for_test(notice: Option<String>) {
    WALLET_WATCH.lock().unwrap().heartbeat_shortfall = notice;
}

/// c4 BUG LOOP 4: a suppressed elevation's card line (`block`) with D-C4-2's
/// shortfall appended while it is live. `applies` is the card's own gate for
/// the notice — fryDVPN, enabled and Healthy — so a dead or disabled node's
/// card still shows only its real state.
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
pub(crate) fn with_heartbeat_shortfall(block: String, applies: bool) -> String {
    with_heartbeat_shortfall_from(block, applies, funding_notice)
}

/// `with_heartbeat_shortfall` with the notice source injected, so the gate is
/// testable without the process-wide wallet watch (c4 BUG LOOP 5, lens-1 NB).
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
pub(crate) fn with_heartbeat_shortfall_from(
    block: String,
    applies: bool,
    notice: impl FnOnce() -> Option<String>,
) -> String {
    join_shortfall(block, if applies { notice() } else { None })
}

/// One line, the block first: the card condenses a multi-line error to a
/// single line and would drop half of it.
pub(crate) fn join_shortfall(block: String, shortfall: Option<String>) -> String {
    match shortfall {
        Some(shortfall) => format!("{block} · {shortfall}"),
        None => block,
    }
}

/// The payment frynode makes to fund this node's on-chain registry box —
/// `defaultMBR` in the node's `registry` package. It is a real transfer out of
/// the device wallet, not a fee, and leaving it out of the requirement is what
/// let an underfunded wallet pass the pre-check and then overspend on chain.
pub(crate) const REGISTRY_BOX_MBR_MICROALGOS: u64 = 200_000;

/// Algorand's network minimum fee.
pub(crate) const ALGORAND_MIN_FEE_MICROALGOS: u64 = 1_000;

/// Algorand's base account minimum balance: every account locks at least
/// 0.1 ALGO, and a payment cannot leave an account below it. Live algod
/// reports this (amount 0, min-balance 100000) even for an address that has
/// never existed. Closeout T4-B4: the floor for an algod response that omits
/// the optional `min-balance` field.
pub(crate) const ALGORAND_ACCOUNT_MIN_BALANCE_MICROALGOS: u64 = 100_000;

/// The register group is exactly two transactions — the box MBR payment and
/// the `register_node` app call — and neither overrides `FlatFee`, so both pay
/// the network minimum.
pub(crate) const REGISTRATION_GROUP_TXNS: u64 = 2;

/// What a node must keep back to DEREGISTER later: one flat fee plus the
/// surcharge covering the contract's inner MBR-refund transaction.
///
/// Load-bearing, not theoretical. Measured on LocalNet against the real
/// NodeRegistry: a wallet funded with exactly the register group's cost
/// registers successfully and lands on exactly its own minimum with ZERO
/// spendable — and can then never pay to leave, stranding its record and the
/// 200_000 µALGO box MBR behind it permanently.
pub(crate) const DEREGISTRATION_COST_MICROALGOS: u64 = 2 * ALGORAND_MIN_FEE_MICROALGOS;

/// Documented headroom over the measured cost, so a min-fee change or a
/// slightly larger box does not strand a wallet that funded exactly what the
/// card asked for. Sits ON TOP of the deregistration reserve.
pub(crate) const REGISTRATION_MARGIN_MICROALGOS: u64 = 8_000;

/// Minimum SPENDABLE balance (microAlgos) fryDVPN needs to register on-chain.
///
/// Derived from the group frynode actually submits rather than guessed: the
/// previous value (100_000) counted the fees and forgot the box payment, so it
/// was less than half the true cost. This is the SPENDABLE requirement — an
/// account must additionally retain its own base minimum balance, which is why
/// the card quotes `total_needed` (see `registration_funding_message`) and not
/// this number.
pub(crate) const REGISTRATION_MIN_MICROALGOS: u64 = REGISTRY_BOX_MBR_MICROALGOS
    + REGISTRATION_GROUP_TXNS * ALGORAND_MIN_FEE_MICROALGOS
    + DEREGISTRATION_COST_MICROALGOS
    + REGISTRATION_MARGIN_MICROALGOS;

// These are compile-time assertions on purpose. Both operands are constants,
// so a runtime `assert!` in a test can never actually fail — clippy says so —
// and would give false confidence. As `const _` they fail the BUILD the moment
// someone lowers the requirement below what the chain really charges.
const _: () = assert!(
    REGISTRATION_MIN_MICROALGOS
        >= REGISTRY_BOX_MBR_MICROALGOS + REGISTRATION_GROUP_TXNS * ALGORAND_MIN_FEE_MICROALGOS,
    "the requirement must cover the box MBR and both group fees"
);
const _: () = assert!(
    REGISTRATION_MIN_MICROALGOS
        - (REGISTRY_BOX_MBR_MICROALGOS + REGISTRATION_GROUP_TXNS * ALGORAND_MIN_FEE_MICROALGOS)
        >= DEREGISTRATION_COST_MICROALGOS,
    "nothing would be left to deregister with — measured on LocalNet, this strands the node"
);

/// "15%": the boost for running both required integrations, from the reward
/// model's own constant so the card copy cannot drift from it.
fn second_required_boost_text() -> String {
    format!(
        "{}%",
        (crate::integrations::reward_model::SECOND_REQUIRED_BOOST * 100.0).round() as u32
    )
}

/// PURE: what an account can actually spend — algod reports the TOTAL `amount`
/// and separately the locked `min-balance`. Saturating, so an account below its
/// own minimum reports 0 rather than underflowing.
pub(crate) fn spendable_microalgos(amount: u64, min_balance: u64) -> u64 {
    amount.saturating_sub(min_balance)
}

/// PURE: can this wallet afford on-chain registration?
///
/// Returns a message the device owner can ACT on. Deliberately never surfaces
/// the raw "overspend" the chain returns — that told minerman nothing.
pub(crate) fn registration_affordability(
    spendable: u64,
    required: u64,
    address: &str,
) -> Result<(), String> {
    if spendable >= required {
        return Ok(());
    }
    let short = (required - spendable) as f64 / 1_000_000.0;
    let have = spendable as f64 / 1_000_000.0;
    // Whole 0.001 ALGO, rounded UP so that sending the figure shown is enough.
    let send = (required - spendable).div_ceil(1_000) as f64 / 1_000.0;
    Err(format!(
        "Fry dVPN needs {:.3} ALGO spendable in this device's own Fry dVPN node wallet for \
         registration fees and the minimum balance. It has {:.3} ALGO, {:.3} ALGO short. Send {:.3} ALGO \
         to {}. Optional: not Fry's wallet, and not a payment to anyone. To skip, switch Fry dVPN \
         off. Olostep alone earns the full base reward; running both adds {}.",
        required as f64 / 1_000_000.0,
        have,
        short,
        send,
        address,
        second_required_boost_text()
    ))
}

/// B7/B8: the funding instruction `start()` parks when the device wallet
/// cannot afford registration yet.
///
/// Process-global rather than a field on `FryVpnIntegration`: the struct is
/// built once in `main.rs` and in two existing tests, and a new required field
/// would have forced an edit to all three — including test code this run is
/// not permitted to touch. There is exactly one fryDVPN integration per
/// process, so a module-level slot is the same state with a smaller diff.
static PARKED_FUNDING_REASON: Mutex<Option<String>> = Mutex::new(None);

/// D-C5-6 (variant C): a start found the wallet short of the registration
/// price and could not read the registry box, so it did not spawn frynode and
/// waits for a read that works. Process-global for the same reason as
/// `PARKED_FUNDING_REASON`.
static AWAITING_REGISTRY_READ: Mutex<bool> = Mutex::new(false);

/// Test-only seam for D-C5-2: the firewall rule listing a scenario hands the
/// start path in place of Windows (outer `None`: not injected; `Some(None)`:
/// the listing could not be read).
#[cfg(test)]
pub(super) static FRYNODE_RULE_LISTING_FOR_TEST: Mutex<Option<Option<String>>> = Mutex::new(None);

/// D-C5-2: the setup line a start parked because Windows Firewall does not let
/// frynode accept connections. Process-global for the same reason as
/// `PARKED_FUNDING_REASON`.
static PARKED_RULE_REASON: Mutex<Option<String>> = Mutex::new(None);

/// D-C5-2: the instruction the card shows while frynode has no firewall rule.
pub(crate) const FIREWALL_SETUP_TEXT: &str =
    "Click Retry on the Security hardening banner to allow fryDVPN through Windows Firewall.";

/// PURE (D-C5-2): the card line. The "Awaiting administrator action" marker
/// in front is what makes the card read "Setup required" and keeps the
/// supervisor from restarting (`integrations::awaits_user_action`). A
/// registration shortfall, or a registered node's heartbeat shortfall
/// (D-C6-1), follows on the same line (BL4-C layout).
pub(crate) fn firewall_setup_reason(registration_shortfall: Option<String>) -> String {
    join_shortfall(
        format!(
            "{} — {FIREWALL_SETUP_TEXT}",
            super::code_integrity::AWAITING_ADMIN_MARKER
        ),
        registration_shortfall,
    )
}

/// PURE (D-C5-2): the gate is Windows Firewall's, and it guards the installed
/// frynode.exe, so an explicit FRYNODE_BIN developer override skips it.
pub(crate) fn rule_gate_applies(windows: bool, binary_override: bool) -> bool {
    windows && !binary_override
}

/// D-C5-2: what Windows Firewall says about the rule for `binary`.
fn frynode_rule_verdict(binary: &str) -> super::firewall::RuleVerdict {
    #[cfg(test)]
    if let Some(listing) = FRYNODE_RULE_LISTING_FOR_TEST.lock().unwrap().clone() {
        return super::firewall::rule_verdict(listing.as_deref(), binary);
    }
    let binary_override = std::env::var("FRYNODE_BIN").is_ok_and(|b| !b.trim().is_empty());
    if !rule_gate_applies(cfg!(target_os = "windows"), binary_override) {
        return super::firewall::RuleVerdict::Admitted;
    }
    let (inbound, outbound) = super::firewall::verify_program_rules(FRYNODE_RULE_NAME, binary);
    if inbound != super::firewall::RuleVerdict::Admitted {
        inbound
    } else {
        outbound
    }
}

/// Clear the parked firewall-rule setup state immediately after `retry_hardening`
/// succeeds so the card unblocks without waiting on the next health backoff.
pub(crate) fn clear_rule_park_if_admitted() {
    *PARKED_RULE_REASON.lock().unwrap() = None;
    WALLET_WATCH.lock().unwrap().skip = 0;
}

/// R9: whether fryDVPN is currently parked waiting for its Windows Firewall rule.
#[cfg(test)]
pub fn is_rule_parked() -> bool {
    PARKED_RULE_REASON.lock().unwrap().is_some()
}

/// R9 test helper: park the firewall rule directly without invoking elevation.
#[cfg(test)]
pub fn park_rule_for_r9_test() {
    *PARKED_RULE_REASON.lock().unwrap() = Some(firewall_setup_reason(None));
}

/// R9: check whether the currently installed frynode binary's Windows Firewall
/// rules are admitted (including external manual PowerShell rule creation).
#[cfg(target_os = "windows")]
pub(crate) fn is_current_frynode_rule_admitted() -> bool {
    let Ok(binary) = FryVpnIntegration::binary_path() else {
        return false;
    };
    frynode_rule_verdict(&binary) == super::firewall::RuleVerdict::Admitted
}

/// R9 (H2): update `PARKED_RULE_REASON` only when `HARDENING_EPOCH` has not
/// advanced while a firewall probe was in flight. Prevents a stale pre-Retry
/// probe from re-poisoning `PARKED_RULE_REASON` after hardening just cleared.
pub(crate) fn park_rule_if_epoch_unchanged(
    epoch_before: u64,
    epoch_after: u64,
    line: String,
) -> bool {
    if epoch_after != epoch_before {
        return false;
    }
    *PARKED_RULE_REASON.lock().unwrap() = Some(line);
    true
}

/// D-C5-2: enter the setup state, and on entry publish the banner the text
/// points at. The health check adds a registration or heartbeat shortfall to
/// the line. A funding park or registry wait already in place stays
/// underneath, notice included (D-C5-6 variant C), and applies again once the
/// rule is found.
fn park_for_firewall_rule(verdict: super::firewall::RuleVerdict, epoch_before: u64) {
    if crate::commands::hardening::current_hardening_epoch() != epoch_before {
        return;
    }
    let entering = PARKED_RULE_REASON
        .lock()
        .unwrap()
        .replace(firewall_setup_reason(None))
        .is_none();
    if entering {
        warn!(
            ?verdict,
            "fryDVPN waits for its Windows Firewall rule - frynode is not started without it"
        );
        request_hardening_banner();
    }
}

/// D-C5-2: publish the Security hardening banner. `Automatic`, so the
/// elevation gate refuses it before any prompt: what it leaves is the
/// "hardening" block `get_hardening_status` serves when the window mounts,
/// plus one `elevation-required` event for a window already open.
fn request_hardening_banner() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(install_dir) = exe.parent() else {
        return;
    };
    let frynode_path = install_dir.join("resources").join("frynode.exe");
    let exe_names = ["fry-edge-miner.exe", "frynode.exe"];
    if let Err(skipped) = crate::security_setup::run_hardening_elevated(
        install_dir,
        &exe_names,
        &frynode_path,
        env!("CARGO_PKG_VERSION"),
        crate::elevation_gate::ElevationTrigger::Automatic,
    ) {
        crate::events::emit(
            "elevation-required",
            serde_json::json!({
                "purpose": "hardening",
                "reason": skipped.to_string(),
                "manualCommand": crate::security_setup::manual_hardening_command(install_dir, &exe_names),
            }),
        );
    }
}

/// FAIL-2: the health loop reads the wallet at most every 10th check — 5 min
/// at the supervisor's 30 s interval, which is also frynode's default
/// heartbeat interval — so a funded wallet is seen within that bound.
const WALLET_RECHECK_MAX_SKIP: u32 = 9;

/// FAIL-2 / D-C4-2: what the health loop remembers about the device wallet
/// between reads. Process-global for the same reason as
/// `PARKED_FUNDING_REASON`.
struct WalletWatch {
    /// The node address last measured. Not a secret: the running-node check
    /// needs no credentials fetch, and the mnemonic is never kept.
    address: Option<String>,
    /// D-C4-2: the ONE notice a registered node shows while its wallet cannot
    /// pay the next heartbeat (see `funding_notice`).
    heartbeat_shortfall: Option<String>,
    /// D-C5-6: FEM's last registry box read failed, so it knows nothing about
    /// this node's registration.
    registry_unknown: bool,
    /// Bounded backoff: health checks still to skip before the next read,
    /// and the reads that sized the skip.
    skip: u32,
    reads: u32,
}

impl WalletWatch {
    const fn new() -> Self {
        Self {
            address: None,
            heartbeat_shortfall: None,
            registry_unknown: false,
            skip: 0,
            reads: 0,
        }
    }

    /// A start just read the wallet: re-read after 1, then 2, 4, 8 and at
    /// most every 10 health checks.
    fn restart_backoff(&mut self) {
        self.skip = 0;
        self.reads = 1;
    }

    /// Whether this health check may read the wallet; a skipped check counts
    /// down the backoff instead of reaching algod.
    fn read_due(&mut self) -> bool {
        if self.skip > 0 {
            self.skip -= 1;
            return false;
        }
        self.skip = ((1u32 << self.reads.min(4)) - 1).min(WALLET_RECHECK_MAX_SKIP);
        self.reads += 1;
        true
    }

    /// D-C4-2: logged once per STATE change — entering and leaving the
    /// shortfall — and never per heartbeat or per check.
    fn set_heartbeat_shortfall(&mut self, next: Option<String>) {
        match (&self.heartbeat_shortfall, &next) {
            (None, Some(reason)) => warn!(
                reason = %reason,
                "fryDVPN wallet cannot pay its next heartbeat - showing one funding notice until it is funded"
            ),
            (Some(_), None) => info!("fryDVPN wallet can pay its heartbeats again"),
            _ => {}
        }
        self.heartbeat_shortfall = next;
    }
}

static WALLET_WATCH: Mutex<WalletWatch> = Mutex::new(WalletWatch::new());

/// The prefix every fryDVPN funding message starts with.
///
/// Load-bearing, not decoration: `integrations::awaits_user_action` matches it,
/// which is what makes the supervisor treat "this wallet needs money" as a
/// setup state (RecoveryAction::None) instead of a fault it restarts frynode
/// over every 30 s, and what makes the card render amber "Setup required"
/// instead of a red UNHEALTHY badge.
pub(crate) const FUNDING_MARKER: &str = "Awaiting fryDVPN funding";

/// PURE: the funding instruction the card shows while the device wallet cannot
/// afford registration.
///
/// Reports TOTAL NEEDED against the on-chain `amount` — the number the owner
/// sees in their wallet app. The message this replaces was built from SPENDABLE
/// on both sides, so a user who sent exactly the 0.1 ALGO it asked for was then
/// told he held "0.000 ALGO" (mainnet: amount 100_014, min-balance 100_000,
/// spendable 14). Total needed is the spendable requirement plus the account's
/// own locked minimum, because that minimum has to stay behind after the group
/// settles.
///
/// The gate itself is still `registration_affordability`, so that function and
/// its tests remain the authority on WHETHER to proceed; only the DISPLAY
/// changed.
pub(crate) fn registration_funding_message(
    amount: u64,
    min_balance: u64,
    required_spendable: u64,
    address: &str,
) -> Result<(), String> {
    if registration_affordability(
        spendable_microalgos(amount, min_balance),
        required_spendable,
        address,
    )
    .is_ok()
    {
        return Ok(());
    }
    let total_needed = required_spendable.saturating_add(min_balance);
    let short = total_needed.saturating_sub(amount);
    // Whole 0.001 ALGO, rounded so that sending the figure shown is always
    // enough: the shortfall and the total UP, the holdings DOWN.
    Err(format!(
        "{FUNDING_MARKER} — send {:.3} ALGO to {}, this device's own Fry dVPN node wallet \
         (holds {:.3} ALGO). It needs {:.3} ALGO total for registration fees and minimum \
         balance. Optional: not Fry's wallet or your reward wallet, and not a payment to \
         anyone. To skip, switch Fry dVPN off. Olostep alone earns the full base reward; \
         both add {}.",
        short.div_ceil(1_000) as f64 / 1_000.0,
        address,
        (amount / 1_000) as f64 / 1_000.0,
        total_needed.div_ceil(1_000) as f64 / 1_000.0,
        second_required_boost_text()
    ))
}

#[cfg(test)]
mod dashbugs_b1_node_wallet_copy {
    use super::*;
    const ADDR: &str = "SYNTHNODEWALLETADDRESS";
    // 2026-09-15/09-28 reports: owners did not know whose address the card showed ("this
    // not my wallet"). Mainnet case: exactly 0.1 ALGO sent → amount 100_000 = min-balance.
    fn msg() -> String {
        registration_funding_message(100_000, 100_000, 300_000, ADDR).unwrap_err()
    }
    #[test]
    fn says_it_is_the_devices_own_node_wallet_not_the_reward_wallet() {
        let m = msg();
        assert!(m.contains("own Fry dVPN node wallet"), "{m}");
        assert!(m.contains("not Fry's wallet or your reward wallet"), "{m}");
    }

    #[test]
    fn total_and_shortfall_still_include_the_locked_minimum() {
        let m = msg();
        assert!(
            m.contains("send 0.300 ALGO to SYNTHNODEWALLETADDRESS"),
            "{m}"
        );
        assert!(m.contains("0.400 ALGO total"), "{m}");
        assert!(m.contains("holds 0.100 ALGO"), "{m}");
    }
}

/// What the card says when algod could not be read at all.
///
/// Deliberately quotes NO figure: an unreachable endpoint or an HTML error page
/// must never be rendered as "0.000 ALGO", which would tell a funded owner to
/// send money they have already sent.
pub(crate) fn balance_unreadable_message(detail: &str) -> String {
    format!("{FUNDING_MARKER} — could not read this device's wallet balance ({detail}); retrying on the next check.")
}

/// One heartbeat: frynode's `Heartbeat` is a plain app call at the network
/// minimum fee (registry.go `simpleCall`, no extra fee).
pub(crate) const HEARTBEAT_FEE_MICROALGOS: u64 = ALGORAND_MIN_FEE_MICROALGOS;

/// PURE: the µALGO a wallet is short of its next heartbeat, or `None` when it
/// can pay it — the ONE arithmetic behind both heartbeat texts.
fn heartbeat_shortfall_microalgos(amount: u64, min_balance: u64) -> Option<u64> {
    if spendable_microalgos(amount, min_balance) >= HEARTBEAT_FEE_MICROALGOS {
        return None;
    }
    Some(
        min_balance
            .saturating_add(HEARTBEAT_FEE_MICROALGOS)
            .saturating_sub(amount),
    )
}

/// PURE (D-C4-2): the single notice a REGISTERED node shows while its wallet
/// cannot pay its next heartbeat, or `None` when it can.
///
/// The shortfall is that call's fee plus the account's own minimum, less what
/// it holds — to the µALGO, since a heartbeat is 0.001 ALGO. frynode keeps
/// sending heartbeats on its own cadence; each unaffordable one is rejected
/// on chain and spends nothing.
pub(crate) fn heartbeat_shortfall_message(
    amount: u64,
    min_balance: u64,
    address: &str,
) -> Option<String> {
    let short = heartbeat_shortfall_microalgos(amount, min_balance)?;
    Some(format!(
        "Fry dVPN is running, but this device's own Fry dVPN node wallet cannot pay the {1:.3} ALGO \
         fee of its next heartbeat. To keep it running, send {0:.6} ALGO to {address}. Optional: \
         not Fry's wallet, and not a payment to anyone. To skip, switch Fry dVPN off. Olostep \
         alone earns the full base reward; running both adds {2}.",
        short as f64 / 1_000_000.0,
        HEARTBEAT_FEE_MICROALGOS as f64 / 1_000_000.0,
        second_required_boost_text()
    ))
}

/// PURE (D-C6-1): what a registered node waiting on its firewall rule shows
/// after the setup text while its wallet cannot pay its next heartbeat, or
/// `None` when it can. D-C4-2's figures, in D-C4-2's format.
pub(crate) fn rule_park_heartbeat_suffix(
    amount: u64,
    min_balance: u64,
    address: &str,
) -> Option<String> {
    let short = heartbeat_shortfall_microalgos(amount, min_balance)?;
    Some(format!(
        "This device's own Fry dVPN node wallet also cannot pay the {1:.3} ALGO fee of its next \
         heartbeat. To keep Fry dVPN running — send {0:.6} ALGO to {address}. Optional: not \
         Fry's wallet, and not a payment to anyone. To skip, switch Fry dVPN off. Olostep alone \
         earns the full base reward; running both adds {2}.",
        short as f64 / 1_000_000.0,
        HEARTBEAT_FEE_MICROALGOS as f64 / 1_000_000.0,
        second_required_boost_text()
    ))
}

/// PURE: pull `amount` and `min-balance` out of an algod account response.
/// `None` on anything unparseable — an HTML error page must NEVER read as a
/// zero balance, or the pre-check would block a perfectly funded wallet.
///
/// A response without `min-balance` reads as the protocol floor, never as 0
/// (closeout T4-B4): 0 made an unfunded wallet's heartbeat notice ask for the
/// bare 0.001 ALGO fee, which the chain refuses to leave in an account below
/// its minimum balance.
pub(crate) fn parse_account_balance(body: &str) -> Option<(u64, u64)> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    let amount = v.get("amount")?.as_u64()?;
    let min_balance = v
        .get("min-balance")
        .and_then(|m| m.as_u64())
        .unwrap_or(ALGORAND_ACCOUNT_MIN_BALANCE_MICROALGOS);
    Some((amount, min_balance))
}

/// What the NodeRegistry box says about this node (FAIL-2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Registration {
    Registered,
    Unregistered,
    /// The read failed or proved nothing. NEVER taken as registered where
    /// funds could be spent.
    Unknown(String),
}

/// PURE (FAIL-2): classify algod's answer to the registry-box read — the same
/// read frynode's own `IsRegistered` makes at every start. Registered only on
/// a 200 whose JSON carries the box `value`; unregistered only on algod's own
/// "box not found" 404. Anything else proves nothing.
pub(crate) fn registration_from_box_read(status: u16, body: &str) -> Registration {
    let has_value = || {
        serde_json::from_str::<serde_json::Value>(body)
            .ok()
            .is_some_and(|v| v.get("value").is_some_and(|x| x.is_string()))
    };
    match status {
        200 if has_value() => Registration::Registered,
        404 if body.contains("box not found") => Registration::Unregistered,
        _ => Registration::Unknown(format!("registry box read returned HTTP {status}")),
    }
}

/// What to do about frynode's node identity (BUG 6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum IdentityPlan {
    /// We hold the device's key: pass it, after a balance pre-check.
    UseIdentity { address: String, mnemonic: String },
    /// We do not hold a usable key. Start frynode exactly as before rather
    /// than removing a node that would otherwise run.
    StartWithoutIdentity,
}

/// PURE: decide from what hardwareapi actually returned.
pub(crate) fn identity_plan(address: Option<&str>, mnemonic: Option<&str>) -> IdentityPlan {
    match (
        address.map(str::trim).filter(|a| !a.is_empty()),
        mnemonic.map(str::trim).filter(|m| !m.is_empty()),
    ) {
        (Some(a), Some(m)) => IdentityPlan::UseIdentity {
            address: a.to_string(),
            mnemonic: m.to_string(),
        },
        _ => IdentityPlan::StartWithoutIdentity,
    }
}

/// What a read of the device wallet concluded (B7/B8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FundingState {
    /// Measured, and the wallet can afford the registration group.
    Affordable,
    /// Measured, and it cannot yet. The string is the card's funding
    /// instruction, already carrying `FUNDING_MARKER`.
    Underfunded(String),
    /// Not measurable right now — algod unreachable, or an error page where
    /// JSON was expected — and the registry box could not rule registration
    /// out either. Never a reason to refuse to run a node that would
    /// otherwise serve traffic: frynode's own preflight is what stops an
    /// underfunded submission reaching the chain.
    Unmeasurable(String),
    /// FAIL-2: the registry box shows this node is already registered, so
    /// there is no registration left to pay for and it starts whatever the
    /// balance. Carries D-C4-2's heartbeat shortfall state, if any, and
    /// (D-C6-1) the text a firewall-rule wait appends for that same
    /// shortfall; both come from the one balance read.
    Registered(Option<String>, Option<String>),
    /// D-C5-6 (variant C): measured and short of the registration price, but
    /// the registry box read failed, so whether the node is registered is
    /// unknown. It changes nothing: a running node keeps running, a node not
    /// yet started waits for a read that works, and a park stays as it was.
    RegistrationUnknown,
    /// Fail-open fix: the balance could not be read AND the registry box shows
    /// the node is NOT registered. Starting it would let frynode attempt the
    /// one paid call, registration, at a price nobody checked.
    UnmeasurableUnregistered(String),
}

/// Why a start does not spawn frynode (B7/B8, D-C5-6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StartHold {
    /// Parked with the registration shortfall the wallet was measured at.
    Shortfall(String),
    /// Parked: an unregistered node whose wallet could not be read.
    Unreadable(String),
    /// D-C5-6 (variant C): the registry read failed; wait for one that works.
    AwaitRegistryRead,
}

/// FAIL-2: the time one wallet measurement may spend on algod — the balance
/// read's own 10 s, SHARED with the registry-box read that can follow it.
/// `start_for_user` runs under TOGGLE_STEP_TIMEOUT (60 s), and its worst case
/// was already firewall probe (20 s) + credentials lookup (30 s) + this 10 s;
/// a box read with a budget of its own would push the toggle past its bound.
const ALGOD_READ_BUDGET: Duration = Duration::from_secs(10);

/// PURE (FAIL-12): the algod base URL FEM reads from — `server`, with `port`
/// added when the server string names none.
///
/// frynode is handed the same two values and joins them as `server:port`, so
/// a bare `FRYNODE_ALGOD_SERVER` plus `FRYNODE_ALGOD_PORT` (LocalNet's form)
/// reached frynode's algod while FEM's own read went to the scheme's default
/// port. A server string that already carries a port is used as is, and a
/// port that is not a number is never spliced in.
fn algod_base_url(server: &str, port: &str) -> String {
    let server = server.trim_end_matches('/');
    let authority_start = server.find("://").map_or(0, |i| i + 3);
    let authority_end = server[authority_start..]
        .find('/')
        .map_or(server.len(), |i| authority_start + i);
    // `[::1]` is a bare host; `[::1]:4001` names a port.
    let has_port = server[authority_start..authority_end]
        .rsplit_once(':')
        .is_some_and(|(_, p)| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    match port.trim().parse::<u16>() {
        Ok(port) if !has_port => format!(
            "{}:{port}{}",
            &server[..authority_end],
            &server[authority_end..]
        ),
        _ => server.to_string(),
    }
}

/// PURE (Discord Bug #7): ordered algod base URLs to try for one lookup.
/// Always tries `server` first; appends `fallback` only when provided and
/// distinct from primary.
pub(crate) fn algod_candidate_urls(
    server: &str,
    port: &str,
    fallback: Option<&str>,
) -> Vec<(String, String)> {
    let primary_raw = server.trim().trim_end_matches('/').to_string();
    let primary_url = algod_base_url(&primary_raw, port);
    let mut out = vec![(primary_raw, primary_url.clone())];
    if let Some(fb_raw) = fallback
        .map(|s| s.trim().trim_end_matches('/'))
        .filter(|s| !s.is_empty())
    {
        let fb_url = algod_base_url(fb_raw, "443");
        if fb_url != primary_url {
            out.push((fb_raw.to_string(), fb_url));
        }
    }
    out
}

impl FryVpnIntegration {
    /// FAIL-12: the ONE request builder for every FEM algod read, aimed at the
    /// same server, port and token frynode is started with. The balance read
    /// used the server alone — no port, no token — so a token-protected algod
    /// (LocalNet) answered 401 and the gate saw an unreadable wallet.
    fn algod_get_at(base_url: &str, path: &str, timeout: Duration) -> reqwest::RequestBuilder {
        let url = format!("{base_url}{path}");
        let request = reqwest::Client::new().get(url).timeout(timeout);
        match Self::algod_token().trim() {
            "" => request,
            token => request.header("X-Algo-API-Token", token),
        }
    }

    /// One algod account read, with automatic Nodely fallback when default
    /// `mainnet-api.algonode.cloud` fails DNS/connect or returns a 5xx/HTML page.
    ///
    /// `Err` carries a short reason for the card and never a balance — an HTML
    /// error page or a rate-limit body read as "0" would tell an owner who has
    /// already funded the wallet to send more.
    async fn read_wallet_balance(address: &str) -> Result<(u64, u64), String> {
        let path = format!("/v2/accounts/{address}");
        let candidates = algod_candidate_urls(
            &Self::algod_server(),
            &Self::algod_port(),
            Self::algod_fallback_server().as_deref(),
        );
        let started = std::time::Instant::now();
        let mut last_err = "algod unreachable".to_string();

        for (idx, (raw_server, base_url)) in candidates.iter().enumerate() {
            let remaining = ALGOD_READ_BUDGET.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                break;
            }
            let attempt_timeout = if idx + 1 < candidates.len() {
                remaining.min(ALGOD_READ_BUDGET / 2)
            } else {
                remaining
            };

            match Self::algod_get_at(base_url, &path, attempt_timeout)
                .send()
                .await
            {
                Ok(resp) => {
                    let status = resp.status();
                    match resp.text().await {
                        Ok(body) => {
                            if let Some(balance) = parse_account_balance(&body) {
                                let mut slot = LAST_WORKING_ALGOD_SERVER.lock().unwrap();
                                *slot = (idx > 0).then(|| raw_server.clone());
                                if idx > 0 {
                                    info!(
                                        fallback = raw_server.as_str(),
                                        "fryDVPN algod balance read succeeded via fallback endpoint"
                                    );
                                }
                                return Ok(balance);
                            }
                            last_err = format!("algod returned HTTP {status}");
                            // A 401/403 token error on a custom algod won't be fixed by fallback.
                            if status.as_u16() == 401 {
                                break;
                            }
                            if idx + 1 < candidates.len() {
                                warn!(
                                    primary = raw_server.as_str(),
                                    status = %status,
                                    "Primary algod returned unparseable balance response — trying fallback"
                                );
                            }
                        }
                        Err(e) => {
                            last_err = format!("algod response unreadable: {e}");
                            if idx + 1 < candidates.len() {
                                warn!(
                                    primary = raw_server.as_str(),
                                    error = %e,
                                    "Primary algod response unreadable — trying fallback"
                                );
                            }
                        }
                    }
                }
                Err(e) => {
                    last_err = format!("algod unreachable: {e}");
                    if idx + 1 < candidates.len() {
                        warn!(
                            primary = raw_server.as_str(),
                            error = %e,
                            "Primary algod unreachable (DNS/connect failure) — trying fallback"
                        );
                    }
                }
            }
        }
        Err(last_err)
    }

    /// FAIL-2: one read of this node's NodeRegistry box, through the same
    /// builder (and automatic Nodely fallback) as the balance read. The key is
    /// the node address in algod's `addr:` form. A failure is logged with its
    /// status only, never a body.
    ///
    /// `budget` is what is left of `ALGOD_READ_BUDGET` after the balance read;
    /// with nothing left there is no request and the answer is Unknown.
    async fn read_registration(address: &str, budget: Duration) -> Registration {
        let path = format!(
            "/v2/applications/{}/box?name=addr:{address}",
            Self::registry_app_id()
        );
        let registration = if budget.is_zero() {
            Registration::Unknown("no time left in the algod read budget".to_string())
        } else {
            let candidates = algod_candidate_urls(
                &Self::algod_server(),
                &Self::algod_port(),
                Self::algod_fallback_server().as_deref(),
            );
            let started = std::time::Instant::now();
            let mut last_unknown =
                Registration::Unknown("no time left in the algod read budget".to_string());
            let mut resolved = None;

            for (idx, (raw_server, base_url)) in candidates.iter().enumerate() {
                let remaining = budget.saturating_sub(started.elapsed());
                if remaining.is_zero() {
                    break;
                }
                let attempt_timeout = if idx + 1 < candidates.len() {
                    remaining.min(budget / 2)
                } else {
                    remaining
                };

                let attempt = match Self::algod_get_at(base_url, &path, attempt_timeout)
                    .send()
                    .await
                {
                    Ok(resp) => {
                        let status = resp.status().as_u16();
                        let body = resp.text().await.unwrap_or_default();
                        registration_from_box_read(status, &body)
                    }
                    Err(e) => Registration::Unknown(format!("algod unreachable: {e}")),
                };

                match attempt {
                    Registration::Registered | Registration::Unregistered => {
                        let mut slot = LAST_WORKING_ALGOD_SERVER.lock().unwrap();
                        *slot = (idx > 0).then(|| raw_server.clone());
                        if idx > 0 {
                            info!(
                                fallback = raw_server.as_str(),
                                "fryDVPN registry box read succeeded via fallback endpoint"
                            );
                        }
                        resolved = Some(attempt);
                        break;
                    }
                    Registration::Unknown(detail) => {
                        if idx + 1 < candidates.len() {
                            warn!(
                                primary = raw_server.as_str(),
                                detail = %detail,
                                "Primary algod registry box read failed — trying fallback"
                            );
                        }
                        last_unknown = Registration::Unknown(detail);
                    }
                }
            }
            resolved.unwrap_or(last_unknown)
        };
        if let Registration::Unknown(detail) = &registration {
            warn!(detail = %detail, "Could not read this node's registry box - it is never taken as registered");
        }
        registration
    }

    /// The device's provisioned Algorand identity together with what its wallet
    /// can currently afford (BUG 6, B7, B8).
    ///
    /// `None` when we hold no usable key: frynode then starts exactly as it did
    /// before BUG 6, because refusing to run a node over a wallet we cannot
    /// even identify would remove a node that works.
    ///
    /// Split out from `resolve_funded_identity` because the health loop needs
    /// the funding state on its own, to clear a parked funding card the moment
    /// the wallet is funded — without that, the figure on the card froze at
    /// whatever the one failed toggle measured.
    async fn device_identity_and_funding(&self) -> Option<(String, FundingState)> {
        let miner_key = self.config.get().miner_key?;

        let creds = match crate::api::credentials::lookup(&self.api_client, &miner_key).await {
            Ok(c) => c,
            Err(e) => {
                // A lookup failure must not remove a node that would run.
                warn!(error = %e, "Could not fetch device wallet - starting fryDVPN without it");
                return None;
            }
        };

        match identity_plan(
            creds.algo_address.as_deref(),
            creds.algo_mnemonic.as_deref(),
        ) {
            IdentityPlan::StartWithoutIdentity => {
                info!("No device wallet key available - starting fryDVPN without a node identity");
                None
            }
            IdentityPlan::UseIdentity { address, mnemonic } => {
                // We hold this key, so the balance we measure IS the account
                // frynode will spend from - only now is refusing justified.
                let algod_started = std::time::Instant::now();
                let balance = Self::read_wallet_balance(&address).await;
                let box_budget = ALGOD_READ_BUDGET.saturating_sub(algod_started.elapsed());
                let measured = balance.is_ok();
                let state = match balance {
                    Ok((amount, min_balance)) => match registration_funding_message(
                        amount,
                        min_balance,
                        REGISTRATION_MIN_MICROALGOS,
                        &address,
                    ) {
                        Ok(()) => FundingState::Affordable,
                        // FAIL-2: REGISTRATION_MIN_MICROALGOS prices the
                        // register group, which a registered node never pays
                        // again. Only a positive box read skips it.
                        Err(msg) => match Self::read_registration(&address, box_budget).await {
                            Registration::Registered => {
                                info!("fryDVPN node is already registered on-chain - starting it without the registration funding gate");
                                FundingState::Registered(
                                    heartbeat_shortfall_message(amount, min_balance, &address),
                                    rule_park_heartbeat_suffix(amount, min_balance, &address),
                                )
                            }
                            // D-C5-6 (variant C): a failed read proves nothing,
                            // so it changes nothing.
                            Registration::Unknown(_) => FundingState::RegistrationUnknown,
                            Registration::Unregistered => FundingState::Underfunded(msg),
                        },
                    },
                    Err(detail) => {
                        warn!(
                            detail = %detail,
                            "Could not read the fryDVPN wallet balance"
                        );
                        match Self::read_registration(&address, box_budget).await {
                            Registration::Registered => FundingState::Registered(None, None),
                            Registration::Unregistered => {
                                FundingState::UnmeasurableUnregistered(detail)
                            }
                            Registration::Unknown(_) => FundingState::Unmeasurable(detail),
                        }
                    }
                };
                {
                    // D-C4-2: only a MEASURED balance moves the heartbeat
                    // state; a failed read proves nothing either way.
                    let mut watch = WALLET_WATCH.lock().unwrap();
                    watch.address = Some(address);
                    watch.registry_unknown = matches!(
                        state,
                        FundingState::RegistrationUnknown | FundingState::Unmeasurable(_)
                    );
                    match &state {
                        FundingState::Registered(shortfall, _) if measured => {
                            watch.set_heartbeat_shortfall(shortfall.clone())
                        }
                        FundingState::Affordable => watch.set_heartbeat_shortfall(None),
                        _ => {}
                    }
                }
                Some((mnemonic, state))
            }
        }
    }

    /// The real start. It raises no UAC prompt, whatever started it: the
    /// firewall rule comes only from the Security hardening banner (D-C5-2).
    async fn start_inner(&self) -> Result<()> {
        let binary = Self::binary_path()?;
        let preferred_port = preferred_api_port();
        let preferred_free = tokio::task::spawn_blocking(move || {
            super::port_conflict::probe(preferred_port) == super::port_conflict::PortState::Free
        })
        .await
        .unwrap_or(false);
        let selected_port = if preferred_free || is_frynode_health_endpoint(preferred_port).await {
            Some(preferred_port)
        } else {
            tokio::task::spawn_blocking(move || {
                let fallback_start = preferred_port.saturating_add(1);
                let fallback_max = api_port_fallback_max(preferred_port);
                select_api_port(preferred_port, fallback_start..=fallback_max, |p| {
                    super::port_conflict::probe(p) == super::port_conflict::PortState::Free
                })
            })
            .await
            .ok()
            .flatten()
        };
        let api_port = match selected_port {
            Some(p) => {
                if p != preferred_port {
                    info!(
                        preferred = preferred_port,
                        selected = p,
                        "Preferred frynode API port is occupied — using fallback port"
                    );
                }
                ACTIVE_API_PORT.store(p, Ordering::Relaxed);
                p
            }
            None => {
                let state = tokio::task::spawn_blocking(move || {
                    super::port_conflict::probe(preferred_port)
                })
                .await
                .unwrap_or(super::port_conflict::PortState::Held);
                anyhow::bail!(
                    "{}",
                    super::port_conflict::conflict_reason(&state, preferred_port)
                );
            }
        };

        // Build CLI flags for frynode
        let mut args = vec![
            "-registry-app-id".to_string(),
            Self::registry_app_id(),
            "-fvpn-asa-id".to_string(),
            "2485198745".to_string(),
            "-algod-server".to_string(),
            Self::algod_server(),
            "-algod-port".to_string(),
            Self::algod_port(),
            "-algod-token".to_string(),
            Self::algod_token(),
            "-api-port".to_string(),
            api_port.to_string(),
            "-wg-port".to_string(),
            preferred_wg_port().to_string(),
            "-region".to_string(),
            Self::region(),
            "-capacity-mbps".to_string(),
            Self::capacity_mbps().to_string(),
        ];

        // B11: pin the node identity to a location the storage-root preference
        // cannot move. Without the flag frynode resolves "node-identity"
        // against its working directory, so changing the storage root gave the
        // node a brand new Algorand account.
        let offchain_no_algo = is_offchain_no_algo_mode();
        let base_identity_dir = if offchain_no_algo {
            // R7: isolated off-chain identity directory so previously funded
            // `node-identity/account.txt` balances can NEVER be spent by frynode.
            offchain_node_identity_dir(&super::download::default_partners_base_dir())
        } else {
            let anchored = node_identity_dir(&super::download::default_partners_base_dir());
            let adopted = adopt_identity(
                &super::download::partners_base_dir()
                    .join("fryvpn")
                    .join("node-identity"),
                &anchored,
            );
            if !adopted.is_empty() {
                info!(
                    files = ?adopted,
                    anchored = ?anchored,
                    "Adopted an existing fryDVPN node identity from the configured storage root (the originals were left in place)"
                );
            }
            anchored
        };
        // R23: In multi-instance mode, anchor each instance's frynode identity
        // under its immutable instance config_dir (never movable by storage_dir
        // preference and strictly isolated across sibling instances).
        let identity_dir = match crate::instance::active_instance() {
            Some(inst) => inst
                .paths
                .config_dir
                .join("fryvpn")
                .join(if offchain_no_algo {
                    "node-identity-offchain"
                } else {
                    "node-identity"
                }),
            None => base_identity_dir,
        };
        args.push("-identity-dir".to_string());
        args.push(identity_dir.to_string_lossy().into_owned());

        let funding = if offchain_no_algo {
            // R7: Production off-chain mining requires ZERO user ALGO.
            // Skip algod balance/registry gates completely, never pass a
            // funded device mnemonic (zero chance of user ALGO spend), and
            // stretch frynode's unused on-chain heartbeat timer to 24h.
            *PARKED_FUNDING_REASON.lock().unwrap() = None;
            *AWAITING_REGISTRY_READ.lock().unwrap() = false;
            WALLET_WATCH.lock().unwrap().heartbeat_shortfall = None;
            args.push("-heartbeat-seconds".to_string());
            args.push("86400".to_string());
            Ok(None)
        } else {
            // BUG 6: hand frynode the device's OWN funded account. Without this it
            // generated a fresh 0-ALGO identity and RegisterNode failed with an
            // overspend the user could do nothing about.
            let res = self.resolve_funded_identity().await;
            // Discord Bug #7: if default algonode failed DNS and Nodely fallback
            // answered during the wallet read, steer frynode to Nodely as well.
            if let Some(pos) = args.iter().position(|a| a == "-algod-server") {
                if let Some(val) = args.get_mut(pos + 1) {
                    *val = Self::algod_server_for_frynode();
                }
            }
            // FAIL-2: that was a fresh wallet read; the health loop's backoff
            // counts from it.
            WALLET_WATCH.lock().unwrap().restart_backoff();
            res
        };

        // D-C5-2: frynode is never spawned while Windows Firewall has no rule
        // letting it accept connections; spawning it anyway is what showed the
        // Windows Security Alert. The check only reads the rule, and it runs
        // after the wallet read (which can take ~40 s), right before the spawn.
        // Offloaded: it blocks for up to PROBE_TIMEOUT, the slot the old
        // per-start rule step held in the toggle's 60 s bound.
        let rule_epoch_before = crate::commands::hardening::current_hardening_epoch();
        let rule_binary = binary.clone();
        let rule = tokio::task::spawn_blocking(move || frynode_rule_verdict(&rule_binary))
            .await
            .unwrap_or(super::firewall::RuleVerdict::Unreadable);
        if rule != super::firewall::RuleVerdict::Admitted {
            // R9 (H2): if hardening cleared while our firewall probe was in
            // flight, do NOT re-park or re-publish the hardening banner.
            if crate::commands::hardening::current_hardening_epoch() != rule_epoch_before {
                info!("Hardening cleared while fryDVPN rule probe was in flight — skipping stale park");
                return Ok(());
            }
            // The rule gates spawning only: a node already running keeps running.
            let running = {
                let mut sup = self.supervisor.lock().unwrap();
                matches!(sup.get_status("fryvpn"), HealthStatus::Healthy)
            };
            if !running {
                // Off the async task: entering asks the elevation gate for the
                // hardening banner.
                let _ = tokio::task::spawn_blocking(move || {
                    park_for_firewall_rule(rule, rule_epoch_before)
                })
                .await;
            }
            return Ok(());
        }
        let mnemonic = match funding {
            Ok(m) => {
                *PARKED_FUNDING_REASON.lock().unwrap() = None;
                *AWAITING_REGISTRY_READ.lock().unwrap() = false;
                m
            }
            // D-C5-6 (variant C): nothing is known about the registration, so
            // nothing changes. A running node keeps running and a park keeps
            // its notice; a node not yet started waits, and `health_check`
            // re-reads on the backoff until a read works.
            Err(StartHold::AwaitRegistryRead) => {
                let running = {
                    let mut sup = self.supervisor.lock().unwrap();
                    matches!(sup.get_status("fryvpn"), HealthStatus::Healthy)
                };
                if !running && PARKED_FUNDING_REASON.lock().unwrap().is_none() {
                    info!("fryDVPN waits for a registry read that works before it starts");
                    *AWAITING_REGISTRY_READ.lock().unwrap() = true;
                }
                return Ok(());
            }
            // B7/B8: an unaffordable wallet is a SETUP state, not a start
            // failure. Bailing here returned from `toggle_integration` BEFORE
            // `set_enabled`, so the toggle flipped itself back off, the health
            // loop short-circuited to Stopped while disabled, and the balance
            // was never read again — the funding figure froze at whatever that
            // one failed toggle measured and the owner had to keep toggling.
            // Park the instruction and succeed WITHOUT spawning frynode:
            // nothing is submitted on chain, the integration stays enabled, and
            // `health_check` re-reads the wallet, on a bounded backoff, until it
            // is funded.
            Err(StartHold::Shortfall(reason) | StartHold::Unreadable(reason)) => {
                warn!(
                    reason = %reason,
                    "fryDVPN registration deferred until the device wallet is funded"
                );
                *PARKED_FUNDING_REASON.lock().unwrap() = Some(reason);
                *AWAITING_REGISTRY_READ.lock().unwrap() = false;
                return Ok(());
            }
        };

        {
            let mut sup = self.supervisor.lock().unwrap();
            let arg_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
            // The mnemonic goes in the ENVIRONMENT, never in argv — argv is
            // readable by any process via tasklist/WMI.
            let env: Vec<(&str, &str)> = match mnemonic.as_deref() {
                Some(m) => vec![("NODE_MNEMONIC", m)],
                None => Vec::new(),
            };
            sup.start_integration_with_env("fryvpn", &binary, &arg_refs, &env)
                .map_err(|e| anyhow::anyhow!("Failed to spawn frynode: {}", e))?;
        }

        info!("Fry dVPN started with CLI flags");
        Ok(())
    }

    /// Fetch the device's provisioned Algorand identity and confirm it can
    /// actually afford the on-chain registration (BUG 6).
    ///
    /// Returns the mnemonic to hand frynode. Any park carries a user-facing
    /// sentence, never a raw chain error.
    async fn resolve_funded_identity(&self) -> Result<Option<String>, StartHold> {
        match self.device_identity_and_funding().await {
            None => Ok(None),
            Some((_, FundingState::Underfunded(msg))) => Err(StartHold::Shortfall(msg)),
            // Fail-open fix: an unregistered node whose wallet cannot be read
            // is not spawned, so frynode cannot register at an unchecked price.
            Some((_, FundingState::UnmeasurableUnregistered(detail))) => {
                Err(StartHold::Unreadable(balance_unreadable_message(&detail)))
            }
            Some((_, FundingState::RegistrationUnknown)) => Err(StartHold::AwaitRegistryRead),
            Some((mnemonic, _)) => Ok(Some(mnemonic)),
        }
    }
}

#[async_trait]
impl Integration for FryVpnIntegration {
    fn id(&self) -> &str {
        "fryvpn"
    }

    fn display_name(&self) -> &str {
        "Fry dVPN"
    }

    fn check_requirements(&self) -> Result<(), String> {
        super::platform_matrix::check_host_support(self.id())
    }

    async fn install(&self) -> Result<()> {
        // Nothing to download — frynode ships with the app. Verify it is really
        // there rather than reporting success and failing later at start().
        let binary = Self::binary_path()?;
        let path = std::path::Path::new(&binary);
        if path.is_absolute() && !path.exists() {
            anyhow::bail!("frynode not found at {}", path.display());
        }
        info!(binary = %binary, "Fry dVPN binary found");
        Ok(())
    }

    async fn start(&self) -> Result<()> {
        self.start_inner().await
    }

    /// D-C5-2: a click raises no UAC prompt either. The firewall rule comes
    /// only from the Security hardening banner's Retry.
    async fn start_for_user(&self) -> Result<()> {
        self.start_inner().await
    }

    async fn stop(&self) -> Result<()> {
        // A parked funding instruction describes a start that never happened;
        // drop it so re-enabling measures the wallet again rather than showing
        // a stale figure.
        *PARKED_FUNDING_REASON.lock().unwrap() = None;
        *AWAITING_REGISTRY_READ.lock().unwrap() = false;
        *PARKED_RULE_REASON.lock().unwrap() = None;
        // FAIL-2: nor does anything learned about the wallet survive a stop.
        *WALLET_WATCH.lock().unwrap() = WalletWatch::new();
        *LAST_WORKING_ALGOD_SERVER.lock().unwrap() = None;
        {
            let mut sup = self.supervisor.lock().unwrap();
            sup.stop_integration("fryvpn")
                .map_err(|e| anyhow::anyhow!("Failed to stop frynode: {}", e))?;
        }
        ACTIVE_API_PORT.store(0, Ordering::Relaxed);
        info!("Fry dVPN stopped");
        Ok(())
    }

    /// B9: a user disabling fryDVPN should DEREGISTER the node, not strand its
    /// record and the 200_000 µALGO box MBR behind it on chain. FEM's only stop
    /// was a hard kill, and on Windows a kill delivers no signal at all, so
    /// frynode's shutdown path was unreachable however long FEM waited.
    ///
    /// Ask over loopback, give it a short budget to exit, then fall through to
    /// the hard stop unconditionally — a node that will not exit must still be
    /// stopped. Deliberately NOT inside `stop()`: the supervisor's restart path
    /// keeps calling `stop()`, so a restart storm still costs zero on-chain
    /// fees and leaves the registration in place.
    async fn stop_for_disable(&self) -> Result<()> {
        if request_graceful_shutdown(active_api_port(), Duration::from_secs(3)).await {
            for _ in 0..20 {
                tokio::time::sleep(Duration::from_millis(500)).await;
                let alive = {
                    let mut sup = self.supervisor.lock().unwrap();
                    matches!(sup.get_status("fryvpn"), HealthStatus::Healthy)
                };
                if !alive {
                    break;
                }
            }
        }
        self.stop().await
    }

    async fn health_check(&self) -> HealthStatus {
        // D-C5-2: re-check the rule on every tick. The tick that finds it
        // falls through to the not-running branch below, which arms the
        // supervisor's ordinary restart, and `start()` spawns frynode.
        let offchain_no_algo = is_offchain_no_algo_mode();
        let rule_parked = PARKED_RULE_REASON.lock().unwrap().clone();
        if let Some(reason) = rule_parked {
            let Ok(binary) = Self::binary_path() else {
                return HealthStatus::Unhealthy(reason);
            };
            let rule_epoch_before = crate::commands::hardening::current_hardening_epoch();
            let rule = tokio::task::spawn_blocking(move || frynode_rule_verdict(&binary))
                .await
                .unwrap_or(super::firewall::RuleVerdict::Unreadable);
            if rule != super::firewall::RuleVerdict::Admitted {
                let rule_epoch_after = crate::commands::hardening::current_hardening_epoch();
                if rule_epoch_after != rule_epoch_before {
                    return HealthStatus::Starting;
                }
                if offchain_no_algo {
                    let line = firewall_setup_reason(None);
                    if !park_rule_if_epoch_unchanged(
                        rule_epoch_before,
                        crate::commands::hardening::current_hardening_epoch(),
                        line.clone(),
                    ) {
                        return HealthStatus::Starting;
                    }
                    return HealthStatus::Unhealthy(line);
                }
                // An unregistered node short of the registration price shows
                // that shortfall after the setup text; a registered node that
                // cannot pay its next heartbeat shows D-C6-1's heartbeat text,
                // from this check's own read. The start just reset the
                // backoff, so the first check reads the wallet, and later ones
                // re-read it on the backoff (B7/B8: a figure on the card never
                // freezes).
                if !WALLET_WATCH.lock().unwrap().read_due() {
                    return HealthStatus::Unhealthy(reason);
                }
                let shortfall = match self.device_identity_and_funding().await {
                    Some((_, FundingState::Underfunded(msg))) => Some(msg),
                    Some((_, FundingState::Registered(_, heartbeat))) => heartbeat,
                    _ => None,
                };
                let line = firewall_setup_reason(shortfall);
                if !park_rule_if_epoch_unchanged(
                    rule_epoch_before,
                    crate::commands::hardening::current_hardening_epoch(),
                    line.clone(),
                ) {
                    return HealthStatus::Starting;
                }
                return HealthStatus::Unhealthy(line);
            }
            *PARKED_RULE_REASON.lock().unwrap() = None;
            let unpark_spawned = crate::commands::hardening::on_firewall_rule_admitted();
            info!("The Windows Firewall rule for frynode is in place - starting fryDVPN");
            if unpark_spawned
                && (offchain_no_algo
                    || (PARKED_FUNDING_REASON.lock().unwrap().is_none()
                        && !*AWAITING_REGISTRY_READ.lock().unwrap()))
            {
                return HealthStatus::Starting;
            }
        } else {
            // R9: even when not rule-parked, if the hardening banner is still
            // held in elevation_gate (e.g. user ran manual PowerShell externally),
            // auto-clear it on the 30s health loop once rules are verified Admitted.
            #[cfg(target_os = "windows")]
            if crate::elevation_gate::blocked_reasons().contains_key("hardening") {
                if let Ok(binary) = Self::binary_path() {
                    let rule = tokio::task::spawn_blocking(move || frynode_rule_verdict(&binary))
                        .await
                        .unwrap_or(super::firewall::RuleVerdict::Unreadable);
                    if rule == super::firewall::RuleVerdict::Admitted {
                        crate::commands::hardening::on_firewall_rule_admitted();
                    }
                }
            }
        }

        // D-C5-6 (variant C): a node that has not started waits for a registry
        // read that works. Unknown, never a restart and never a notice: nothing
        // is wrong with the node, and nothing is known about its registration.
        if !offchain_no_algo && *AWAITING_REGISTRY_READ.lock().unwrap() {
            if !WALLET_WATCH.lock().unwrap().read_due() {
                return HealthStatus::Unknown;
            }
            let park = match self.device_identity_and_funding().await {
                Some((_, FundingState::RegistrationUnknown | FundingState::Unmeasurable(_))) => {
                    return HealthStatus::Unknown
                }
                Some((_, FundingState::Underfunded(msg))) => Some(msg),
                Some((_, FundingState::UnmeasurableUnregistered(detail))) => {
                    Some(balance_unreadable_message(&detail))
                }
                // Registered, affordable, or no key to measure: the
                // not-running branch below arms the supervisor's restart.
                _ => None,
            };
            *AWAITING_REGISTRY_READ.lock().unwrap() = false;
            if let Some(msg) = park {
                *PARKED_FUNDING_REASON.lock().unwrap() = Some(msg.clone());
                return HealthStatus::Unhealthy(msg);
            }
        }

        // B7/B8: while a funding instruction is parked, frynode was never
        // spawned, so re-read the wallet instead of reporting a dead process.
        // This is what makes "registers automatically on the next check" true:
        // the moment the wallet is funded the park clears, the not-running
        // branch below arms the supervisor's existing restart, and `start()`
        // re-runs against a wallet that can pay — with no user toggling.
        let parked = if offchain_no_algo {
            None
        } else {
            PARKED_FUNDING_REASON.lock().unwrap().clone()
        };
        if let Some(reason) = parked {
            // FAIL-2: re-read on a bounded backoff, not on every check; in
            // between, the card keeps the last verdict.
            if !WALLET_WATCH.lock().unwrap().read_due() {
                return HealthStatus::Unhealthy(reason);
            }
            match self.device_identity_and_funding().await {
                Some((_, FundingState::Underfunded(msg))) => {
                    *PARKED_FUNDING_REASON.lock().unwrap() = Some(msg.clone());
                    return HealthStatus::Unhealthy(msg);
                }
                // D-C5-6 (variant C): a failed registry read changes nothing;
                // the park keeps its notice exactly as it was.
                Some((_, FundingState::RegistrationUnknown)) => {
                    return HealthStatus::Unhealthy(reason);
                }
                // Keep the park rather than churning frynode while algod is
                // unreadable, and never quote a balance we could not measure.
                Some((
                    _,
                    FundingState::Unmeasurable(detail)
                    | FundingState::UnmeasurableUnregistered(detail),
                )) => {
                    let msg = balance_unreadable_message(&detail);
                    *PARKED_FUNDING_REASON.lock().unwrap() = Some(msg.clone());
                    return HealthStatus::Unhealthy(msg);
                }
                // Affordable now, registered after all, or we no longer hold
                // a key to measure.
                _ => *PARKED_FUNDING_REASON.lock().unwrap() = None,
            }
        }

        // Check process alive first
        let process_alive = {
            let mut sup = self.supervisor.lock().unwrap();
            matches!(sup.get_status("fryvpn"), HealthStatus::Healthy)
        };

        if !process_alive {
            // B10: before blaming frynode, find out whether anything else is
            // holding its API port. If another program holds the preferred
            // port, check if a fallback port in 8089..=8120 is free so the
            // supervisor can restart onto it rather than parking permanently.
            let port = active_api_port();
            match super::port_conflict::probe(port) {
                super::port_conflict::PortState::Free => {}
                super::port_conflict::PortState::HeldBy { pid, ref image }
                    if image.eq_ignore_ascii_case("frynode.exe") =>
                {
                    warn!(
                        pid,
                        "An untracked frynode holds the dVPN API port — clearing it"
                    );
                    #[cfg(target_os = "windows")]
                    {
                        use crate::supervisor::platform::BoundedOutput;
                        let _ = crate::supervisor::platform::command("taskkill")
                            .args(["/PID", &pid.to_string(), "/T", "/F"])
                            .output_bounded(Duration::from_secs(3));
                    }
                }
                ref state => {
                    let preferred = preferred_api_port();
                    let fallback_max = api_port_fallback_max(preferred);
                    let fallback_free = select_api_port(
                        preferred,
                        preferred.saturating_add(1)..=fallback_max,
                        |p| super::port_conflict::probe(p) == super::port_conflict::PortState::Free,
                    );
                    if fallback_free.is_none() {
                        return HealthStatus::Unhealthy(super::port_conflict::conflict_reason(
                            state, port,
                        ));
                    }
                }
            }

            // BUG 6: say why instead of a bare Stopped (see
            // `process_not_running_reason`). B9: and never quote frynode's own
            // shutdown sequence as the failure.
            let stderr_path = self.log_dir.join("fryvpn").join("fryvpn_stderr.log");
            let stderr_content = tokio::fs::read_to_string(&stderr_path)
                .await
                .unwrap_or_default();
            return HealthStatus::Unhealthy(not_running_reason_from_stderr(&stderr_content));
        }

        // F5: the frynode HTTP endpoint and its on-chain registration both settle
        // a beat after the process starts, so a single probe races the warm-up
        // and flips the card to Unhealthy — arming a needless restart. Retry a
        // few times and only surface the last failure if none succeed.
        let mut last = HealthStatus::Unhealthy("dVPN health check pending".to_string());
        for attempt in 0..3u32 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            match probe_health_once(active_api_port()).await {
                // D-C4-2: a registered node's health is frynode's own; the
                // wallet only ever moves the UI notice.
                HealthStatus::Healthy => {
                    if !offchain_no_algo {
                        refresh_funding_notice().await;
                    }
                    return HealthStatus::Healthy;
                }
                other => last = other,
            }
        }
        // D-C5-6: while FEM's own registry read is Unknown, frynode reporting
        // itself unregistered proves nothing either (its own read fails the
        // same way): Unknown, never a restart. The registry is re-read on the
        // wallet backoff, and the first read that resolves ends the Unknown;
        // from then on the ordinary verdict applies.
        if last == HealthStatus::Unhealthy(NOT_REGISTERED_REASON.to_string()) {
            let pending = {
                let mut watch = WALLET_WATCH.lock().unwrap();
                match watch.address.clone() {
                    Some(address) if watch.registry_unknown => Some((address, watch.read_due())),
                    _ => None,
                }
            };
            if let Some((address, due)) = pending {
                if !due {
                    return HealthStatus::Unknown;
                }
                match Self::read_registration(&address, ALGOD_READ_BUDGET).await {
                    Registration::Unknown(_) => return HealthStatus::Unknown,
                    _ => WALLET_WATCH.lock().unwrap().registry_unknown = false,
                }
            }
        }
        last
    }

    async fn check_update(&self) -> Result<Option<String>> {
        // No built-in update mechanism
        Ok(None)
    }

    fn installed_version(&self) -> Option<String> {
        if Self::binary_path().is_ok() {
            Some(FRYNODE_VERSION.to_string())
        } else {
            None
        }
    }

    fn collect_poc_data(&self) -> PocGateData {
        let status = {
            let mut sup = self.supervisor.lock().unwrap();
            sup.get_status("fryvpn")
        };
        PocGateData {
            poa: matches!(status, HealthStatus::Healthy),
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// FIX 5: tests that mutate process-global environment variables must not
    /// run concurrently. `cargo test` runs tests as threads in ONE process, so
    /// a `set_var`/`remove_var` in one test is immediately visible to every
    /// other. Reproduced before this fix: 1 failure in 10 consecutive parallel
    /// full-suite runs (`region_honours_the_env_override`).
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Holds `ENV_LOCK` and restores the variable's ORIGINAL value on drop.
    ///
    /// The restore lives in `Drop`, not at the end of the test body, so a
    /// panic mid-test cannot leak a mutated variable into the next test.
    struct EnvGuard {
        key: &'static str,
        prev: Option<String>,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl EnvGuard {
        fn acquire(key: &'static str) -> Self {
            // A panicking test poisons the mutex; recover the guard rather
            // than cascading one real failure into unrelated ones.
            let lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            Self {
                key,
                prev: std::env::var(key).ok(),
                _lock: lock,
            }
        }

        fn set(&self, value: &str) {
            std::env::set_var(self.key, value);
        }

        fn unset(&self) {
            std::env::remove_var(self.key);
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match &self.prev {
                Some(v) => std::env::set_var(self.key, v),
                None => std::env::remove_var(self.key),
            }
        }
    }

    #[test]
    fn test_fryvpn_id() {
        let integration = FryVpnIntegration {
            config: Arc::new(crate::config::store::ConfigStore::new(
                std::path::PathBuf::from("/tmp"),
                None,
            )),
            // BUG 6: field added so fryvpn can fetch the device's provisioned
            // Algorand identity. Fixture value only — these two tests assert on
            // id()/display_name() and never touch the client. No assertion changed.
            api_client: Arc::new(crate::api::client::ApiClient::new(
                "http://127.0.0.1:1".to_string(),
                String::new(),
            )),
            supervisor: Arc::new(Mutex::new(crate::supervisor::Supervisor::new(
                std::path::PathBuf::from("/tmp"),
            ))),
            log_dir: std::path::PathBuf::from("/tmp"),
        };
        assert_eq!(integration.id(), "fryvpn");
    }

    #[test]
    fn test_fryvpn_display_name() {
        let integration = FryVpnIntegration {
            config: Arc::new(crate::config::store::ConfigStore::new(
                std::path::PathBuf::from("/tmp"),
                None,
            )),
            // BUG 6: field added so fryvpn can fetch the device's provisioned
            // Algorand identity. Fixture value only — these two tests assert on
            // id()/display_name() and never touch the client. No assertion changed.
            api_client: Arc::new(crate::api::client::ApiClient::new(
                "http://127.0.0.1:1".to_string(),
                String::new(),
            )),
            supervisor: Arc::new(Mutex::new(crate::supervisor::Supervisor::new(
                std::path::PathBuf::from("/tmp"),
            ))),
            log_dir: std::path::PathBuf::from("/tmp"),
        };
        assert_eq!(integration.display_name(), "Fry dVPN");
    }

    #[test]
    fn test_fryvpn_binary_not_found() {
        // Suppress FRYNODE_BIN and ensure "notareal_frynode" isn't on PATH
        std::env::remove_var("FRYNODE_BIN");
        // This test will fail if frynode is somehow on PATH, which is expected
        // since we're testing the error path
        // In CI, this should pass
        let _ = FryVpnIntegration::binary_path();
        // We can't easily assert the error without a more complex setup,
        // so we just verify the function runs
    }

    #[test]
    fn env_override_wins_over_the_bundled_resource() {
        let resolved = FryVpnIntegration::resolve_binary(
            Some("D:/custom/frynode.exe".to_string()),
            Some(PathBuf::from("C:/app/resources/frynode.exe")),
        );
        assert_eq!(resolved, "D:/custom/frynode.exe");
    }

    #[test]
    fn resolves_to_the_bundled_resource_when_no_override() {
        // The shipped bug: this returned the bare name, so Command::new searched
        // %PATH%, found nothing, and start() failed with "program not found"
        // even though the binary sits next to the executable.
        let resolved = FryVpnIntegration::resolve_binary(
            None,
            Some(PathBuf::from("C:/app/resources/frynode.exe")),
        );
        assert!(resolved.ends_with("frynode.exe"), "{resolved}");
        assert!(
            resolved.contains("resources"),
            "must be the full resource path: {resolved}"
        );
    }

    #[test]
    fn blank_override_is_ignored() {
        let resolved = FryVpnIntegration::resolve_binary(
            Some("   ".to_string()),
            Some(PathBuf::from("C:/app/resources/frynode.exe")),
        );
        assert!(resolved.contains("resources"), "{resolved}");
    }

    #[test]
    fn region_defaults_when_unset_and_is_never_empty() {
        // frynode exits with "failed to load config: REGION is required" if this
        // is missing, which is what kept the binary from staying up.
        let env = EnvGuard::acquire("FRYNODE_REGION");
        env.unset();
        assert_eq!(FryVpnIntegration::region(), "us");
    }

    #[test]
    fn region_honours_the_env_override() {
        let env = EnvGuard::acquire("FRYNODE_REGION");
        env.set("eu-west");
        assert_eq!(FryVpnIntegration::region(), "eu-west");
        env.set("   ");
        assert_eq!(
            FryVpnIntegration::region(),
            "us",
            "blank override must fall back"
        );
    }

    /// FIX 5: the guard must restore the ORIGINAL value even when the test
    /// holding it panics. A cleanup line at the end of a test body cannot do
    /// this, which is why the restore lives in `Drop`.
    ///
    /// NOTE: `EnvGuard` is NOT re-entrant — it holds a plain `Mutex`, so
    /// acquiring it twice on one thread deadlocks. This test therefore seeds
    /// the variable directly and takes the guard exactly once, inside the
    /// panicking closure.
    #[test]
    fn the_env_guard_restores_the_original_value_even_after_a_panic() {
        const KEY: &str = "FEM_ENVGUARD_PROBE";
        std::env::set_var(KEY, "original");

        let panicked = std::panic::catch_unwind(|| {
            let inner = EnvGuard::acquire(KEY);
            inner.set("clobbered");
            panic!("simulated test failure while holding the guard");
        });
        assert!(panicked.is_err(), "the inner closure must have panicked");

        assert_eq!(
            std::env::var(KEY).ok().as_deref(),
            Some("original"),
            "Drop must restore the pre-guard value even when the test panicked"
        );

        std::env::remove_var(KEY);
        let absent = std::panic::catch_unwind(|| {
            let inner = EnvGuard::acquire(KEY);
            inner.set("temporary");
            panic!("panic with no prior value");
        });
        assert!(absent.is_err());
        assert!(
            std::env::var(KEY).is_err(),
            "a variable that did not exist before the guard must be unset again"
        );
    }

    #[test]
    fn capacity_is_always_positive() {
        // frynode rejects 0 outright: "CAPACITY_MBPS is required (must be > 0)".
        let env = EnvGuard::acquire("FRYNODE_CAPACITY_MBPS");
        env.unset();
        assert!(FryVpnIntegration::capacity_mbps() > 0);

        env.set("250");
        assert_eq!(FryVpnIntegration::capacity_mbps(), 250);

        for bad in ["0", "-5", "abc", ""] {
            env.set(bad);
            assert!(
                FryVpnIntegration::capacity_mbps() > 0,
                "override {bad:?} must not produce a zero capacity"
            );
        }
    }

    #[test]
    fn falls_back_to_the_bare_name_when_no_resource_is_present() {
        // Keeps a PATH-installed frynode working.
        let resolved = FryVpnIntegration::resolve_binary(None, None);
        assert_eq!(resolved, FryVpnIntegration::binary_name());
    }

    /// BUG 6: "Fry dVPN card 'STARTING' forever, dashboard 'Unhealthy', no
    /// reason" — a not-running process must always carry a reason.
    #[test]
    fn a_dead_process_with_no_log_output_still_gets_a_concrete_reason() {
        let reason = process_not_running_reason("");
        assert_eq!(reason, "frynode process is not running");
    }

    #[test]
    fn a_dead_process_with_log_output_includes_it_in_the_reason() {
        let reason = process_not_running_reason("failed to load config: REGION is required");
        assert!(
            reason.contains("frynode process is not running"),
            "{reason}"
        );
        assert!(reason.contains("REGION is required"), "{reason}");
    }

    #[test]
    fn the_firewall_rule_name_is_dedicated_to_frynode() {
        assert_eq!(FRYNODE_RULE_NAME, "FEM-FryNode");
        assert_ne!(
            FRYNODE_RULE_NAME,
            super::super::firewall::OLOSTEP_RULE_NAME,
            "must not collide with Olostep's rule"
        );
    }

    /// B8: the registration path was pinned to mainnet in two independent
    /// literals, so it could not be exercised against LocalNet at all and a
    /// throttled endpoint could not be redirected without a rebuild. These
    /// live in `mod tests` rather than a module of their own because they
    /// mutate process-global environment and must share `ENV_LOCK` with the
    /// other env tests.
    #[test]
    fn the_algod_endpoint_defaults_to_mainnet_and_honours_the_override() {
        let g = EnvGuard::acquire("FRYNODE_ALGOD_SERVER");
        g.unset();
        assert_eq!(
            FryVpnIntegration::algod_server(),
            "https://mainnet-api.algonode.cloud"
        );
        g.set("http://127.0.0.1:4001");
        assert_eq!(FryVpnIntegration::algod_server(), "http://127.0.0.1:4001");
        g.set("   ");
        assert_eq!(
            FryVpnIntegration::algod_server(),
            "https://mainnet-api.algonode.cloud",
            "a blank override must fall back, never produce an empty URL"
        );
    }

    #[test]
    fn the_registry_app_id_defaults_to_mainnet_and_honours_the_override() {
        let g = EnvGuard::acquire("FRYNODE_REGISTRY_APP_ID");
        g.unset();
        assert_eq!(FryVpnIntegration::registry_app_id(), "3636586918");
        g.set("1011");
        assert_eq!(FryVpnIntegration::registry_app_id(), "1011");
    }

    #[test]
    fn the_algod_port_defaults_to_https_and_honours_the_override() {
        let g = EnvGuard::acquire("FRYNODE_ALGOD_PORT");
        g.unset();
        assert_eq!(FryVpnIntegration::algod_port(), "443");
        g.set("4001");
        assert_eq!(FryVpnIntegration::algod_port(), "4001");
    }
}

/// BUG 6 (minerman): fryDVPN on-chain registration fails — wallet Z2HCY…GTMKI
/// has 0 ALGO, so `RegisterNode` is rejected with an overspend error and the
/// card shows "dVPN not registered on-chain" with no way to act on it.
///
/// Root cause: FEM passed frynode no node identity at all, so frynode
/// generated a FRESH Algorand account with a zero balance and immediately
/// tried to pay a transaction fee from it. FEM already holds the device's
/// provisioned credentials (`CredentialInfo.algo_address` / `.algo_mnemonic`)
/// — Diiisco consumes exactly these — but `FryVpnIntegration` had no
/// `api_client` to fetch them with.
#[cfg(test)]
mod bug6_balance_tests {
    use super::*;

    #[test]
    fn a_zero_balance_wallet_is_refused_before_any_transaction_is_attempted() {
        let err = registration_affordability(0, 100_000, "Z2HCYEXAMPLEADDRESS")
            .expect_err("0 ALGO must not proceed to an on-chain call");
        assert!(
            err.contains("Z2HCYEXAMPLEADDRESS"),
            "the user must be told WHICH wallet: {err}"
        );
        assert!(
            err.contains("ALGO"),
            "the user must be told what to add: {err}"
        );
        assert!(
            !err.to_lowercase().contains("overspend"),
            "must not surface the raw blockchain error: {err}"
        );
    }

    #[test]
    fn a_funded_wallet_proceeds() {
        assert_eq!(registration_affordability(500_000, 100_000, "ADDR"), Ok(()));
        // Exactly at the threshold is fine.
        assert_eq!(registration_affordability(100_000, 100_000, "ADDR"), Ok(()));
    }

    /// The shortfall must be quantified, not just "insufficient" — the user
    /// needs to know how much to send.
    #[test]
    fn the_message_quantifies_the_shortfall_in_whole_algo() {
        let err = registration_affordability(25_000, 100_000, "ADDR").unwrap_err();
        assert!(
            err.contains("0.075"),
            "shortfall in ALGO must be explicit: {err}"
        );
    }

    /// Balance parsing must come from the real algod account shape.
    #[test]
    fn the_spendable_balance_excludes_the_locked_minimum() {
        // algod reports total `amount` and the locked `min-balance`.
        assert_eq!(spendable_microalgos(300_000, 200_000), 100_000);
        // A wallet below its own minimum has nothing spendable, never negative.
        assert_eq!(spendable_microalgos(100_000, 200_000), 0);
    }

    #[test]
    fn a_real_algod_account_response_parses() {
        let body = r#"{"address":"ABC","amount":1234567,"min-balance":100000,"round":12345}"#;
        assert_eq!(parse_account_balance(body), Some((1_234_567, 100_000)));
    }

    #[test]
    fn an_unparseable_algod_response_is_not_treated_as_zero() {
        assert_eq!(parse_account_balance("<html>502 Bad Gateway</html>"), None);
        assert_eq!(parse_account_balance(""), None);
    }
}

/// BUG 6 follow-up, found by the LIVE CANARY and not by the unit tests.
///
/// The first cut refused to start frynode whenever the device's mnemonic was
/// unavailable. On a real device (algo_address present, algo_mnemonic absent --
/// hardwareapi only returns the mnemonic when its encrypted blob decrypts) that
/// is a REGRESSION: before the change frynode still ran and served traffic, it
/// just failed the on-chain registration. Refusing to start removes a working
/// node in order to fix a registration problem.
#[cfg(test)]
mod bug6_identity_fallback_tests {
    use super::*;

    #[test]
    fn a_missing_mnemonic_falls_back_instead_of_blocking_the_node() {
        assert_eq!(
            identity_plan(Some("ZWWFC7ADDR"), None),
            IdentityPlan::StartWithoutIdentity
        );
        assert_eq!(
            identity_plan(None, None),
            IdentityPlan::StartWithoutIdentity
        );
    }

    #[test]
    fn a_usable_mnemonic_is_passed_through() {
        let m = "word ".repeat(25);
        let m = m.trim();
        assert_eq!(
            identity_plan(Some("ADDR"), Some(m)),
            IdentityPlan::UseIdentity {
                address: "ADDR".to_string(),
                mnemonic: m.to_string(),
            }
        );
    }

    #[test]
    fn a_blank_mnemonic_is_treated_as_absent() {
        assert_eq!(
            identity_plan(Some("ADDR"), Some("   ")),
            IdentityPlan::StartWithoutIdentity
        );
    }

    /// The whole point: an underfunded wallet is only ever REFUSED when we
    /// actually hold that wallet's key, because only then is the balance we
    /// measured the account frynode will really spend from.
    #[test]
    fn refusal_requires_actually_holding_the_identity() {
        assert!(
            !matches!(
                identity_plan(Some("ADDR"), None),
                IdentityPlan::UseIdentity { .. }
            ),
            "without the key we cannot know which account frynode will use, so we must not \
             block on a balance we did not measure"
        );
    }
}

/// B7/B8: the registration requirement must be the cost of the group frynode
/// ACTUALLY submits, not a round number.
///
/// frynode's `RegisterNode` (node/registry/registry.go) composes a two-txn
/// group — a payment of `defaultMBR` = 200_000 µALGO to the registry app
/// address, which funds this node's on-chain box, plus the `register_node`
/// app call — and neither txn sets `FlatFee`, so both pay the network minimum
/// fee of 1_000. The shipped requirement of 100_000 counted the fees and
/// forgot the box payment entirely, so a wallet that PASSED this pre-check
/// still had its registration rejected on chain with an `overspend` the owner
/// could do nothing about.
#[cfg(test)]
mod b7_registration_cost_tests {
    use super::*;

    /// The two invariants behind these numbers — that the requirement covers
    /// the whole group, and that it leaves enough to deregister afterwards —
    /// are enforced as `const _` assertions beside the constant itself, so
    /// lowering it fails the BUILD rather than a test. What is worth pinning
    /// here is the VALUE, because it is what the user is told to send.

    #[test]
    fn the_requirement_is_the_measured_cost_plus_the_documented_margin() {
        // 200_000 box MBR + 2 x 1_000 min fee = 202_000 measured, plus a
        // 10_000 µALGO documented margin covering a min-fee change and
        // box-size variation.
        assert_eq!(REGISTRATION_MIN_MICROALGOS, 212_000);
    }

    /// §6 B8 Done-when: boundary tests at 0, requirement-1, requirement and
    /// requirement+1. These run against whatever the constant is, so they keep
    /// pinning the gate if the derivation ever changes.
    #[test]
    fn the_gate_is_exact_at_its_boundaries() {
        let req = REGISTRATION_MIN_MICROALGOS;
        assert!(registration_affordability(0, req, "ADDR").is_err());
        assert!(registration_affordability(req - 1, req, "ADDR").is_err());
        assert!(registration_affordability(req, req, "ADDR").is_ok());
        assert!(registration_affordability(req + 1, req, "ADDR").is_ok());
    }
}

/// B8: "I sent 0.1 Algo to the address in the error message, but it still says
/// 0.000 ALGO after a few hours."
///
/// The card was built from SPENDABLE on both sides — required and held — so a
/// wallet holding exactly the 0.1 ALGO the card asked for displayed as 0.000:
/// on mainnet that account reads amount=100_014 / min-balance=100_000, and
/// 100_014 - 100_000 = 14 µALGO formats as "0.000". These pin the display to
/// TOTAL NEEDED vs the on-chain `amount`, which is the number the owner sees in
/// their wallet.
#[cfg(test)]
mod b8_funding_display_tests {
    use super::*;

    const MIN_BAL: u64 = 100_000;

    #[test]
    fn a_wallet_holding_0_1_algo_is_never_reported_as_holding_nothing() {
        let msg =
            registration_funding_message(100_014, MIN_BAL, REGISTRATION_MIN_MICROALGOS, "ADDR")
                .expect_err("14 µALGO spendable cannot afford registration");
        assert!(
            !msg.contains("0.000"),
            "a wallet holding 0.100 ALGO on chain must never be displayed as 0.000: {msg}"
        );
        assert!(
            msg.contains("0.100"),
            "the card must quote the on-chain amount the owner can see: {msg}"
        );
        assert!(
            msg.contains("0.312"),
            "the card must quote TOTAL needed, not the spendable requirement: {msg}"
        );
        assert!(
            msg.contains("0.212"),
            "the card must name exactly how much more to send: {msg}"
        );
        assert!(msg.contains("ADDR"), "and where to send it: {msg}");
    }

    #[test]
    fn an_empty_wallet_is_asked_for_the_whole_total() {
        let msg = registration_funding_message(0, MIN_BAL, REGISTRATION_MIN_MICROALGOS, "ADDR")
            .unwrap_err();
        assert!(
            msg.contains("send 0.312 ALGO"),
            "an empty wallet must be told the account minimum too: {msg}"
        );
    }

    /// §6 B8 Done-when: boundaries at 0, requirement-1, requirement,
    /// requirement+1 — expressed in on-chain `amount`, which is what the user
    /// actually sends.
    #[test]
    fn the_displayed_total_is_exact_at_its_boundaries() {
        let total = REGISTRATION_MIN_MICROALGOS + MIN_BAL;
        assert_eq!(total, 312_000);
        assert!(
            registration_funding_message(0, MIN_BAL, REGISTRATION_MIN_MICROALGOS, "A").is_err()
        );
        assert!(
            registration_funding_message(total - 1, MIN_BAL, REGISTRATION_MIN_MICROALGOS, "A")
                .is_err()
        );
        assert!(
            registration_funding_message(total, MIN_BAL, REGISTRATION_MIN_MICROALGOS, "A").is_ok()
        );
        assert!(
            registration_funding_message(total + 1, MIN_BAL, REGISTRATION_MIN_MICROALGOS, "A")
                .is_ok()
        );
    }

    /// The message the users quoted contained two runs of ten spaces, from the
    /// Rust source being line-wrapped inside a string literal.
    #[test]
    fn the_funding_message_has_no_run_on_whitespace() {
        let msg = registration_funding_message(0, MIN_BAL, REGISTRATION_MIN_MICROALGOS, "ADDR")
            .unwrap_err();
        assert!(!msg.contains("  "), "double space rendered verbatim: {msg}");
    }

    /// An unreachable or rate-limited endpoint must never be rendered as a
    /// balance — telling an owner who has already funded the wallet that it
    /// holds 0.000 is exactly the bug this run is fixing.
    #[test]
    fn an_unreadable_balance_quotes_no_figure_at_all() {
        let msg = balance_unreadable_message("algod returned HTTP 403 Forbidden");
        assert!(!msg.contains("0.000"), "{msg}");
        assert!(!msg.contains("ALGO)"), "{msg}");
        assert!(msg.contains("could not read"), "{msg}");
        assert!(crate::integrations::awaits_user_action(&msg));
    }
}

/// B7/B8: an unfunded device wallet is a SETUP state, not a red failure and
/// not something to restart frynode over.
///
/// Before this, the funding message matched neither awaiting-marker, so
/// `recovery_action` returned `Restart` and the card rendered as a red
/// UNHEALTHY badge instead of the amber "Setup required" the frontend already
/// has for exactly this case.
#[cfg(test)]
mod b7_funding_state_tests {
    use super::*;
    use crate::supervisor::health::{recovery_action, RecoveryAction};

    #[test]
    fn an_unfunded_wallet_is_a_setup_state_not_a_red_failure() {
        let msg = registration_funding_message(0, 100_000, REGISTRATION_MIN_MICROALGOS, "ADDR")
            .unwrap_err();
        assert!(
            msg.starts_with(FUNDING_MARKER),
            "the marker must be a PREFIX — the frontend matches it with startsWith: {msg}"
        );
        assert!(
            crate::integrations::awaits_user_action(&msg),
            "must be recognised as awaiting the user: {msg}"
        );
    }

    #[test]
    fn a_funding_reason_is_never_restarted() {
        let msg = registration_funding_message(0, 100_000, REGISTRATION_MIN_MICROALGOS, "ADDR")
            .unwrap_err();
        assert_eq!(
            recovery_action(&HealthStatus::Unhealthy(msg), true, 0, 6),
            RecoveryAction::None,
            "restarting frynode cannot make a wallet richer, and doing it every 30 s is the \
             restart storm users reported"
        );
    }

    /// Guard on the marker set itself: widening it must not swallow a real
    /// fault that the supervisor SHOULD recover from.
    #[test]
    fn the_new_marker_does_not_swallow_real_frynode_faults() {
        assert!(!crate::integrations::awaits_user_action(
            &process_not_running_reason("failed to load config: REGION is required")
        ));
        assert!(!crate::integrations::awaits_user_action(
            "frynode process is not running"
        ));
    }
}

/// B9's shutdown-path behaviour has its own file so these tests can reach the
/// module-private helpers without widening them for the whole crate — the same
/// arrangement `pawns.rs` uses for its consent and retention tests.
#[cfg(test)]
#[path = "fryvpn_shutdown_tests.rs"]
mod fryvpn_shutdown_tests;

/// B11 — the node identity must survive a storage-root change.
///
/// frynode resolved its identity directory relative to its working directory,
/// which FEM sets from the user-configurable storage root. Pointing the
/// storage root somewhere else therefore hid the identity, and a missing
/// `account.txt` is silently replaced by a freshly generated Algorand account
/// — the account the node registers with and is paid to.
#[cfg(test)]
mod b11_identity_dir_tests {
    use super::*;

    #[test]
    fn the_identity_dir_is_anchored_and_does_not_follow_the_storage_root() {
        let default_root = std::path::Path::new("/default/partners");
        assert_eq!(
            node_identity_dir(default_root),
            PathBuf::from("/default/partners/fryvpn/node-identity")
        );
        // A different root must yield a different path ONLY because it was
        // passed explicitly — the production call site always passes
        // `default_partners_base_dir()`, never `partners_base_dir()`.
        assert_ne!(
            node_identity_dir(std::path::Path::new("/some/other/root")),
            node_identity_dir(default_root)
        );
    }

    /// The anchoring the previous test names actually lives at the CALL SITE:
    /// `node_identity_dir` is a pure join, so it cannot itself distinguish the
    /// default root from the configured one. This reads the call site.
    #[test]
    fn the_identity_dir_call_site_uses_the_default_root_not_the_configured_one() {
        let src = include_str!("fryvpn.rs");
        let call = format!("node_identity{}(&", "_dir");
        let at = src
            .find(&call)
            .expect("start must pass an anchored identity dir to frynode");
        let line_start = src[..at].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let line_end = src[at..].find('\n').map(|e| at + e).unwrap_or(src.len());
        let line = &src[line_start..line_end];

        assert!(
            line.contains(&format!("default_partners{}()", "_base_dir")),
            "the identity dir is resolved from a root the storage preference can move: {line}"
        );
    }

    #[test]
    fn adopt_copies_the_identity_and_never_removes_the_source() {
        let old_root = tempfile::tempdir().unwrap();
        let new_root = tempfile::tempdir().unwrap();
        let from = old_root.path().join("fryvpn").join("node-identity");
        let to = node_identity_dir(new_root.path());
        std::fs::create_dir_all(&from).unwrap();
        std::fs::write(from.join("account.txt"), b"word ".repeat(25)).unwrap();
        std::fs::write(from.join("wg.key"), b"privkey").unwrap();

        let adopted = adopt_identity(&from, &to);

        assert!(adopted.contains(&"account.txt".to_string()), "{adopted:?}");
        assert_eq!(
            std::fs::read(to.join("account.txt")).unwrap(),
            std::fs::read(from.join("account.txt")).unwrap(),
            "the adopted account must be byte-identical"
        );
        assert!(
            from.join("account.txt").exists(),
            "the source may be the only copy of an account holding funds — it must never be moved"
        );
        assert!(from.join("wg.key").exists());
    }

    #[test]
    fn adopt_never_overwrites_an_existing_identity() {
        let old_root = tempfile::tempdir().unwrap();
        let new_root = tempfile::tempdir().unwrap();
        let from = old_root.path().join("fryvpn").join("node-identity");
        let to = node_identity_dir(new_root.path());
        std::fs::create_dir_all(&from).unwrap();
        std::fs::create_dir_all(&to).unwrap();
        std::fs::write(from.join("account.txt"), b"OLD").unwrap();
        std::fs::write(to.join("account.txt"), b"ANCHORED").unwrap();

        assert!(
            adopt_identity(&from, &to).is_empty(),
            "an anchored identity already exists; adopting over it would replace a live account"
        );
        assert_eq!(
            std::fs::read(to.join("account.txt")).unwrap(),
            b"ANCHORED".to_vec()
        );
        assert_eq!(
            std::fs::read(from.join("account.txt")).unwrap(),
            b"OLD".to_vec()
        );
    }

    #[test]
    fn adopt_is_a_no_op_when_there_is_nothing_to_adopt() {
        let root = tempfile::tempdir().unwrap();
        let from = root.path().join("absent");
        let to = node_identity_dir(root.path());
        assert!(adopt_identity(&from, &to).is_empty());
        assert!(
            !to.exists(),
            "a fresh install must not have an empty identity directory created for it"
        );
    }

    /// Same path in and out must never copy a file onto itself.
    #[test]
    fn adopt_ignores_an_identical_source_and_destination() {
        let root = tempfile::tempdir().unwrap();
        let dir = node_identity_dir(root.path());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("account.txt"), b"KEEP").unwrap();

        assert!(adopt_identity(&dir, &dir).is_empty());
        assert_eq!(
            std::fs::read(dir.join("account.txt")).unwrap(),
            b"KEEP".to_vec()
        );
    }
}

/// Continuation #4: the loopback decoy and child-process runner the FAIL-12
/// and FAIL-2 scenario tests share. Each of those files uses a different part
/// of it, hence the dead-code allowance.
#[cfg(test)]
#[allow(dead_code)]
#[path = "fryvpn_c4_support.rs"]
mod fryvpn_c4_support;

/// FAIL-12: FEM's algod reads honour FRYNODE_ALGOD_PORT and
/// FRYNODE_ALGOD_TOKEN, exactly as frynode's do.
#[cfg(test)]
#[path = "fryvpn_algod_endpoint_tests.rs"]
mod fryvpn_algod_endpoint_tests;

/// FAIL-2 and the fryDVPN fail-open: registered nodes are never parked for
/// balance, only calls that spend are gated, and a registered node short of
/// one heartbeat fee shows a single shortfall state.
#[cfg(test)]
#[path = "fryvpn_funding_gate_tests.rs"]
mod fryvpn_funding_gate_tests;

/// D-C4-2 rework: a registered node's health is frynode's own, whatever its
/// balance, so the PoC document counts it exactly as 0.4.33 did.
#[cfg(test)]
#[path = "fryvpn_registered_health_tests.rs"]
mod fryvpn_registered_health_tests;

/// D-C4-2 rework: the heartbeat shortfall is a UI-only notice on the card.
#[cfg(test)]
#[path = "fryvpn_funding_notice_tests.rs"]
mod fryvpn_funding_notice_tests;

/// FAIL-2 follow-up: the balance and registry-box reads share one algod
/// budget, so the toggle path keeps its TOGGLE_STEP_TIMEOUT bound.
#[cfg(test)]
#[path = "fryvpn_algod_budget_tests.rs"]
mod fryvpn_algod_budget_tests;

/// BUG LOOP 2: the heartbeat notice follows the node's enabled/health state,
/// and a disable clears it for good.
#[cfg(test)]
#[path = "fryvpn_bl2_notice_state_tests.rs"]
mod fryvpn_bl2_notice_state_tests;

/// c4 BUG LOOP 5 (lens-1 NB): the shortfall gate, with an injected notice.
#[cfg(test)]
#[path = "fryvpn_shortfall_gate_tests.rs"]
mod fryvpn_shortfall_gate_tests;

/// c4 BUG LOOP 9 (B8): the "send X ALGO" figure is never below the shortfall.
#[cfg(test)]
#[path = "fryvpn_shortfall_precision_tests.rs"]
mod fryvpn_shortfall_precision_tests;

/// Continuation #5, D10: the scenario port guard binds without listening.
#[cfg(test)]
#[path = "fryvpn_c5_d10_tripwire_tests.rs"]
mod fryvpn_c5_d10_tripwire_tests;

/// Continuation #5, D-C5-6 (variant C): an Unknown registration never changes
/// a node's state.
#[cfg(test)]
#[path = "fryvpn_c5_unknown_registration_tests.rs"]
mod fryvpn_c5_unknown_registration_tests;

/// Continuation #5, D-C5-2: frynode is never spawned without its firewall rule.
#[cfg(test)]
#[path = "fryvpn_c5_rule_gate_tests.rs"]
mod fryvpn_c5_rule_gate_tests;

/// Continuation #5, D-C5-5: the funding card's figures, as a case table.
#[cfg(test)]
#[path = "fryvpn_c5_dc55_table_tests.rs"]
mod fryvpn_c5_dc55_table_tests;

/// Continuation #6, D-C6-1: a registered node waiting on its firewall rule
/// also shows its heartbeat shortfall.
#[cfg(test)]
#[path = "fryvpn_c6_rule_park_heartbeat_tests.rs"]
mod fryvpn_c6_rule_park_heartbeat_tests;

/// Continuation #6, D-C6-1: the heartbeat text itself.
#[cfg(test)]
#[path = "fryvpn_c6_heartbeat_suffix_tests.rs"]
mod fryvpn_c6_heartbeat_suffix_tests;

/// P0 (rc39): plain-language, optional funding copy.
#[cfg(test)]
#[path = "p0_funding_copy_tests.rs"]
mod p0_funding_copy_tests;

/// Discord Bug #7 (Jesco39967): Nodely algod fallback when algonode fails DNS/connect.
#[cfg(test)]
#[path = "fryvpn_algod_fallback_discord7_tests.rs"]
mod fryvpn_algod_fallback_discord7_tests;

/// Closeout T4-B4: a missing `min-balance` reads as the protocol floor.
#[cfg(test)]
#[path = "fryvpn_b4_mbr_floor_tests.rs"]
mod fryvpn_b4_mbr_floor_tests;
