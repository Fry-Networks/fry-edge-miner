//! Pawns.app (IPRoyal) residential bandwidth sharing.
//!
//! Delivery: the official `iproyal/pawns-cli` container image. IPRoyal publishes the
//! CLI agent as a Linux binary (`download.iproyal.com/pawns-cli/latest/linux_*`) and as
//! this image; there is no Windows build of the CLI, so FEM runs the official image
//! through the Docker engine it already manages for its other container integrations.
//!
//! Credentials: every FEM device shares under Fry Networks' own Pawns.app account, so
//! there is nothing for a device owner to enter. hardwareapi delivers the account over
//! `GET /credentials/{miner_key}`, released only to a caller holding that device's own
//! token, and the values are passed straight to `docker run` — nothing is written to disk.
//! The old `PAWNS_EMAIL` / `PAWNS_PASSWORD` environment path is gone: no Settings field
//! ever existed for either, so it could only ever fail with "sign-in details are missing".
//!
//! Consent: the Pawns.app CLI Addendum (§5.2–5.4) requires a separate, explicit consent
//! action from the person who owns the device *before* the agent starts, disclosing what
//! sharing does, and (§5.8) a durable record of each consent and withdrawal. That record
//! is `consent-log.jsonl`, and it is also where consent is read back from: the last entry
//! this device wrote decides whether sharing may start, so a consent given once in the UI
//! survives a restart. `PAWNS_USER_CONSENT=accepted` still forces it on for headless runs.
//! `start()` refuses to run without consent; a USER-initiated stop records the
//! withdrawal. A supervisor-driven restart does NOT: recycling the container
//! after a crash, a Docker outage or a startup timeout is not the owner
//! changing their mind, and recording a withdrawal there permanently revoked a
//! consent nobody withdrew — which then wedged the integration in
//! "needs your consent" with no way back except re-consenting by hand. The
//! §5.8 record still captures every real consent and every real withdrawal;
//! a restart is logged, but not as a withdrawal.
//!
//! The consent log is also anchored to the DEFAULT partner root rather than the
//! configurable storage root: the record is an OWNER DECISION, not partner
//! data, and it must not become unreadable because a storage preference
//! changed or a configured root turned out to be unwritable.

use super::download::partners_base_dir;
use super::{HealthStatus, Integration, PocGateData};
use anyhow::Result;
use async_trait::async_trait;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tracing::{info, warn};

use crate::supervisor::platform::{BoundedOutput, LONG_TIMEOUT, PROBE_TIMEOUT};

/// Official Pawns.app CLI agent image.
const PAWNS_IMAGE: &str = "iproyal/pawns-cli:latest";
/// Container FEM manages. Fixed name so a restart adopts the same container.
const PAWNS_CONTAINER: &str = "fem-pawns";
/// Version of the disclosure wording below; recorded with every consent entry.
const CONSENT_WORDING_VERSION: &str = "1";

/// How long a superseded consent entry stays in the active log before it moves
/// to the archive. Two years, matching the retention the CLI Addendum record is
/// expected to cover.
const CONSENT_RETENTION_DAYS: i64 = 730;

/// The terms the device owner accepts along with the disclosure. Recorded with
/// every consent entry so the record says what was agreed to, not just when
/// (CLI Addendum §5.8).
const TERMS_URL: &str = "https://cdn.pawns.app/documents/PawnsApp-CLI-Addendum.pdf";
/// Edition of the document at `TERMS_URL`.
const TERMS_VERSION: &str = "cli-addendum-2026-08-10";

/// Exact wording the device owner must be shown before sharing starts
/// (CLI Addendum §5.4 (a)–(e)). Surfaced through the integration's health
/// message until consent is given, and stored with each consent record.
/// BUG 8: the SHORT status line shown on the integration card while consent is
/// outstanding. The full audited disclosure belongs in the consent dialog and
/// in the durable consent record — not in a status field.
pub(crate) fn consent_required_status() -> String {
    "Pawns.app needs your consent before it can share bandwidth — open it to review and enable."
        .to_string()
}

const CONSENT_DISCLOSURE: &str =
    "Pawns.app bandwidth sharing: internet traffic from Pawns.app and \
its customers is routed through this device and its internet connection; the device's public IP \
address and technical connection data are visible to those customers; sharing uses processor \
capacity, battery and data allowance and can slow the connection. Only enable it if you are the \
main user of this device and connection, you have reached the age of majority where you live, and \
your internet provider's terms allow commercial traffic sharing. Turn the Pawns.app integration \
off at any time to stop sharing immediately.";

/// What the agent's event stream says it is doing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PawnsState {
    /// Authenticated and sharing.
    Sharing,
    /// Authenticated but the agent reports it is not sharing, with the reason.
    Blocked(String),
    /// Started, nothing conclusive yet.
    Starting,
    /// No recognised event in the log.
    Unknown,
}

pub struct PawnsIntegration {
    pub api_client: Arc<crate::api::client::ApiClient>,
    pub config: Arc<crate::config::store::ConfigStore>,
}

impl PawnsIntegration {
    fn partner_dir() -> PathBuf {
        partners_base_dir().join("pawns")
    }

    /// Written by `install()`; lets `installed_version()` answer without
    /// spawning a process (it runs inside the registry lock).
    fn install_marker() -> PathBuf {
        Self::partner_dir().join("installed.json")
    }

    fn consent_log() -> PathBuf {
        Self::partner_dir().join("consent-log.jsonl")
    }

    /// Where consent is RECORDED, anchored to the default partner root.
    ///
    /// `partner_dir()` hangs off the configurable storage root, so pointing
    /// storage elsewhere — or having a configured root silently fall back
    /// because it was unwritable — made FEM read a DIFFERENT log and report
    /// "needs your consent" from a device that had consented, with no restart
    /// involved.
    fn effective_container_name() -> String {
        crate::instance::container_name_for(
            PAWNS_CONTAINER,
            crate::instance::active_instance().map(|i| i.id.as_str()),
        )
    }

    fn stable_consent_log() -> PathBuf {
        if crate::instance::active_instance().is_some() {
            return Self::consent_log();
        }
        super::download::default_partners_base_dir()
            .join("pawns")
            .join("consent-log.jsonl")
    }

