//! R23: Native multi-instance isolation, synthetic hardware/device identity,
//! keychain namespace separation, deterministic port allocation, and per-instance
//! network/MAC/IP binding for Fry Edge Miner (Linux, Docker, Windows — zero VMs).
//!
//! **Backwards compatibility guarantee:** When neither `--instance <id>` nor
//! `FEM_INSTANCE_ID` is set, `active_instance()` is `None`, and every path,
//! port, container name, keychain service name, and JSON payload remains
//! byte-identical to single-instance FEM.

use std::fs::{File, OpenOptions};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{anyhow, Context, Result};
use rand::rngs::OsRng;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::api::types::{InstallationHeartbeat, MultiInstanceHeartbeat};

/// Default OS keychain / credential store service name in single-instance mode.
pub const DEFAULT_KEYCHAIN_SERVICE: &str = "com.frynetworks.fem";

/// Reserved names that cannot be used as multi-instance IDs.
const RESERVED_IDS: [&str; 4] = ["default", "shared", "global", "system"];

/// Maximum instance ID length (keeps Linux netns/interface/container names compact).
const MAX_INSTANCE_ID_LEN: usize = 32;

/// Number of deterministic port slots for multi-instance port allocation.
const PORT_SLOT_MODULUS: u16 = 500;

/// Process-wide active multi-instance runtime (None in single-instance mode).
static ACTIVE_INSTANCE: OnceLock<Option<InstanceRuntime>> = OnceLock::new();

/// Register the active instance runtime once at startup (`main.rs` or `fem-daemon`).
/// Subsequent calls are ignored so runtime identity cannot mutate mid-process.
pub fn set_active_instance(runtime: Option<InstanceRuntime>) {
    let _ = ACTIVE_INSTANCE.set(runtime);
}

/// Read the active multi-instance runtime, or `None` in single-instance mode.
pub fn active_instance() -> Option<&'static InstanceRuntime> {
    ACTIVE_INSTANCE.get().and_then(|opt| opt.as_ref())
}

/// Validate and normalize an instance ID.
///
/// Allowed: `1..=32` lowercase ASCII alphanumeric characters plus `-` and `_`,
/// starting with an ASCII alphanumeric character. Rejects path traversal,
/// uppercase (case-insensitive filesystem ambiguity on Windows/macOS), spaces,
/// and reserved names.
pub fn validate_instance_id(raw: &str) -> std::result::Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("instance ID must not be empty".to_string());
    }
    if trimmed.len() > MAX_INSTANCE_ID_LEN {
        return Err(format!(
            "instance ID '{trimmed}' exceeds maximum length of {MAX_INSTANCE_ID_LEN} characters"
        ));
    }
    if RESERVED_IDS.contains(&trimmed) {
        return Err(format!(
            "instance ID '{trimmed}' is reserved; choose a distinct name such as 'inst-1'"
        ));
    }
    let bytes = trimmed.as_bytes();
    if !(bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit()) {
        return Err(format!(
            "instance ID '{trimmed}' must start with a lowercase letter or digit"
        ));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-' || *b == b'_')
    {
        return Err(format!(
            "instance ID '{trimmed}' may contain only lowercase letters, digits, '-', and '_'"
        ));
    }
    Ok(trimmed.to_string())
}

/// Parse `--instance <id>` or `--instance=<id>` from CLI args with `FEM_INSTANCE_ID` fallback.
/// Returns `Ok(None)` when neither is provided (preserving single-instance mode).
#[cfg_attr(feature = "desktop", allow(dead_code))]
pub fn parse_instance_id_from_args_and_env(
    args: &[String],
    env_val: Option<&str>,
) -> std::result::Result<Option<String>, String> {
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--instance" {
            let next = args
                .get(i + 1)
                .ok_or_else(|| "--instance requires an instance ID argument".to_string())?;
            return validate_instance_id(next).map(Some);
        }
        if let Some(rest) = arg.strip_prefix("--instance=") {
            return validate_instance_id(rest).map(Some);
        }
        i += 1;
    }

    if let Some(env_raw) = env_val {
        let trimmed = env_raw.trim();
        if !trimmed.is_empty() {
            return validate_instance_id(trimmed).map(Some);
        }
    }

    Ok(None)
}

/// Parse optional network/identity CLI overrides (`--bind-ip`, `--bind-interface`,
/// `--mac`, `--external-ip`, `--hostname`) with env var fallbacks.
#[cfg_attr(feature = "desktop", allow(dead_code))]
pub fn parse_network_from_env() -> Result<InstanceNetwork> {
    let bind_ip = match std::env::var("FEM_BIND_IP")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        Some(raw) => Some(
            raw.parse::<IpAddr>()
                .with_context(|| format!("invalid FEM_BIND_IP '{raw}'"))?,
        ),
        None => None,
    };

    let bind_interface = std::env::var("FEM_BIND_INTERFACE")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let external_ip = std::env::var("FEM_EXTERNAL_IP")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let mac_address = match std::env::var("FEM_MAC_ADDRESS")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        Some(raw) => {
            Some(validate_unicast_mac(&raw).map_err(|e| anyhow!("invalid FEM_MAC_ADDRESS: {e}"))?)
        }
        None => None,
    };

    let docker_network = std::env::var("FEM_DOCKER_NETWORK")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    Ok(InstanceNetwork {
        bind_ip,
        bind_interface,
        external_ip,
        mac_address,
        docker_network,
    })
}