    /// Every log a recorded consent could legitimately be sitting in: the
    /// anchored one first, then whatever the current storage root points at,
    /// so an install that consented under a custom root keeps its consent
    /// without anything being moved or copied.
    fn consent_log_candidates() -> Vec<PathBuf> {
        let stable = Self::stable_consent_log();
        let current = Self::consent_log();
        if stable == current {
            vec![stable]
        } else {
            vec![stable, current]
        }
    }

    /// Entries rotated out of the active log. They are kept, not deleted: the
    /// consent record is the durable proof the CLI Addendum (§5.8) asks for and
    /// this machine is the only place it exists.
    fn consent_archive() -> PathBuf {
        Self::partner_dir().join("consent-log-archive.jsonl")
    }

    /// Rotate this device consent log, best effort.
    pub fn rotate_consent_log() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        if now == 0 {
            return;
        }
        let summary =
            Self::rotate_consent_log_at(&Self::consent_log(), &Self::consent_archive(), now);
        if summary.archived > 0 {
            info!(
                before = summary.before,
                retained = summary.retained,
                archived = summary.archived,
                "Rotated Pawns consent log"
            );
        }
    }

    /// Move consent entries older than `CONSENT_RETENTION_DAYS` out of the
    /// active log and into the archive.
    ///
    /// Kept whatever their age: the newest entry for each device, because that
    /// entry is the state `consent_is_active` reads and archiving it would
    /// silently withdraw a consent; and any line that does not parse or carries
    /// an unreadable timestamp, for the same reason the reader skips rather than
    /// discards them. Trimmed lines are appended to the archive BEFORE the
    /// active log is rewritten: a crash in between can duplicate a line in the
    /// archive, which is recoverable, rather than lose one, which is not.
    fn rotate_consent_log_at(log: &Path, archive: &Path, now_secs: i64) -> ConsentRotation {
        let Ok(body) = std::fs::read_to_string(log) else {
            return ConsentRotation::default();
        };
        let lines: Vec<&str> = body.lines().filter(|l| !l.trim().is_empty()).collect();
        let cutoff = now_secs - CONSENT_RETENTION_DAYS * 86_400;

        // The last line each device wrote; that one always stays.
        let mut newest: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        for (i, line) in lines.iter().enumerate() {
            let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
                continue;
            };
            if let Some(id) = value.get("device_id").and_then(|v| v.as_str()) {
                newest.insert(id.to_string(), i);
            }
        }

        let mut keep: Vec<&str> = Vec::with_capacity(lines.len());
        let mut trim: Vec<&str> = Vec::new();
        for (i, line) in lines.iter().enumerate() {
            if Self::consent_entry_is_stale(line, i, &newest, cutoff) {
                trim.push(line);
            } else {
                keep.push(line);
            }
        }
        let unchanged = ConsentRotation {
            before: lines.len(),
            retained: lines.len(),
            archived: 0,
        };
        if trim.is_empty() {
            return unchanged;
        }
        // Nothing may leave the log until it is safely in the archive.
        if !append_lines(archive, &trim) {
            return unchanged;
        }
        if !replace_lines(log, &keep) {
            return unchanged;
        }
        ConsentRotation {
            before: lines.len(),
            retained: keep.len(),
            archived: trim.len(),
        }
    }

    /// A line is stale only if it parses, names a device, carries a readable
    /// timestamp older than the cutoff, and is not that device newest entry.
    fn consent_entry_is_stale(
        line: &str,
        index: usize,
        newest: &std::collections::HashMap<String, usize>,
        cutoff: i64,
    ) -> bool {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            return false;
        };
        let Some(id) = value.get("device_id").and_then(|v| v.as_str()) else {
            return false;
        };
        if newest.get(id) == Some(&index) {
            return false;
        }
        let Some(at) = value.get("happened_at").and_then(|v| v.as_str()) else {
            return false;
        };
        match chrono::DateTime::parse_from_rfc3339(at) {
            Ok(t) => t.timestamp() < cutoff,
            Err(_) => false,
        }
    }

    /// Whether sharing is allowed to start: the headless override, or a consent
    /// this device recorded and has not withdrawn.
    pub(crate) fn user_consent() -> bool {
        consent_from_env_value(std::env::var("PAWNS_USER_CONSENT").ok().as_deref())
            || Self::consent_active()
    }

    /// The consent/withdrawal this device last recorded, or None if it never has.
    pub(crate) fn consent_record() -> Option<ConsentRecord> {
        last_consent_entry_across(&Self::consent_log_candidates(), &Self::device_id())
    }

    /// Whether this device currently holds a recorded consent.
    pub(crate) fn consent_active() -> bool {
        Self::consent_record()
            .map(|e| e.action == "consent")
            .unwrap_or(false)
    }

    /// Record the device owner consenting (CLI Addendum §5.8).
    #[cfg_attr(not(feature = "desktop"), allow(dead_code))]
    pub(crate) fn grant_consent() {
        Self::record_consent_event("consent");
    }

    /// Consent that covers a start, recorded only when none is already on
    /// record. The owner's own consent action is what §5.2 asks for, so a
    /// start under an existing consent must not append a second line and make
    /// the log read as if they consented again. This still writes the first
    /// durable record when consent came from the headless env override.
    fn record_start_consent() {
        // FAIL-3: deduplicate against the same resolution the gate uses, write
        // only when the headless override is what authorised this start, and
        // write to the anchored log every other decision goes to. Writing the
        // mirror to the storage-root log split the decision across two logs.
        if Self::consent_active()
            || !consent_from_env_value(std::env::var("PAWNS_USER_CONSENT").ok().as_deref())
        {
            return;
        }
        Self::record_start_consent_at(&Self::stable_consent_log(), &Self::device_id());
    }

    fn record_start_consent_at(path: &Path, device_id: &str) {
        if !consent_is_active(path, device_id) {
            Self::record_consent_event_at(path, "consent");
        }
    }

    /// Record the device owner withdrawing consent (CLI Addendum §5.8).
    #[cfg_attr(not(feature = "desktop"), allow(dead_code))]
    pub(crate) fn revoke_consent() {
        Self::record_consent_event("withdrawal");
    }

    /// Pawns.app shares every device under Fry Networks' own account, so the
    /// credential is delivered by hardwareapi over `/credentials/{miner_key}`
    /// (scoped to this device's own token) rather than typed in by the user.
    /// Asking the owner to set PAWNS_EMAIL/PAWNS_PASSWORD was never
    /// satisfiable: there is no Settings field for either, so the integration
    /// could only ever fail with "sign-in details are missing".
    async fn credentials(&self) -> Result<(String, String), String> {
        let cfg = self.config.get();
        let miner_key = cfg.miner_key.as_deref().ok_or_else(|| {
            "Device registration is not complete yet — Pawns.app starts once this device is registered."
                .to_string()
        })?;
        let creds = crate::api::credentials::lookup(&self.api_client, miner_key)
            .await
            .map_err(|e| format!("Could not fetch device credentials: {}", e))?;
        match (
            creds.pawns_account_email.filter(|s| !s.is_empty()),
            creds.pawns_account_password.filter(|s| !s.is_empty()),
        ) {
            (Some(email), Some(password)) => Ok((email, password)),
            _ => Err(
                "Pawns.app account is still being provisioned for this device — \
                 no action needed, it will start automatically."
                    .to_string(),
            ),
        }
    }

    fn host_label() -> String {
        if let Some(inst) = crate::instance::active_instance() {
            return inst.identity.hostname.clone();
        }
        std::env::var("COMPUTERNAME")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "fem-device".to_string())
    }

    fn device_name() -> String {
        std::env::var("PAWNS_DEVICE_NAME")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(Self::host_label)
    }

    fn device_id() -> String {
        std::env::var("PAWNS_DEVICE_ID")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("fem-{}", sanitize_id(&Self::host_label())))
    }

    /// The shared body of `stop()` and `stop_for_restart()`.
    ///
    /// Observably identical to the old `stop()` for a user disable, so the
    /// §5.8 withdrawal record is unchanged for the case that actually is one.
    async fn stop_inner(&self, reason: StopReason) -> Result<()> {
        let container_name = Self::effective_container_name();
        let output = crate::integrations::docker_manager::docker_command()
            .args(["rm", "-f", &container_name])
            .output_bounded(PROBE_TIMEOUT);
        match output {
            Ok(o) if o.status.success() => info!("Pawns.app agent stopped — sharing ended"),
            Ok(_) => info!("Pawns.app agent was not running"),
            Err(e) => warn!(error = %e, "Could not stop the Pawns.app agent"),
        }
        if stop_records_withdrawal(reason) {
            Self::record_consent_event("withdrawal");
        } else {
            // Still auditable — sharing did stop — but not as a decision the
            // owner never made.
            info!("Pawns.app sharing paused for a supervisor restart; the recorded consent stands");
        }
        Ok(())
    }

    /// Append a consent or withdrawal record (CLI Addendum §5.8).
    fn record_consent_event(action: &str) {
        Self::record_consent_event_at(&Self::stable_consent_log(), action);
    }

    /// The write itself, against an explicit path so tests can exercise the
    /// record format without touching the real device's consent log.
    fn record_consent_event_at(path: &Path, action: &str) {
        let record = serde_json::json!({
            "action": action,
            "happened_at": utc_now_rfc3339(),
            "device_id": Self::device_id(),
            "device_name": Self::device_name(),
            "wording_version": CONSENT_WORDING_VERSION,
            "wording_language": "en",
            "wording": CONSENT_DISCLOSURE,
            "agent_image": PAWNS_IMAGE,
            "fem_version": env!("CARGO_PKG_VERSION"),
            "terms_url": TERMS_URL,
            "terms_version": TERMS_VERSION,
        });
        if let Some(parent) = path.parent() {
            if let Err(e) = std::fs::create_dir_all(parent) {
                warn!(error = %e, "Could not create Pawns partner directory for consent log");
                return;
            }
        }
        let line = format!("{}\n", record);
        match std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            Ok(mut f) => {
                use std::io::Write;
                if let Err(e) = f.write_all(line.as_bytes()) {
                    warn!(error = %e, "Could not append Pawns consent record");
                }
            }
            Err(e) => warn!(error = %e, "Could not open Pawns consent log"),
        }
    }

    fn docker_available() -> bool {
        super::docker_manager::docker_cli_probe_bounded() == Some(true)
    }

    /// `running` / `exited` / … for the managed container, or None when absent.
    fn container_state() -> Option<String> {
        let container_name = Self::effective_container_name();
        let output = crate::integrations::docker_manager::docker_command()
            .args(["inspect", "-f", "{{.State.Status}}", &container_name])
            .output_bounded(PROBE_TIMEOUT)
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let state = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if state.is_empty() {
            None
        } else {
            Some(state)
        }
    }

    fn container_logs(tail: &str) -> Option<String> {
        let container_name = Self::effective_container_name();
        let output = crate::integrations::docker_manager::docker_command()
            .args(["logs", "--tail", tail, &container_name])
            .output_bounded(PROBE_TIMEOUT)
            .ok()?;
        Some(format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ))
    }
}