/// Parsed multi-instance CLI + environment overrides shared by desktop (`main.rs`)
/// and pure unit tests.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CliInstanceOverrides {
    pub instance_id: Option<String>,
    pub network: InstanceNetwork,
    pub hostname: Option<String>,
    pub config_dir: Option<PathBuf>,
    pub data_dir: Option<PathBuf>,
}

/// Parse multi-instance CLI flags (`--instance`, `--bind-ip`, `--bind-interface`,
/// `--mac`, `--external-ip`, `--hostname`, `--config-dir`, `--data-dir`, in both
/// `--flag value` and `--flag=value` forms) overlaid on top of environment
/// defaults (`FEM_INSTANCE_ID`, `FEM_BIND_IP`, `FEM_BIND_INTERFACE`,
/// `FEM_MAC_ADDRESS`, `FEM_EXTERNAL_IP`, `FEM_DOCKER_NETWORK`, `FEM_HOSTNAME`,
/// `FEM_CONFIG_DIR`, `FEM_DATA_DIR`).
///
/// Unknown flags are ignored so desktop/Tauri launcher arguments pass through.
pub fn parse_cli_and_env_overrides<F>(
    args: &[String],
    mut get_env: F,
) -> std::result::Result<CliInstanceOverrides, String>
where
    F: FnMut(&str) -> Option<String>,
{
    let non_empty = |v: Option<String>| -> Option<String> {
        v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
    };

    let mut out = CliInstanceOverrides::default();

    if let Some(raw) = non_empty(get_env("FEM_INSTANCE_ID")) {
        out.instance_id = Some(validate_instance_id(&raw)?);
    }
    if let Some(raw) = non_empty(get_env("FEM_BIND_IP")) {
        out.network.bind_ip = Some(
            raw.parse::<IpAddr>()
                .map_err(|e| format!("invalid FEM_BIND_IP '{raw}': {e}"))?,
        );
    }
    out.network.bind_interface = non_empty(get_env("FEM_BIND_INTERFACE"));
    out.network.external_ip = non_empty(get_env("FEM_EXTERNAL_IP"));
    if let Some(raw) = non_empty(get_env("FEM_MAC_ADDRESS")) {
        out.network.mac_address =
            Some(validate_unicast_mac(&raw).map_err(|e| format!("invalid FEM_MAC_ADDRESS: {e}"))?);
    }
    out.network.docker_network = non_empty(get_env("FEM_DOCKER_NETWORK"));
    out.hostname = non_empty(get_env("FEM_HOSTNAME"));
    out.config_dir = non_empty(get_env("FEM_CONFIG_DIR")).map(PathBuf::from);
    out.data_dir = non_empty(get_env("FEM_DATA_DIR")).map(PathBuf::from);

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        let next_val = |flag: &str, idx: &mut usize| -> std::result::Result<String, String> {
            let val = args
                .get(*idx + 1)
                .ok_or_else(|| format!("{flag} requires an argument"))?;
            *idx += 1;
            Ok(val.clone())
        };

        if arg == "--instance" {
            let raw = next_val("--instance", &mut i)?;
            out.instance_id = Some(validate_instance_id(&raw)?);
        } else if let Some(rest) = arg.strip_prefix("--instance=") {
            out.instance_id = Some(validate_instance_id(rest)?);
        } else if arg == "--bind-ip" {
            let raw = next_val("--bind-ip", &mut i)?;
            out.network.bind_ip = Some(
                raw.trim()
                    .parse::<IpAddr>()
                    .map_err(|e| format!("invalid --bind-ip '{raw}': {e}"))?,
            );
        } else if let Some(rest) = arg.strip_prefix("--bind-ip=") {
            out.network.bind_ip = Some(
                rest.trim()
                    .parse::<IpAddr>()
                    .map_err(|e| format!("invalid --bind-ip '{rest}': {e}"))?,
            );
        } else if arg == "--bind-interface" {
            out.network.bind_interface = non_empty(Some(next_val("--bind-interface", &mut i)?));
        } else if let Some(rest) = arg.strip_prefix("--bind-interface=") {
            out.network.bind_interface = non_empty(Some(rest.to_string()));
        } else if arg == "--mac" {
            let raw = next_val("--mac", &mut i)?;
            out.network.mac_address =
                Some(validate_unicast_mac(&raw).map_err(|e| format!("invalid --mac: {e}"))?);
        } else if let Some(rest) = arg.strip_prefix("--mac=") {
            out.network.mac_address =
                Some(validate_unicast_mac(rest).map_err(|e| format!("invalid --mac: {e}"))?);
        } else if arg == "--external-ip" {
            out.network.external_ip = non_empty(Some(next_val("--external-ip", &mut i)?));
        } else if let Some(rest) = arg.strip_prefix("--external-ip=") {
            out.network.external_ip = non_empty(Some(rest.to_string()));
        } else if arg == "--hostname" {
            out.hostname = non_empty(Some(next_val("--hostname", &mut i)?));
        } else if let Some(rest) = arg.strip_prefix("--hostname=") {
            out.hostname = non_empty(Some(rest.to_string()));
        } else if arg == "--config-dir" {
            out.config_dir = non_empty(Some(next_val("--config-dir", &mut i)?)).map(PathBuf::from);
        } else if let Some(rest) = arg.strip_prefix("--config-dir=") {
            out.config_dir = non_empty(Some(rest.to_string())).map(PathBuf::from);
        } else if arg == "--data-dir" {
            out.data_dir = non_empty(Some(next_val("--data-dir", &mut i)?)).map(PathBuf::from);
        } else if let Some(rest) = arg.strip_prefix("--data-dir=") {
            out.data_dir = non_empty(Some(rest.to_string())).map(PathBuf::from);
        }

        i += 1;
    }

    Ok(out)
}

/// Resolve the base root for `InstanceRuntime::initialize` when callers pass
/// explicit `FEM_CONFIG_DIR` / `FEM_DATA_DIR` (or `--config-dir` / `--data-dir`),
/// preventing `instances/<id>/instances/<id>` double-nesting (matches `daemon.rs`).
pub fn resolve_instance_base_root(
    default_base: &Path,
    instance_id: &str,
    config_dir_override: Option<&Path>,
    data_dir_override: Option<&Path>,
) -> PathBuf {
    for candidate in [config_dir_override, data_dir_override]
        .into_iter()
        .flatten()
    {
        if let Some(parent) = candidate.parent() {
            if parent.file_name().and_then(|n| n.to_str()) == Some(instance_id)
                && parent
                    .parent()
                    .and_then(|p| p.file_name())
                    .and_then(|n| n.to_str())
                    == Some("instances")
            {
                if let Some(root) = parent.parent().and_then(|p| p.parent()) {
                    return root.to_path_buf();
                }
            }
        }
        if candidate.file_name().and_then(|n| n.to_str()) == Some(instance_id)
            && candidate
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                == Some("instances")
        {
            if let Some(root) = candidate.parent().and_then(|p| p.parent()) {
                return root.to_path_buf();
            }
        }
    }
    default_base.to_path_buf()
}

/// OS keychain / secret-store service namespace.
///
/// - Single-instance (`None`): `"com.frynetworks.fem"` (byte-identical default).
/// - Multi-instance (`Some(id)`): `"com.frynetworks.fem.<id>"`.
pub fn keychain_service_name(instance_id: Option<&str>) -> String {
    match instance_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(id) => format!("{DEFAULT_KEYCHAIN_SERVICE}.{id}"),
        None => DEFAULT_KEYCHAIN_SERVICE.to_string(),
    }
}

/// Instance-scoped Docker container name.
/// Single-instance returns `base` verbatim; multi-instance appends `-<id>`.
pub fn container_name_for(base: &str, instance_id: Option<&str>) -> String {
    match instance_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(id) => format!("{base}-{id}"),
        None => base.to_string(),
    }
}

/// Instance-scoped Docker Compose project name.
pub fn compose_project_for(base: &str, instance_id: Option<&str>) -> String {
    match instance_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(id) => format!("{base}-{id}"),
        None => base.to_string(),
    }
}

/// Instance-scoped Linux WireGuard interface name (strictly <= 15 chars, IFNAMSIZ).
/// Single-instance returns `"wg0"`.
pub fn wg_interface_for(instance_id: Option<&str>) -> String {
    match instance_id.map(str::trim).filter(|s| !s.is_empty()) {
        None => "wg0".to_string(),
        Some(id) => {
            let clean: String = id
                .chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .take(5)
                .collect();
            let digest = Sha256::digest(format!("fem-wg:{id}").as_bytes());
            let hash4 = hex::encode(&digest[..2]);
            let name = format!("wgf-{clean}-{hash4}");
            name.chars().take(15).collect()
        }
    }
}

/// Validate and normalize a unicast IEEE 802 MAC address (`aa:bb:cc:dd:ee:ff`).
/// Accepts `:` or `-` separators; rejects multicast, all-zero, and broadcast MACs.
pub fn validate_unicast_mac(raw: &str) -> std::result::Result<String, String> {
    let trimmed = raw.trim();
    let sep = if trimmed.contains(':') {
        ':'
    } else if trimmed.contains('-') {
        '-'
    } else {
        return Err(format!(
            "MAC '{trimmed}' must contain ':' or '-' separators"
        ));
    };
    let parts: Vec<&str> = trimmed.split(sep).collect();
    if parts.len() != 6 {
        return Err(format!("MAC '{trimmed}' must have exactly 6 octets"));
    }
    let mut bytes = [0u8; 6];
    for (idx, part) in parts.iter().enumerate() {
        if part.len() != 2 {
            return Err(format!("MAC '{trimmed}' has invalid octet '{part}'"));
        }
        bytes[idx] = u8::from_str_radix(part, 16)
            .map_err(|_| format!("MAC '{trimmed}' has non-hex octet '{part}'"))?;
    }
    if bytes == [0, 0, 0, 0, 0, 0] {
        return Err("all-zero MAC address is invalid".to_string());
    }
    if bytes == [0xff, 0xff, 0xff, 0xff, 0xff, 0xff] {
        return Err("broadcast MAC address is invalid".to_string());
    }
    if (bytes[0] & 0x01) != 0 {
        return Err(format!(
            "MAC '{trimmed}' has the multicast bit set (first octet must be even)"
        ));
    }
    Ok(format!(
        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5]
    ))
}