/// The consent or withdrawal a device last recorded.
/// Why Pawns is being stopped. The distinction is the whole point: only one of
/// these is the owner withdrawing their consent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StopReason {
    /// The owner turned the integration off.
    UserDisable,
    /// The supervisor is recycling the container.
    SupervisorRestart,
}

/// PURE: does this stop record a §5.8 withdrawal?
pub(crate) fn stop_records_withdrawal(reason: StopReason) -> bool {
    matches!(reason, StopReason::UserDisable)
}

pub(crate) struct ConsentRecord {
    /// `consent` or `withdrawal` — the audit vocabulary written to the log.
    pub action: String,
    /// RFC3339 UTC timestamp of that decision.
    pub happened_at: String,
}

/// The audited disclosure the device owner has to be shown (§5.4 (a)–(e)).
/// Handed to the UI so the wording exists in exactly one place.
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
pub(crate) fn consent_disclosure() -> &'static str {
    CONSENT_DISCLOSURE
}

/// Version of the wording above, recorded with every consent entry.
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
pub(crate) fn consent_wording_version() -> &'static str {
    CONSENT_WORDING_VERSION
}

/// The terms document the owner accepts, for the UI to link.
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
pub(crate) fn terms_url() -> &'static str {
    TERMS_URL
}

/// Edition of that document, recorded with every consent entry.
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
pub(crate) fn terms_version() -> &'static str {
    TERMS_VERSION
}

/// The documented headless escape hatch: `PAWNS_USER_CONSENT=accepted`.
fn consent_from_env_value(value: Option<&str>) -> bool {
    value
        .map(|v| v.trim().eq_ignore_ascii_case("accepted"))
        .unwrap_or(false)
}

/// What one rotation pass did to the consent log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct ConsentRotation {
    pub before: usize,
    pub retained: usize,
    pub archived: usize,
}

/// The last consent entry `device_id` wrote to the log at `path`.
///
/// The log is append-only and one device per line, so the newest entry for this
/// device is the decision that stands. Lines that are not usable records are
/// skipped rather than ending the scan: a half-written trailing line (power
/// loss mid-append) must not silently withdraw a consent the owner gave.
fn last_consent_entry_in(path: &Path, device_id: &str) -> Option<ConsentRecord> {
    let body = std::fs::read_to_string(path).ok()?;
    let mut found = None;
    for line in body.lines() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if value.get("device_id").and_then(|v| v.as_str()) != Some(device_id) {
            continue;
        }
        let Some(action) = value.get("action").and_then(|v| v.as_str()) else {
            continue;
        };
        found = Some(ConsentRecord {
            action: action.to_string(),
            happened_at: value
                .get("happened_at")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
        });
    }
    found
}

/// Whether `device_id`'s last recorded decision was a consent. No log, no
/// readable entry, or a withdrawal all mean no — the gate fails closed.
/// The newest consent entry across several logs.
///
/// FAIL-3: `paths[0]` is the anchored log, where every decision is written,
/// and inside one log the last line wins whatever the clock said. So a
/// decision there that is not a consent is final. Only when it holds a
/// consent (or nothing) does newest-by-`happened_at` decide, so an old consent
/// under a stale root still never outranks a newer withdrawal.
fn last_consent_entry_across(paths: &[PathBuf], device_id: &str) -> Option<ConsentRecord> {
    let mut entries = paths.iter().map(|p| last_consent_entry_in(p, device_id));
    let anchored = entries.next().flatten();
    if matches!(&anchored, Some(e) if e.action != "consent") {
        return anchored;
    }
    anchored
        .into_iter()
        .chain(entries.flatten())
        .max_by(|a, b| a.happened_at.cmp(&b.happened_at))
}

fn consent_is_active(path: &Path, device_id: &str) -> bool {
    last_consent_entry_in(path, device_id)
        .map(|e| e.action == "consent")
        .unwrap_or(false)
}

/// Append `lines` to `path`, creating it and its parent. Returns whether every
/// byte reached the file: the caller must not drop anything it could not
/// archive.
fn append_lines(path: &Path, lines: &[&str]) -> bool {
    if let Some(parent) = path.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            warn!(error = %e, "Could not create the Pawns consent archive directory");
            return false;
        }
    }
    let body = lines.iter().map(|l| format!("{}\n", l)).collect::<String>();
    match std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        Ok(mut f) => {
            use std::io::Write;
            if let Err(e) = f.write_all(body.as_bytes()) {
                warn!(error = %e, "Could not append to the Pawns consent archive");
                return false;
            }
            if let Err(e) = f.sync_all() {
                warn!(error = %e, "Could not flush the Pawns consent archive");
                return false;
            }
            true
        }
        Err(e) => {
            warn!(error = %e, "Could not open the Pawns consent archive");
            false
        }
    }
}

/// Rewrite `path` with exactly `lines`, through a temp file and a rename so a
/// reader never sees a half-written log.
fn replace_lines(path: &Path, lines: &[&str]) -> bool {
    let tmp = path.with_extension("jsonl.tmp");
    let body = lines.iter().map(|l| format!("{}\n", l)).collect::<String>();
    match std::fs::File::create(&tmp) {
        Ok(mut f) => {
            use std::io::Write;
            if let Err(e) = f.write_all(body.as_bytes()) {
                warn!(error = %e, "Could not write the rotated Pawns consent log");
                let _ = std::fs::remove_file(&tmp);
                return false;
            }
            if let Err(e) = f.sync_all() {
                warn!(error = %e, "Could not flush the rotated Pawns consent log");
                let _ = std::fs::remove_file(&tmp);
                return false;
            }
        }
        Err(e) => {
            warn!(error = %e, "Could not create the rotated Pawns consent log");
            return false;
        }
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        warn!(error = %e, "Could not swap in the rotated Pawns consent log");
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    true
}

/// Keep a device id to characters the API accepts.
fn sanitize_id(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect()
}

/// RFC3339 UTC timestamp without pulling in a date crate.
fn utc_now_rfc3339() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        y,
        m,
        d,
        tod / 3600,
        (tod % 3600) / 60,
        tod % 60
    )
}

/// Howard Hinnant's days-from-civil, inverted (proleptic Gregorian).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Classify the agent's NDJSON event stream. The last recognised event wins:
/// `balance_ready` proves the agent authenticated and is live, `not_running`
/// means it stopped sharing and carries the reason.
pub fn classify_events(logs: &str) -> PawnsState {
    let mut state = PawnsState::Unknown;
    for line in logs.lines() {
        if !line.contains("\"name\"") {
            continue;
        }
        if line.contains("\"name\":\"not_running\"") {
            state = PawnsState::Blocked(explain_block(line));
        } else if line.contains("\"name\":\"balance_ready\"")
            || line.contains("\"name\":\"running\"")
        {
            state = PawnsState::Sharing;
        } else if line.contains("\"name\":\"starting\"") && state == PawnsState::Unknown {
            state = PawnsState::Starting;
        }
    }
    state
}

/// Turn a `not_running` event into something a device owner can act on.
fn explain_block(line: &str) -> String {
    let code = json_string_field(line, "error").unwrap_or_default();
    match code.as_str() {
        "ip_used" => "Another Pawns.app peer is already sharing this network's public IP address. \
Pawns.app accepts one peer per IP, so stop the other Pawns.app instance on this network to share \
from this device."
            .to_string(),
        "" => json_string_field(line, "message")
            .unwrap_or_else(|| "Pawns.app agent reported it is not sharing".to_string()),
        other => {
            let detail = json_string_field(line, "message").unwrap_or_default();
            if detail.is_empty() {
                format!("Pawns.app agent is not sharing ({})", other)
            } else {
                format!("Pawns.app agent is not sharing ({}): {}", other, detail)
            }
        }
    }
}

/// Whether the device is actually sharing right now, from the container's state
/// and its own event stream. Proof of activity, not proof of installation: a
/// running container that the agent reports as `not_running` earns nothing.
pub fn poa_from(container_state: Option<&str>, logs: &str) -> bool {
    container_state == Some("running") && classify_events(logs) == PawnsState::Sharing
}