/// Deterministically derive a locally-administered unicast MAC (`02:xx:xx:xx:xx:xx`)
/// from arbitrary seed bytes.
pub fn generate_laa_mac(seed: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"fry-edge-miner:v1:mac:");
    hasher.update(seed);
    let digest = hasher.finalize();
    // Prefix 0x02 guarantees locally-administered (bit 1 = 1) + unicast (bit 0 = 0).
    let mut b = [
        0x02u8, digest[1], digest[2], digest[3], digest[4], digest[5],
    ];
    if b[1..].iter().all(|&x| x == 0) {
        b[5] = 1;
    }
    format!(
        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5]
    )
}

/// Per-instance isolated directory tree rooted under `<base_root>/instances/<id>/`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstancePaths {
    pub root_dir: PathBuf,
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub log_dir: PathBuf,
    pub run_dir: PathBuf,
    pub home_dir: PathBuf,
}

impl InstancePaths {
    pub fn for_instance(base_root: &Path, instance_id: &str) -> Self {
        let root_dir = base_root.join("instances").join(instance_id);
        Self {
            config_dir: root_dir.join("config"),
            data_dir: root_dir.join("data"),
            log_dir: root_dir.join("logs"),
            run_dir: root_dir.join("run"),
            home_dir: root_dir.join("home"),
            root_dir,
        }
    }

    /// Create all isolated directories on disk with restrictive permissions on Unix.
    pub fn ensure_dirs(&self) -> Result<()> {
        for dir in [
            &self.root_dir,
            &self.config_dir,
            &self.data_dir,
            &self.log_dir,
            &self.run_dir,
            &self.home_dir,
        ] {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("failed to create instance dir {}", dir.display()))?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ =
                std::fs::set_permissions(&self.root_dir, std::fs::Permissions::from_mode(0o700));
            let _ =
                std::fs::set_permissions(&self.config_dir, std::fs::Permissions::from_mode(0o700));
        }
        Ok(())
    }
}

/// Deterministic unique synthetic hardware/device identity decoupled from shared host IDs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyntheticIdentity {
    pub instance_id: String,
    pub machine_id: String,
    pub hardware_uuid: String,
    pub hostname: String,
    pub serial_number: String,
    pub telemetry_id: String,
    pub mac_address: String,
    pub keychain_service: String,
}