/// Minimal string-field reader for the agent's flat event JSON.
fn json_string_field(line: &str, key: &str) -> Option<String> {
    let needle = format!("\"{}\":\"", key);
    let start = line.find(&needle)? + needle.len();
    let rest = &line[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

#[async_trait]
impl Integration for PawnsIntegration {
    fn id(&self) -> &str {
        "pawns"
    }

    fn display_name(&self) -> &str {
        "Pawns.app"
    }

    fn check_requirements(&self) -> Result<(), String> {
        super::platform_matrix::check_host_support(self.id())
    }

    /// B3: a user who clicked the toggle may be asked to approve the Docker
    /// Desktop install once. Satisfying Docker first with that authority leaves
    /// the ordinary install path below untouched — `ensure_docker` is
    /// idempotent, so its call inside `install()` then finds Docker ready.
    /// Every other caller of `install()` (boot recovery, the Docker watcher)
    /// keeps getting Automatic, which the gate refuses without prompting.
    async fn install_for_user(&self) -> Result<()> {
        super::docker_manager::ensure_docker_with(
            crate::elevation_gate::ElevationTrigger::UserClick,
        )
        .await?;
        self.install().await
    }

    async fn install(&self) -> Result<()> {
        super::docker_manager::ensure_docker().await?;
        tokio::fs::create_dir_all(Self::partner_dir()).await?;

        info!(image = PAWNS_IMAGE, "Pulling Pawns.app CLI agent image");
        let output = crate::integrations::docker_manager::docker_command()
            .args(["pull", PAWNS_IMAGE])
            .output_bounded(LONG_TIMEOUT)?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            warn!(stderr = %stderr, "docker pull failed for Pawns.app agent");
            anyhow::bail!(
                "Could not download the Pawns.app agent image: {}",
                super::stderr_tail(&stderr, 10)
            );
        }

        let marker = serde_json::json!({
            "image": PAWNS_IMAGE,
            "pulled_at": utc_now_rfc3339(),
        });
        tokio::fs::write(Self::install_marker(), serde_json::to_vec_pretty(&marker)?).await?;
        info!("Pawns.app agent image installed");
        Ok(())
    }

    /// FAIL-13: satisfy Docker with `UserClick` authority first — mirrors
    /// `install_for_user` above. Idempotent (`ensure_docker_with` is a no-op
    /// once Docker is ready), so `start()`'s own `ensure_docker_no_install`
    /// call below then finds Docker already ready and needs no authority of
    /// its own.
    /// Chunk-3 fix: this used to call `ensure_docker_with` BEFORE any consent
    /// or credentials check, so a user who toggled Pawns on WITHOUT consent
    /// got a Docker Desktop download and a UAC prompt, and only THEN "needs
    /// your consent" — ahead of the very gate that is supposed to decide
    /// whether Pawns may do anything at all. Runs the SAME preconditions
    /// `start()` runs, in the SAME order, first — reusing the exact
    /// functions/strings, not new ones.
    async fn start_for_user(&self) -> Result<()> {
        if !Self::user_consent() {
            anyhow::bail!("{}", consent_required_status());
        }
        if let Err(reason) = self.credentials().await {
            anyhow::bail!("{}", reason);
        }

        super::docker_manager::ensure_docker_with(
            crate::elevation_gate::ElevationTrigger::UserClick,
        )
        .await?;
        self.start().await
    }

    async fn start(&self) -> Result<()> {
        if !Self::user_consent() {
            // BUG 8: short + actionable. The audited disclosure is shown by the
            // consent dialog and recorded in the consent log, per Addendum
            // §5.4/§5.8 — it is not a status message.
            anyhow::bail!("{}", consent_required_status());
        }

        let (email, password) = match self.credentials().await {
            Ok(creds) => creds,
            Err(reason) => anyhow::bail!("{}", reason),
        };

        // FAIL-13: NOT `ensure_docker()`. The supervisor's restart path
        // (`stop_for_restart` -> `start()`) is not a user gesture, and
        // `ensure_docker()`'s NotInstalled branch downloads the Docker
        // Desktop installer before the elevation gate is ever consulted — a
        // gesture-less network fetch. `ensure_docker_no_install` never
        // downloads; a real user gesture goes through `start_for_user`
        // above, which satisfies Docker with `UserClick` first.
        super::docker_manager::ensure_docker_no_install().await?;
        if !Self::install_marker().exists() {
            self.install().await?;
        }

        Self::record_start_consent();

        // Drop any container left from a previous run so the fixed name is free
        // and the agent restarts with current credentials.
        let container_name = Self::effective_container_name();
        let _ = crate::integrations::docker_manager::docker_command()
            .args(["rm", "-f", &container_name])
            .output_bounded(PROBE_TIMEOUT);

        let device_name = Self::device_name();
        let device_id = Self::device_id();
        info!(
            device_name = %device_name,
            device_id = %device_id,
            container = %container_name,
            "Starting Pawns.app agent"
        );

        let mut docker_args: Vec<String> = vec![
            "run".to_string(),
            "-d".to_string(),
            "--name".to_string(),
            container_name,
            "--restart".to_string(),
            "unless-stopped".to_string(),
        ];
        if let Some(inst) = crate::instance::active_instance() {
            docker_args.push("--hostname".to_string());
            docker_args.push(inst.identity.hostname.clone());
            if let Some(ref net) = inst.network.docker_network {
                docker_args.push("--network".to_string());
                docker_args.push(net.clone());
                if let Some(ip) = inst.network.bind_ip {
                    if !ip.is_unspecified() && !ip.is_loopback() {
                        docker_args.push("--ip".to_string());
                        docker_args.push(ip.to_string());
                    }
                }
            }
            docker_args.push("--mac-address".to_string());
            docker_args.push(inst.identity.mac_address.clone());
        }
        docker_args.extend([
            PAWNS_IMAGE.to_string(),
            format!("-email={}", email),
            format!("-password={}", password),
            format!("-device-name={}", device_name),
            format!("-device-id={}", device_id),
            "-accept-tos".to_string(),
        ]);

        // Credentials are passed as arguments because the agent takes no other
        // input; they are never logged and never written to disk.
        let output = crate::integrations::docker_manager::docker_command()
            .args(&docker_args)
            .output_bounded(LONG_TIMEOUT)?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            warn!(stderr = %stderr, "Failed to start Pawns.app agent");
            anyhow::bail!(
                "Could not start the Pawns.app agent: {}",
                super::stderr_tail(&stderr, 10)
            );
        }

        Ok(())
    }

    async fn stop(&self) -> Result<()> {
        self.stop_inner(StopReason::UserDisable).await
    }

    /// The supervisor recycling the container is not the owner withdrawing
    /// consent. Restarting after a crash, a Docker outage or a startup timeout
    /// used to append a `withdrawal` to the durable log — permanently revoking
    /// a consent nobody withdrew, and wedging the integration in
    /// "needs your consent" with `enabled` still true and no automatic way back.
    /// The Docker-outage case was the worst of it: the same outage both caused
    /// the restart and guaranteed the consent loss, because the withdrawal was
    /// written even on the error arm below.
    async fn stop_for_restart(&self) -> Result<()> {
        self.stop_inner(StopReason::SupervisorRestart).await
    }

    async fn health_check(&self) -> HealthStatus {
        if !Self::user_consent() {
            return HealthStatus::Unhealthy(consent_required_status());
        }
        if let Err(reason) = self.credentials().await {
            // Provisioning state, not a user-action demand: nothing the device
            // owner can do about it and nothing for them to enter.
            return HealthStatus::Unhealthy(reason);
        }
        if !Self::docker_available() {
            return HealthStatus::Unhealthy(super::docker_manager::status_user_message(
                super::docker_manager::docker_status(),
            ));
        }

        let state = match Self::container_state() {
            Some(s) => s,
            None => return HealthStatus::Stopped,
        };
        if state != "running" {
            let detail = Self::container_logs("20").unwrap_or_default();
            return match classify_events(&detail) {
                PawnsState::Blocked(reason) => HealthStatus::Unhealthy(reason),
                _ => HealthStatus::Unhealthy(format!("Pawns.app agent is {}", state)),
            };
        }

        // Running is not the same as sharing — the agent reports that itself.
        let logs = match Self::container_logs("50") {
            Some(l) => l,
            // Confirmed running but the log is unreadable: unverified, not healthy.
            None => return HealthStatus::Starting,
        };
        match classify_events(&logs) {
            PawnsState::Sharing => HealthStatus::Healthy,
            PawnsState::Blocked(reason) => HealthStatus::Unhealthy(reason),
            PawnsState::Starting | PawnsState::Unknown => HealthStatus::Starting,
        }
    }

    async fn check_update(&self) -> Result<Option<String>> {
        Ok(None) // the image is pulled by tag; `apply_update` re-pulls it
    }

    async fn apply_update(&self, _version: &str) -> Result<()> {
        self.install().await
    }

    fn installed_version(&self) -> Option<String> {
        if Self::install_marker().exists() {
            Some("latest".to_string())
        } else {
            None
        }
    }

    fn collect_poc_data(&self) -> PocGateData {
        // Runs synchronously inside the PoC tick, outside the health map's
        // timeout, so it must stay cheap: a filesystem check short-circuits
        // before any process spawn, and both probes below are bounded.
        let poa = if Self::install_marker().exists() {
            poa_from(
                Self::container_state().as_deref(),
                &Self::container_logs("50").unwrap_or_default(),
            )
        } else {
            false
        };
        PocGateData {
            poa,
            ..Default::default()
        }
    }

    fn requires_docker(&self) -> bool {
        true
    }
}