impl SyntheticIdentity {
    /// Load persisted `instance_identity.json` from `config_dir` or generate and
    /// atomically persist a fresh synthetic identity on first boot.
    pub fn load_or_create(
        config_dir: &Path,
        instance_id: &str,
        explicit_mac: Option<&str>,
        explicit_hostname: Option<&str>,
        explicit_seed: Option<&str>,
    ) -> Result<Self> {
        let valid_id = validate_instance_id(instance_id).map_err(|e| anyhow!(e))?;
        std::fs::create_dir_all(config_dir)?;
        let identity_path = config_dir.join("instance_identity.json");

        if identity_path.exists() {
            let raw = std::fs::read_to_string(&identity_path)
                .with_context(|| format!("failed to read {}", identity_path.display()))?;
            let mut loaded: Self = serde_json::from_str(&raw)
                .with_context(|| format!("corrupt {}", identity_path.display()))?;
            let mut changed = false;
            if let Some(mac) = explicit_mac {
                let norm = validate_unicast_mac(mac).map_err(|e| anyhow!(e))?;
                if loaded.mac_address != norm {
                    loaded.mac_address = norm;
                    changed = true;
                }
            }
            if let Some(host) = explicit_hostname.map(str::trim).filter(|s| !s.is_empty()) {
                let norm = sanitize_hostname(host);
                if loaded.hostname != norm {
                    loaded.hostname = norm;
                    changed = true;
                }
            }
            if changed {
                write_json_atomic(&identity_path, &loaded)?;
            }
            return Ok(loaded);
        }

        let seed_hex = match explicit_seed
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                std::env::var("FEM_IDENTITY_SEED")
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            }) {
            Some(s) => s,
            None => {
                let mut salt = [0u8; 32];
                OsRng.fill_bytes(&mut salt);
                hex::encode(salt)
            }
        };

        let generated = Self::derive(&valid_id, &seed_hex, explicit_mac, explicit_hostname)?;
        write_json_atomic(&identity_path, &generated)?;
        Ok(generated)
    }

    /// Pure deterministic derivation from `(instance_id, seed)` with optional MAC/hostname overrides.
    pub fn derive(
        instance_id: &str,
        seed: &str,
        explicit_mac: Option<&str>,
        explicit_hostname: Option<&str>,
    ) -> Result<Self> {
        let valid_id = validate_instance_id(instance_id).map_err(|e| anyhow!(e))?;
        let domain_hash = |label: &str| -> [u8; 32] {
            let mut h = Sha256::new();
            h.update(b"fry-edge-miner:v1:identity:");
            h.update(valid_id.as_bytes());
            h.update(b":");
            h.update(label.as_bytes());
            h.update(b":");
            h.update(seed.as_bytes());
            h.finalize().into()
        };

        let mid = domain_hash("machine-id");
        let machine_id = hex::encode(&mid[..16]); // 32 lowercase hex chars

        let mut u = [0u8; 16];
        u.copy_from_slice(&domain_hash("hardware-uuid")[..16]);
        // RFC 4122 version 4 & variant 1 bits
        u[6] = (u[6] & 0x0f) | 0x40;
        u[8] = (u[8] & 0x3f) | 0x80;
        let hardware_uuid = format!(
            "{}-{}-{}-{}-{}",
            hex::encode(&u[0..4]),
            hex::encode(&u[4..6]),
            hex::encode(&u[6..8]),
            hex::encode(&u[8..10]),
            hex::encode(&u[10..16]),
        );

        let host_hash = domain_hash("hostname");
        let hostname = match explicit_hostname.map(str::trim).filter(|s| !s.is_empty()) {
            Some(h) => sanitize_hostname(h),
            None => sanitize_hostname(&format!(
                "fem-{}-{}",
                valid_id,
                hex::encode(&host_hash[..3])
            )),
        };

        let sn = domain_hash("serial");
        let serial_number = format!("FEM-SN-{}", hex::encode(&sn[..6]).to_uppercase());

        let tel = domain_hash("telemetry");
        let telemetry_id = format!("fem-tel-{}", hex::encode(&tel[..8]));

        let mac_address = match explicit_mac.map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => validate_unicast_mac(raw).map_err(|e| anyhow!(e))?,
            None => generate_laa_mac(&domain_hash("mac")),
        };

        Ok(Self {
            instance_id: valid_id.clone(),
            machine_id,
            hardware_uuid,
            hostname,
            serial_number,
            telemetry_id,
            mac_address,
            keychain_service: keychain_service_name(Some(&valid_id)),
        })
    }
}

fn sanitize_hostname(raw: &str) -> String {
    let mut out: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .take(63)
        .collect();
    while out.starts_with('-') {
        out.remove(0);
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "fem-instance".to_string()
    } else {
        out
    }
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let data = serde_json::to_string_pretty(value)?;
    let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
    #[cfg(unix)]
    let mut f = {
        use std::os::unix::fs::OpenOptionsExt;
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?
    };
    #[cfg(not(unix))]
    let mut f = File::create(&tmp)?;
    f.write_all(data.as_bytes())?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Deterministic non-overlapping port block per instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstancePorts {
    pub slot: u16,
    pub daemon_http_port: u16,
    pub frynode_api_port: u16,
    pub frynode_wg_port: u16,
    pub diiisco_port: u16,
    pub storj_dashboard_port: u16,
    pub sentinel_api_port: u16,
    pub sentinel_wg_port: u16,
}

impl InstancePorts {
    /// Compute the deterministic slot index (`1..=500`) for a multi-instance ID.
    /// Trailing positive integers (e.g. `inst-1` -> 1, `inst-2` -> 2) map cleanly
    /// to sequential slots; arbitrary names hash deterministically into `1..=500`.
    pub fn slot_for(instance_id: &str) -> u16 {
        let digits: String = instance_id
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_digit())
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        if let Ok(n) = digits.parse::<u16>() {
            if (1..=PORT_SLOT_MODULUS).contains(&n) {
                return n;
            }
        }
        let digest = Sha256::digest(format!("fem-slot:{instance_id}").as_bytes());
        let val = u16::from_be_bytes([digest[0], digest[1]]);
        (val % PORT_SLOT_MODULUS) + 1
    }

    pub fn for_instance(instance_id: Option<&str>) -> Self {
        match instance_id.map(str::trim).filter(|s| !s.is_empty()) {
            None => Self {
                slot: 0,
                daemon_http_port: 9191,
                frynode_api_port: 8088,
                frynode_wg_port: 51820,
                diiisco_port: 8181,
                storj_dashboard_port: 14002,
                sentinel_api_port: 37729,
                sentinel_wg_port: 51820,
            },
            Some(id) => {
                let slot = Self::slot_for(id);
                Self {
                    slot,
                    daemon_http_port: 9191 + slot,
                    frynode_api_port: 18088 + slot,
                    frynode_wg_port: 51820 + slot,
                    diiisco_port: 18181 + slot,
                    storj_dashboard_port: 24002 + slot,
                    sentinel_api_port: 38729 + slot,
                    sentinel_wg_port: 52820 + slot,
                }
            }
        }
    }

    /// Deterministic Titan Edge RPC listen port (`1234` in single-instance mode,
    /// `13000 + slot` in multi-instance mode — disjoint from all other port ranges).
    pub fn titan_port(&self) -> u16 {
        if self.slot == 0 {
            1234
        } else {
            13000u16.saturating_add(self.slot)
        }
    }

    /// Deterministic Mysterium Tequilapi port (`4050` in single-instance mode,
    /// `4050 + slot` in multi-instance mode — disjoint from all other port ranges).
    pub fn mysterium_tequilapi_port(&self) -> u16 {
        if self.slot == 0 {
            4050
        } else {
            4050u16.saturating_add(self.slot)
        }
    }
}