/// Consent-log behaviour has its own file so these tests can reach the
/// module-private log helpers without widening them for the whole crate.
#[cfg(test)]
#[path = "pawns_consent_tests.rs"]
mod pawns_consent_tests;

/// Retention/rotation of the same log, kept separate for the same reason.
#[cfg(test)]
#[path = "pawns_retention_tests.rs"]
mod pawns_retention_tests;

/// B18: a supervisor restart must not read as the owner withdrawing consent,
/// and the record must not move when the storage root does.
#[cfg(test)]
#[path = "pawns_restart_consent_tests.rs"]
mod pawns_restart_consent_tests;

/// BL-1: the exit path must not record a §5.8 withdrawal. Separate file so
/// `pawns_restart_consent_tests.rs` stays byte-identical.
#[cfg(test)]
#[path = "pawns_exit_consent_tests.rs"]
mod pawns_exit_consent_tests;

#[cfg(test)]
mod tests {
    use super::*;

    const SHARING: &str = r#"{"happened_at":"2026-08-11T21:48:52Z","name":"balance_ready","parameters":{"balance":"0.000 USD","traffic":"0.0000 GB"}}"#;
    const BLOCKED: &str = r#"{"happened_at":"2026-08-11T21:49:03Z","name":"not_running","parameters":{"error":"ip_used","message":"getting free port failed (ip has alive peer)"}}"#;
    const STARTING: &str =
        r#"{"happened_at":"2026-08-11T21:48:50Z","name":"starting","parameters":{}}"#;
    const RUNNING: &str =
        r#"{"happened_at":"2026-08-12T17:59:40Z","name":"running","parameters":{}}"#;

    #[test]
    fn reports_sharing_when_the_agent_last_reported_a_balance() {
        let logs = format!("{}\n{}\n", STARTING, SHARING);
        assert_eq!(classify_events(&logs), PawnsState::Sharing);
    }

    #[test]
    fn a_later_not_running_event_overrides_an_earlier_balance() {
        let logs = format!("{}\n{}\n{}\n", STARTING, SHARING, BLOCKED);
        match classify_events(&logs) {
            PawnsState::Blocked(reason) => {
                assert!(reason.contains("one peer per IP"), "reason was: {}", reason)
            }
            other => panic!("expected Blocked, got {:?}", other),
        }
    }

    #[test]
    fn a_recovery_after_a_block_reports_sharing_again() {
        let logs = format!("{}\n{}\n{}\n", STARTING, BLOCKED, SHARING);
        assert_eq!(classify_events(&logs), PawnsState::Sharing);
    }

    #[test]
    fn only_a_start_event_is_not_yet_sharing() {
        assert_eq!(classify_events(STARTING), PawnsState::Starting);
    }

    #[test]
    fn an_empty_or_unrecognised_log_is_unknown() {
        assert_eq!(classify_events(""), PawnsState::Unknown);
        assert_eq!(
            classify_events("pulling image\nno events here\n"),
            PawnsState::Unknown
        );
    }