/// Per-instance network binding configuration (IP, interface, MAC, Docker macvlan network).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstanceNetwork {
    pub bind_ip: Option<IpAddr>,
    pub bind_interface: Option<String>,
    pub external_ip: Option<String>,
    pub mac_address: Option<String>,
    pub docker_network: Option<String>,
}

/// Full active multi-instance runtime descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstanceRuntime {
    pub id: String,
    pub paths: InstancePaths,
    pub identity: SyntheticIdentity,
    pub ports: InstancePorts,
    pub network: InstanceNetwork,
}

impl InstanceRuntime {
    /// Initialize a multi-instance runtime, creating isolated directories and
    /// loading/creating its persisted synthetic hardware identity.
    pub fn initialize(
        base_root: &Path,
        instance_id: &str,
        config_dir_override: Option<PathBuf>,
        data_dir_override: Option<PathBuf>,
        mut network: InstanceNetwork,
        explicit_hostname: Option<&str>,
    ) -> Result<Self> {
        let valid_id = validate_instance_id(instance_id).map_err(|e| anyhow!(e))?;
        let mut paths = InstancePaths::for_instance(base_root, &valid_id);
        if let Some(cfg_dir) = config_dir_override {
            paths.config_dir = cfg_dir;
        }
        if let Some(data_dir) = data_dir_override {
            paths.data_dir = data_dir;
        }
        paths.ensure_dirs()?;

        let identity = SyntheticIdentity::load_or_create(
            &paths.config_dir,
            &valid_id,
            network.mac_address.as_deref(),
            explicit_hostname,
            None,
        )?;
        // Always reflect the resolved MAC back into `network.mac_address`.
        network.mac_address = Some(identity.mac_address.clone());

        let ports = InstancePorts::for_instance(Some(&valid_id));

        Ok(Self {
            id: valid_id,
            paths,
            identity,
            ports,
            network,
        })
    }

    /// Build a `MultiInstanceHeartbeat` ready for `POST /installations/{key}/installations/{id}`.
    #[cfg_attr(feature = "desktop", allow(dead_code))]
    pub fn build_heartbeat(
        &self,
        miner_key: &str,
        install_id: &str,
        device_name: Option<String>,
    ) -> MultiInstanceHeartbeat {
        let base = InstallationHeartbeat {
            miner_key: miner_key.to_string(),
            install_id: install_id.to_string(),
            miner_code: Some("FEM".to_string()),
            software_version_installed: Some(env!("CARGO_PKG_VERSION").to_string()),
            poc_version_installed: Some("1.0.0".to_string()),
            hostname: Some(self.identity.hostname.clone()),
            os: Some(std::env::consts::OS.to_string()),
            is_installed: Some(true),
            device_name,
        };
        MultiInstanceHeartbeat::from_heartbeat(&base, Some(self))
    }

    /// Preferred local host for probing sidecar loopback/local HTTP endpoints.
    pub fn local_http_host(&self) -> String {
        match self.network.bind_ip {
            Some(ip) if !ip.is_unspecified() => ip.to_string(),
            _ => "127.0.0.1".to_string(),
        }
    }

    /// Routable `host:port` listen address for `titan-edge` (`[Network] ListenAddress`).
    ///
    /// `titan-edge` binds this UDP socket for outbound QUIC traffic to `titannet.io`,
    /// so when `bind_ip` is unset (or unspecified) this uses wildcard `0.0.0.0:<port>`
    /// rather than `127.0.0.1:<port>` (which fails with `sendmsg: invalid argument`
    /// when dialing external hosts).
    pub fn titan_listen_addr(&self) -> String {
        let port = self.ports.titan_port();
        match self.network.bind_ip {
            Some(ip) if !ip.is_unspecified() => std::net::SocketAddr::new(ip, port).to_string(),
            _ => format!("0.0.0.0:{port}"),
        }
    }
}

/// Exclusive per-instance advisory lock preventing duplicate launches of the SAME
/// instance ID while allowing unlimited distinct instances to run concurrently.
pub struct InstanceLock {
    #[allow(dead_code)]
    file: File,
    #[allow(dead_code)]
    pub path: PathBuf,
}

impl InstanceLock {
    pub fn acquire(run_dir: &Path, instance_id: &str) -> Result<Self> {
        std::fs::create_dir_all(run_dir)?;
        let path = run_dir.join(format!("instance-{instance_id}.lock"));
        let file = open_and_lock_exclusive(&path, instance_id)?;
        Ok(Self { file, path })
    }
}

#[cfg(unix)]
fn open_and_lock_exclusive(path: &Path, instance_id: &str) -> Result<File> {
    use std::io::Write;
    use std::os::unix::io::AsRawFd;

    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .with_context(|| format!("failed to open lock file {}", path.display()))?;

    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc != 0 {
        anyhow::bail!(
            "FEM instance '{instance_id}' is already running (lock held at {})",
            path.display()
        );
    }
    let _ = file.set_len(0);
    let _ = writeln!(file, "{}", std::process::id());
    let _ = file.sync_all();
    Ok(file)
}

#[cfg(windows)]
fn open_and_lock_exclusive(path: &Path, instance_id: &str) -> Result<File> {
    use std::io::Write;
    use std::os::windows::fs::OpenOptionsExt;

    // share_mode(0) denies concurrent opens while this process holds the handle.
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(path)
        .map_err(|_| {
            anyhow!(
                "FEM instance '{instance_id}' is already running (lock held at {})",
                path.display()
            )
        })?;
    let _ = file.set_len(0);
    let _ = writeln!(file, "{}", std::process::id());
    let _ = file.sync_all();
    Ok(file)
}

#[cfg(not(any(unix, windows)))]
fn open_and_lock_exclusive(path: &Path, _instance_id: &str) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    Ok(file)
}

/// Effective hostname for heartbeats and partner labels.
/// Multi-instance mode returns the instance's synthetic hostname; single-instance
/// preserves the exact historic `COMPUTERNAME` -> `HOSTNAME` env fallback.
pub fn effective_hostname_for(instance: Option<&InstanceRuntime>) -> Option<String> {
    if let Some(inst) = instance {
        return Some(inst.identity.hostname.clone());
    }
    std::env::var("COMPUTERNAME")
        .ok()
        .or_else(|| std::env::var("HOSTNAME").ok())
}

pub fn effective_hostname() -> Option<String> {
    effective_hostname_for(active_instance())
}