    #[test]
    fn an_unknown_error_code_keeps_the_agents_own_message() {
        let line = r#"{"name":"not_running","parameters":{"error":"auth_failed","message":"invalid credentials"}}"#;
        match classify_events(line) {
            PawnsState::Blocked(reason) => {
                assert!(reason.contains("auth_failed"), "reason was: {}", reason);
                assert!(
                    reason.contains("invalid credentials"),
                    "reason was: {}",
                    reason
                );
            }
            other => panic!("expected Blocked, got {:?}", other),
        }
    }

    #[test]
    fn the_consent_disclosure_covers_every_point_the_addendum_requires() {
        let text = CONSENT_DISCLOSURE.to_lowercase();
        assert!(text.contains("routed through this device")); // (a) traffic routing
        assert!(text.contains("public ip address")); // (b) IP visibility
        assert!(text.contains("data allowance")); // (c) resource use
        assert!(text.contains("age of majority")); // (d) eligibility
        assert!(text.contains("off at any time")); // (e) how to stop
    }

    #[test]
    fn device_ids_stay_within_the_accepted_character_set() {
        assert_eq!(sanitize_id("FryStation"), "frystation");
        assert_eq!(sanitize_id("Sam's PC (2)"), "sam-s-pc--2-");
    }

    #[test]
    fn timestamps_are_rfc3339_utc() {
        let ts = utc_now_rfc3339();
        assert!(ts.ends_with('Z'), "{}", ts);
        assert_eq!(ts.len(), 20, "{}", ts);
        assert_eq!(&ts[4..5], "-");
        assert_eq!(&ts[10..11], "T");
    }

    #[test]
    fn poa_is_true_while_the_agent_reports_sharing() {
        let logs = format!("{}\n{}\n", STARTING, SHARING);
        assert!(poa_from(Some("running"), &logs));
    }

    #[test]
    fn poa_is_true_on_an_explicit_running_event() {
        let logs = format!("{}\n{}\n", STARTING, RUNNING);
        assert!(poa_from(Some("running"), &logs));
    }

    #[test]
    fn poa_is_false_while_the_ip_conflict_blocks_sharing() {
        let logs = format!("{}\n{}\n{}\n", STARTING, SHARING, BLOCKED);
        assert!(!poa_from(Some("running"), &logs));
    }

    #[test]
    fn poa_is_false_when_the_container_is_not_running() {
        let logs = format!("{}\n{}\n", STARTING, SHARING);
        assert!(!poa_from(Some("exited"), &logs));
        assert!(!poa_from(None, &logs));
    }

    #[test]
    fn poa_is_false_before_the_agent_has_reported_anything() {
        assert!(!poa_from(Some("running"), STARTING));
        assert!(!poa_from(Some("running"), ""));
    }

    #[test]
    fn civil_dates_match_known_days_since_epoch() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(19_723), (2024, 1, 1)); // leap-year boundary
        assert_eq!(civil_from_days(20_676), (2026, 8, 11));
    }

    /// Samples the real agent through the same path the PoC tick uses, and
    /// requires it to report activity while it is sharing. Opt-in for the same
    /// reasons as the lifecycle test below.
    #[tokio::test]
    #[ignore = "needs Docker, network and real Pawns.app credentials"]
    async fn pawns_live_poa_tracks_the_agent() {
        use std::sync::Arc;
        let config = Arc::new(crate::config::store::ConfigStore::new(
            std::env::temp_dir().join("fem-pawns-live-test"),
            None,
        ));
        let cfg = config.get();
        let pawns = PawnsIntegration {
            api_client: Arc::new(crate::api::client::ApiClient::new(
                cfg.api_base_url.clone(),
                cfg.effective_api_token(),
            )),
            config: config.clone(),
        };
        assert!(
            PawnsIntegration::install_marker().exists(),
            "agent not installed — run the lifecycle test first"
        );

        let mut samples = Vec::new();
        for _ in 0..15 {
            let state = PawnsIntegration::container_state();
            let logs = PawnsIntegration::container_logs("50").unwrap_or_default();
            let expected = poa_from(state.as_deref(), &logs);
            let reported = pawns.collect_poc_data().poa;
            assert_eq!(
                reported, expected,
                "collect_poc_data disagreed with the agent's own state"
            );
            samples.push((state.unwrap_or_else(|| "absent".into()), reported));
            tokio::time::sleep(std::time::Duration::from_secs(4)).await;
        }

        println!("poa samples: {:?}", samples);
        assert!(
            samples.iter().any(|(_, poa)| *poa),
            "agent never reported activity across {} samples: {:?}",
            samples.len(),
            samples
        );
    }

    /// Drives the real lifecycle against the real Docker engine and the real
    /// Pawns.app account. Opt-in (`cargo test -- --ignored pawns_live`) because
    /// it needs Docker, network, and a registered device whose own token can
    /// fetch the shared Pawns.app account from hardwareapi — CI has none of
    /// those.
    #[tokio::test]
    #[ignore = "needs Docker, network and a registered device"]
    async fn pawns_live_lifecycle() {
        use std::sync::Arc;
        let config = Arc::new(crate::config::store::ConfigStore::new(
            std::env::temp_dir().join("fem-pawns-live-test"),
            None,
        ));
        let cfg = config.get();
        let pawns = PawnsIntegration {
            api_client: Arc::new(crate::api::client::ApiClient::new(
                cfg.api_base_url.clone(),
                cfg.effective_api_token(),
            )),
            config: config.clone(),
        };

        pawns
            .install()
            .await
            .expect("install should pull the agent image");
        assert_eq!(pawns.installed_version().as_deref(), Some("latest"));

        pawns.start().await.expect("start should launch the agent");
        assert_eq!(
            PawnsIntegration::container_state().as_deref(),
            Some("running"),
            "agent container should be running after start"
        );

        // The agent authenticates a few seconds after launch; poll until it
        // reports something conclusive rather than asserting on a race.
        let mut observed = Vec::new();
        for _ in 0..12 {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            let health = pawns.health_check().await;
            observed.push(health.clone());
            if !matches!(health, HealthStatus::Starting) {
                break;
            }
        }
        let last = observed.last().expect("at least one health check");
        assert!(
            !matches!(last, HealthStatus::Stopped),
            "agent stopped unexpectedly; observed: {:?}",
            observed
        );

        let logs = PawnsIntegration::container_logs("100").unwrap_or_default();
        assert!(
            logs.contains("balance_ready"),
            "agent never authenticated; logs: {}",
            logs
        );

        let consent_log = std::fs::read_to_string(PawnsIntegration::consent_log())
            .expect("start should have written a consent record");
        assert!(consent_log.contains("\"action\":\"consent\""));

        pawns.stop().await.expect("stop should remove the agent");
        assert_eq!(
            PawnsIntegration::container_state(),
            None,
            "container should be gone after stop"
        );
        let consent_log = std::fs::read_to_string(PawnsIntegration::consent_log()).unwrap();
        assert!(consent_log.contains("\"action\":\"withdrawal\""));
    }
}