/// Effective external IP to report in `LeaseAction.external_ip` when configured.
/// Single-instance mode returns `None` unless `FEM_EXTERNAL_IP` is explicitly set.
pub fn effective_external_ip() -> Option<String> {
    if let Some(inst) = active_instance() {
        if let Some(ref ext) = inst.network.external_ip {
            return Some(ext.clone());
        }
        if let Some(ip) = inst.network.bind_ip {
            if !ip.is_unspecified() && !ip.is_loopback() {
                return Some(ip.to_string());
            }
        }
    }
    std::env::var("FEM_EXTERNAL_IP")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Build the isolated environment variables injected into every managed partner
/// sidecar when running in multi-instance mode.
///
/// Guarantees every bundled partner (`fryvpn`/`frynode`, `mysterium`, `storj`,
/// `titan`, `iagon`, `space_acres`, `aem`, `diiisco`, `pawns`, `sentinel`) uses
/// isolated config/data/cache dirs, keychain namespace, synthetic identity, and
/// instance IP/MAC/port bindings.
pub fn sidecar_env_for(instance: &InstanceRuntime, partner_id: &str) -> Vec<(String, String)> {
    let partner_home = instance.paths.home_dir.join(partner_id);
    let xdg_config = partner_home.join(".config");
    let xdg_data = partner_home.join(".local").join("share");
    let xdg_cache = partner_home.join(".cache");
    let appdata = partner_home.join("AppData").join("Roaming");
    let local_appdata = partner_home.join("AppData").join("Local");

    for d in [
        &partner_home,
        &xdg_config,
        &xdg_data,
        &xdg_cache,
        &appdata,
        &local_appdata,
    ] {
        let _ = std::fs::create_dir_all(d);
    }

    let mut env = vec![
        ("FEM_INSTANCE_ID".to_string(), instance.id.clone()),
        (
            "FEM_KEYCHAIN_SERVICE".to_string(),
            instance.identity.keychain_service.clone(),
        ),
        (
            "FEM_MACHINE_ID".to_string(),
            instance.identity.machine_id.clone(),
        ),
        (
            "FEM_HARDWARE_UUID".to_string(),
            instance.identity.hardware_uuid.clone(),
        ),
        (
            "FEM_HOSTNAME".to_string(),
            instance.identity.hostname.clone(),
        ),
        (
            "FEM_MAC_ADDRESS".to_string(),
            instance.identity.mac_address.clone(),
        ),
        (
            "FEM_SERIAL_NUMBER".to_string(),
            instance.identity.serial_number.clone(),
        ),
        (
            "FEM_TELEMETRY_ID".to_string(),
            instance.identity.telemetry_id.clone(),
        ),
        ("HOSTNAME".to_string(), instance.identity.hostname.clone()),
        (
            "COMPUTERNAME".to_string(),
            instance.identity.hostname.to_uppercase(),
        ),
        (
            "HOME".to_string(),
            partner_home.to_string_lossy().into_owned(),
        ),
        (
            "USERPROFILE".to_string(),
            partner_home.to_string_lossy().into_owned(),
        ),
        (
            "XDG_CONFIG_HOME".to_string(),
            xdg_config.to_string_lossy().into_owned(),
        ),
        (
            "XDG_DATA_HOME".to_string(),
            xdg_data.to_string_lossy().into_owned(),
        ),
        (
            "XDG_CACHE_HOME".to_string(),
            xdg_cache.to_string_lossy().into_owned(),
        ),
        (
            "APPDATA".to_string(),
            appdata.to_string_lossy().into_owned(),
        ),
        (
            "LOCALAPPDATA".to_string(),
            local_appdata.to_string_lossy().into_owned(),
        ),
    ];

    if let Some(ip) = instance.network.bind_ip {
        env.push(("FEM_BIND_IP".to_string(), ip.to_string()));
    }
    if let Some(ref iface) = instance.network.bind_interface {
        env.push(("FEM_BIND_INTERFACE".to_string(), iface.clone()));
    }
    if let Some(ref ext) = instance.network.external_ip {
        env.push(("FEM_EXTERNAL_IP".to_string(), ext.clone()));
    }
    if let Some(ref net) = instance.network.docker_network {
        env.push(("FEM_DOCKER_NETWORK".to_string(), net.clone()));
    }

    match partner_id {
        "fryvpn" => {
            env.push((
                "WG_INTERFACE".to_string(),
                wg_interface_for(Some(&instance.id)),
            ));
            env.push((
                "FRYNODE_API_PORT".to_string(),
                instance.ports.frynode_api_port.to_string(),
            ));
            env.push((
                "FRYNODE_WG_PORT".to_string(),
                instance.ports.frynode_wg_port.to_string(),
            ));
            if let Some(ref ext) = instance.network.external_ip {
                env.push(("PUBLIC_IP".to_string(), ext.clone()));
            } else if let Some(ip) = instance.network.bind_ip {
                if !ip.is_unspecified() && !ip.is_loopback() {
                    env.push(("PUBLIC_IP".to_string(), ip.to_string()));
                }
            }
        }
        "titan" => {
            let titan_path = partner_home.join(".titanedge");
            let storage = instance
                .paths
                .data_dir
                .join("FryEdgeMiner")
                .join("partners")
                .join("titan")
                .join("storage");
            for d in [&titan_path, &storage] {
                let _ = std::fs::create_dir_all(d);
            }
            env.push((
                "TITAN_EDGE_PATH".to_string(),
                titan_path.to_string_lossy().into_owned(),
            ));
            env.push((
                "TITAN_EDGE_STORAGE_PATH".to_string(),
                storage.to_string_lossy().into_owned(),
            ));
            env.push((
                "TITAN_EDGE_LISTEN_ADDR".to_string(),
                instance.titan_listen_addr(),
            ));
        }
        "mysterium" => {
            let myst_data = partner_home.join("data");
            let myst_config = partner_home.join("config");
            for d in [&myst_data, &myst_config] {
                let _ = std::fs::create_dir_all(d);
            }
            env.push((
                "MYST_DATA_DIR".to_string(),
                myst_data.to_string_lossy().into_owned(),
            ));
            env.push((
                "MYST_CONFIG_DIR".to_string(),
                myst_config.to_string_lossy().into_owned(),
            ));
            env.push((
                "MYST_TEQUILAPI_PORT".to_string(),
                instance.ports.mysterium_tequilapi_port().to_string(),
            ));
        }
        "storj" => {
            env.push((
                "STORJ_DASHBOARD_PORT".to_string(),
                instance.ports.storj_dashboard_port.to_string(),
            ));
        }
        "diiisco" => {
            env.push((
                "DIIISCO_PORT".to_string(),
                instance.ports.diiisco_port.to_string(),
            ));
        }
        "sentinel" => {
            env.push((
                "SENTINEL_API_PORT".to_string(),
                instance.ports.sentinel_api_port.to_string(),
            ));
            env.push((
                "SENTINEL_WG_PORT".to_string(),
                instance.ports.sentinel_wg_port.to_string(),
            ));
        }
        _ => {}
    }

    env
}

/// Build a `reqwest::ClientBuilder` bound to the given source IP and/or Linux
/// network interface (`SO_BINDTODEVICE`), preserving default behavior when both are `None`.
pub fn apply_network_binding(
    mut builder: reqwest::ClientBuilder,
    bind_ip: Option<IpAddr>,
    bind_interface: Option<&str>,
) -> reqwest::ClientBuilder {
    if let Some(ip) = bind_ip {
        if !ip.is_unspecified() {
            builder = builder.local_address(ip);
        }
    }
    #[cfg(any(target_os = "android", target_os = "fuchsia", target_os = "linux"))]
    if let Some(iface) = bind_interface.map(str::trim).filter(|s| !s.is_empty()) {
        builder = builder.interface(iface);
    }
    #[cfg(not(any(target_os = "android", target_os = "fuchsia", target_os = "linux")))]
    let _ = bind_interface;
    builder
}