#[cfg(test)]
mod account_credential_tests {
    use crate::api::types::CredentialInfo;

    /// E5: the device owner was told to set two environment variables that no
    /// Settings field could ever satisfy. Devices share Fry Networks' own
    /// Pawns.app account, delivered by hardwareapi, so the client must never
    /// read those variables again.
    #[test]
    fn the_integration_never_reads_pawns_credentials_from_the_environment() {
        let source = include_str!("pawns.rs");
        assert!(!source.contains("std::env::var(\"PAWNS_EMAIL\")"));
        assert!(!source.contains("std::env::var(\"PAWNS_PASSWORD\")"));
        assert!(!source.contains("env::var(\"PAWNS_EMAIL\")"));
        assert!(!source.contains("env::var(\"PAWNS_PASSWORD\")"));
    }

    /// The dead-end wording is gone; a device with no account provisioned yet
    /// is told it needs to do nothing.
    #[test]
    fn no_user_action_wording_survives() {
        let source = include_str!("pawns.rs");
        // Assembled at runtime: a contiguous literal here would appear in this
        // very file and the guard would match itself.
        let dead_end = format!("{} PAWNS_EMAIL and PAWNS_PASSWORD", "Set");
        assert!(!source.contains(&dead_end));
        assert!(source.contains("no action needed"));
    }

    #[test]
    fn credentials_response_carries_the_shared_pawns_account() {
        let body = r#"{
            "miner_key": "FEM-TEST",
            "algo_address": "ADDR",
            "pawns_account_email": "shared@example.test",
            "pawns_account_password": "s3cret-value"
        }"#;
        let info: CredentialInfo = serde_json::from_str(body).expect("deserialises");
        assert_eq!(
            info.pawns_account_email.as_deref(),
            Some("shared@example.test")
        );
        assert_eq!(info.pawns_account_password.as_deref(), Some("s3cret-value"));
    }

    /// A shared or bootstrap token gets a response without those fields; the
    /// client must treat that as "not provisioned", not as a parse failure.
    #[test]
    fn credentials_response_without_the_account_still_parses() {
        let body = r#"{"miner_key":"FEM-TEST","algo_address":"ADDR"}"#;
        let info: CredentialInfo = serde_json::from_str(body).expect("deserialises");
        assert!(info.pawns_account_email.is_none());
        assert!(info.pawns_account_password.is_none());
    }
}

/// BUG 8 (minerman): "Pawns shows a consent/terms wall instead of auto-enabling."
///
/// The consent GATE itself is a deliberate compliance control — Pawns.app CLI
/// Addendum §5.2–5.4 requires a separate, explicit consent action from the
/// device owner before the agent starts, and §5.8 requires a durable record.
/// It is backed by 68 tests and six dedicated commits. Auto-accepting it would
/// breach the Addendum, so the gate is NOT being removed.
///
/// What WAS wrong is the presentation: `start()` and `health_check()` both
/// formatted the entire ~600-character legal disclosure into the status string.
/// `awaitsUserSetup()` only matches Storj, so Pawns fell through to the
/// `else` branch in IntCard and rendered a red "Unhealthy" badge with a wall of
/// legal text in the card body — reappearing at every boot via startup
/// recovery with a `Start failed: ` prefix. That is the "wall" in the report.
///
/// The audited wording still appears verbatim where the Addendum requires it:
/// the consent RECORD (`pawns.rs` consent-log `wording` field) and the consent
/// DIALOG (`consent_disclosure()` served by `check_consent`). Only the status
/// line is shortened.
#[cfg(test)]
mod bug8_consent_presentation_tests {
    use super::*;

    #[test]
    fn the_status_line_is_short_enough_to_read_on_a_card() {
        let msg = consent_required_status();
        assert!(
            msg.len() < 120,
            "a status line must not be a wall of text ({} chars): {msg}",
            msg.len()
        );
    }

    #[test]
    fn the_status_line_tells_the_user_exactly_what_to_do() {
        let msg = consent_required_status().to_lowercase();
        assert!(msg.contains("pawns"), "must name the integration");
        assert!(
            msg.contains("review") || msg.contains("enable") || msg.contains("consent"),
            "must point at the one action that clears it"
        );
    }

    /// The compliance guarantee: shortening the STATUS must not shorten the
    /// DISCLOSURE. The audited §5.4(a)-(e) wording is what gets recorded and
    /// what the dialog shows, and it must stay whole.
    #[test]
    fn the_audited_disclosure_is_untouched_and_still_covers_the_addendum() {
        let d = consent_disclosure();
        assert!(d.len() > 400, "the audited disclosure must remain complete");
        let lower = d.to_lowercase();
        for required in [
            "routed through this device",
            "public ip address",
            "data allowance",
            "age of majority",
            "off at any time",
        ] {
            assert!(
                lower.contains(required),
                "Addendum point missing: {required}"
            );
        }
    }

    /// The status line must NOT be the disclosure — that substitution is the bug.
    #[test]
    fn the_status_line_is_not_the_disclosure() {
        assert_ne!(consent_required_status(), consent_disclosure());
        assert!(
            !consent_required_status().contains("age of majority"),
            "BUG 8: the legal disclosure must not be used as a status message"
        );
    }
}

/// FAIL-3: the anchored consent log decides; the start-consent record goes there.
#[cfg(test)]
#[path = "pawns_anchored_consent_tests.rs"]
mod pawns_anchored_consent_tests;

/// FAIL-13: the automatic restart path must never reach a Docker Desktop
/// download. Separate file so the consent test files above stay
/// byte-identical.
#[cfg(test)]
#[path = "pawns_no_install_docker_tests.rs"]
mod pawns_no_install_docker_tests;

/// c5 F7: pins R29-P1 and R29-P2 (start() always runs the no-install check).
#[cfg(test)]
#[path = "pawns_c5_start_pin_tests.rs"]
mod pawns_c5_start_pin_tests;
