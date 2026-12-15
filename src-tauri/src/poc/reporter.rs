use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use chrono::Utc;
use tracing::{info, warn};

use crate::api::client::{ApiClient, ApiError};
use crate::api::types::{
    ApiIntegrationStatus, ApiPocHardwareDoc, ApiPocSlot, ApiSoftwareInfo, PocDocumentWrapper,
};
use crate::integrations::{HealthStatus, IntegrationRegistry};
use crate::poc::gates::check_gates;

const SLOTS_PER_DAY: u32 = 144;
const SLOT_INTERVAL_MINUTES: u32 = 10;

/// Per-integration ceiling for one health check inside a reporting tick.
/// Must stay below the 60s tick so a slow check delays one report at most.
const HEALTH_CHECK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(45);

/// Calculate the slot number (0-143) for a given UTC timestamp.
pub fn slot_number_for(dt: chrono::DateTime<Utc>) -> u32 {
    let minutes_since_midnight = dt.hour() * 60 + dt.minute();
    (minutes_since_midnight / SLOT_INTERVAL_MINUTES) % SLOTS_PER_DAY
}

/// Canonical UTC calendar date key (`YYYY-MM-DD`) paired with [`slot_number_for`]
/// so slot `0..143` maps 1:1 to `00:00–23:59 UTC` of the same cache file.
pub fn utc_date_key(dt: chrono::DateTime<Utc>) -> String {
    dt.format("%Y-%m-%d").to_string()
}

/// Calculate the current slot number (0-143) in UTC.
pub fn current_slot_number() -> u32 {
    slot_number_for(Utc::now())
}

use chrono::Timelike;

/// Compute health status for each integration by calling health_check().
///
/// Uses block_in_place + Handle::block_on per-integration to bridge async health_check()
/// through the std::sync::Mutex-guarded registry. Each integration's health check holds the
/// registry lock synchronously (no lock across await). Disabled integrations get Stopped.
///
/// Requires multi-threaded tokio runtime (Tauri 2 default).
pub fn compute_health_map(
    registry: &Arc<Mutex<IntegrationRegistry>>,
) -> HashMap<String, HealthStatus> {
    compute_health_map_with_timeout(registry, HEALTH_CHECK_TIMEOUT)
}

/// Timeout-parameterised core of [`compute_health_map`] so the stall guard is
/// testable without waiting the production ceiling.
pub fn compute_health_map_with_timeout(
    registry: &Arc<Mutex<IntegrationRegistry>>,
    health_timeout: std::time::Duration,
) -> HashMap<String, HealthStatus> {
    let ids_and_enabled: Vec<(String, bool)> = {
        let reg = registry.lock().unwrap();
        reg.list()
            .iter()
            .map(|i| {
                let id = i.id().to_string();
                let enabled = reg.is_enabled(&id);
                (id, enabled)
            })
            .collect()
    };

    let mut map = HashMap::new();
    let mut to_check: Vec<(String, std::sync::Arc<dyn crate::integrations::Integration>)> =
        Vec::new();
    {
        let reg = registry.lock().unwrap();
        for (id, enabled) in &ids_and_enabled {
            if !*enabled {
                map.insert(id.clone(), HealthStatus::Stopped);
                continue;
            }
            match reg.get(id) {
                Some(integration) => to_check.push((id.clone(), integration)),
                None => {
                    map.insert(id.clone(), HealthStatus::Unknown);
                }
            }
        }
    }

    // Two guards cover two different stalls, and they are not interchangeable:
    // this tokio timeout only fires while the check is AWAITING (network, sleep),
    // because a synchronous child-process wait never yields to the runtime —
    // that case is bounded by platform::output_bounded's own wall clock.
    // Together they mean a stalled check degrades ITS integration instead of
    // wedging the reporting tick (v0.4.8 froze for 4.5h this way). Checks run
    // CONCURRENTLY so the tick's worst case is one timeout, not N serially.
    let results =
        tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(async {
                let mut tasks = Vec::with_capacity(to_check.len());
                for (id, integration) in to_check {
                    tasks.push(tokio::spawn(async move {
                        let status =
                            match tokio::time::timeout(health_timeout, integration.health_check())
                                .await
                            {
                                Ok(status) => status,
                                Err(_) => {
                                    warn!(
                                        integration = id.as_str(),
                                        secs = health_timeout.as_secs(),
                                        "health check timed out"
                                    );
                                    HealthStatus::Unhealthy("health check timed out".to_string())
                                }
                            };
                        (id, status)
                    }));
                }
                let mut out = Vec::with_capacity(tasks.len());
                for task in tasks {
                    match task.await {
                        Ok(pair) => out.push(pair),
                        Err(e) => warn!(error = %e, "health check task failed"),
                    }
                }
                out
            })
        });
    for (id, status) in results {
        map.insert(id, status);
    }
    map
}

/// Build a PocHardwareDoc from current registry state and pre-computed health.
///
/// Reward scalars (proportion, multiplier, per-integration healthy) use Healthy-only counting.
/// Display fields (active_count, tools_count, tools_active, enabled) remain enabled-based.
pub fn build_poc_doc(
    miner_key: &str,
    registry: &IntegrationRegistry,
    health_map: &HashMap<String, HealthStatus>,
) -> ApiPocHardwareDoc {
    build_poc_doc_at(miner_key, registry, health_map, Utc::now())
}

/// Timestamp-explicit variant of [`build_poc_doc`] so callers (PoC tick loop)
/// can stamp slot number and local cache UTC date from the exact same `Utc`
/// instant without midnight-boundary skew across retry sleeps.
pub fn build_poc_doc_at(
    miner_key: &str,
    registry: &IntegrationRegistry,
    health_map: &HashMap<String, HealthStatus>,
    at: chrono::DateTime<Utc>,
) -> ApiPocHardwareDoc {
    let gates = check_gates(registry);
    let slot_number = slot_number_for(at);

    let mut integrations = HashMap::new();
    for integration in registry.list() {
        let id = integration.id().to_string();
        let enabled = registry.is_enabled(&id);
        let health = health_map
            .get(&id)
            .cloned()
            .unwrap_or(HealthStatus::Unknown);
        let healthy = matches!(health, HealthStatus::Healthy);
        integrations.insert(
            id,
            ApiIntegrationStatus {
                enabled,
                healthy,
                version: None,
            },
        );
    }

    // Reward scalars — Healthy-only
    let healthy_count = health_map
        .values()
        .filter(|s| matches!(s, HealthStatus::Healthy))
        .count() as u32;
    let total_count = registry.total_count();
    // Denominator is what this machine can actually run, not everything in the
    // registry. Dividing by total_count docks users for integrations their
    // hardware rules out, so shipping one nobody can run would quietly cut
    // every user's multiplier.
    let available_count = registry.available_count();
    // healthy_count spans every integration, but the denominator excludes the
    // ones this machine cannot run — so a still-Healthy integration whose
    // requirements have since lapsed (a farmer on a volume that dropped below
    // its minimum) could push this above 1.0. The server clamps to [0,1]
    // anyway; submitting a number above 1.0 would just be a false claim.
    let proportion = if available_count == 0 {
        0.0
    } else {
        (healthy_count as f64 / available_count as f64).min(1.0)
    };

    // BUG 13: the slot's `multiplier` is a PASS/FAIL gate signal, not a scaled
    // proportion. It previously reused `proportion` directly, so a device
    // running 3 of 9 possible integrations — all of them healthy — submitted
    // a 0.333 multiplier instead of the full 1.0 its healthy work earned.
    // `active_count`/`total_count`/`proportion` already carry the partial-
    // participation figures the dashboard's own breakdown displays
    // correctly; scaling THIS field by the same ratio double-counted partial
    // participation into the reward math. Any real, healthy contribution
    // earns the full gate-pass multiplier.
    let multiplier = if healthy_count > 0 { 1.0 } else { 0.0 };

    // Display fields — enabled-based (unchanged)
    let active_count = registry.enabled_count();
    let active_tools: Vec<String> = registry
        .list()
        .iter()
        .filter(|i| registry.is_enabled(i.id()))
        .map(|i| i.id().to_string())
        .collect();

    let slot = ApiPocSlot {
        slot_number,
        data: gates.data,
        online: gates.online,
        mac_match: gates.mac_match,
        pol: gates.pol,
        poi: gates.poi,
        poa: gates.poa,
        tools_active: active_tools,
        tools_count: active_count,
        multiplier,
    };

    ApiPocHardwareDoc {
        miner_key: miner_key.to_string(),
        miner_type: "FEM".to_string(),
        integrations,
        active_count,
        total_count,
        proportion,
        slots: vec![slot],
        // Same constants the installation heartbeat reports (commands/device.rs).
        software: Some(ApiSoftwareInfo {
            os: std::env::consts::OS.to_string(),
            poc_version_installed: "1.0.0".to_string(),
            software_version_installed: env!("CARGO_PKG_VERSION").to_string(),
        }),
    }
}

/// R39 + R6: Classified verdict for a PoC hardware PUT response.
/// Local PoC slot cache (`1..144`) may ONLY be appended when `accepted == true`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PocSubmitVerdict {
    pub accepted: bool,
    pub unregistered_key: bool,
    pub unregistered_key_reason: Option<String>,
    pub rejection_reason: Option<String>,
}

fn body_indicates_unregistered_key(body: &str) -> Option<String> {
    let trimmed = body.trim();
    if trimmed.is_empty() || trimmed.starts_with('<') {
        // Ignore empty bodies and HTML WAF/CDN error pages.
        return None;
    }
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
        // Explicit server confirmation that the key IS registered always wins.
        if val.get("registered").and_then(|v| v.as_bool()) == Some(true) {
            return None;
        }
        if val.get("registered").and_then(|v| v.as_bool()) == Some(false) {
            let detail = val
                .get("detail")
                .or_else(|| val.get("message"))
                .or_else(|| val.get("reason"))
                .or_else(|| val.get("error"))
                .or_else(|| val.get("registration_status"))
                .and_then(|v| v.as_str())
                .unwrap_or("UNREGISTERED_KEY: backend reports registered=false");
            return Some(detail.to_string());
        }
        for field in [
            "registration_status",
            "code",
            "error",
            "error_code",
            "status",
            "detail",
            "message",
        ] {
            if let Some(s) = val.get(field).and_then(|v| v.as_str()) {
                let upper = s.to_uppercase();
                if upper.contains("UNREGISTERED_KEY")
                    || upper.contains("UNREGISTERED")
                    || upper.contains("NOT REGISTERED")
                    || upper.contains("UNKNOWN MINER")
                {
                    return Some(s.to_string());
                }
            }
        }
        return None;
    }
    let upper = trimmed.to_uppercase();
    if upper.contains("UNREGISTERED_KEY")
        || upper.contains("NOT REGISTERED")
        || upper.contains("UNKNOWN MINER")
    {
        return Some(trimmed.chars().take(200).collect());
    }
    None
}

/// R39: Check if an API error (from PoC PUT or installation registration)
/// indicates that the backend does not recognize this miner key as registered.
///
/// HTTP 403 is treated as unregistered ONLY when the response body explicitly
/// indicates an unregistered key (preserving stale-token 403 recovery and
/// avoiding false positives on WAF/CDN HTML 403 pages). HTTP 404 ignores HTML
/// CDN/proxy error pages.
pub fn is_unregistered_key_error(err: &ApiError) -> Option<String> {
    match err {
        ApiError::HttpStatus(404, body) => {
            if body.trim().starts_with('<') {
                return None;
            }
            if let Some(reason) = body_indicates_unregistered_key(body) {
                Some(format!("HTTP 404: {reason}"))
            } else {
                Some(err.to_string())
            }
        }
        ApiError::HttpStatus(code, body) => {
            body_indicates_unregistered_key(body).map(|reason| format!("HTTP {code}: {reason}"))
        }
        _ => None,
    }
}

/// R6 + M2: Check whether a 2xx response body rejects the PoC submission:
/// - HTML error/WAF/CDN/captive-portal pages (`<...`),
/// - JSON `{"ok":false}`, `{"accepted":false}`, `{"success":false}`,
/// - JSON `{"status":"rejected"|"error"|"failed"|"denied"}`,
/// - JSON with a non-null, non-empty, non-false `"error"` field.
fn body_indicates_rejection(body: &str) -> Option<String> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('<') {
        return Some("unexpected HTML response body on PoC submission".to_string());
    }
    let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) else {
        return None;
    };
    let extract_detail = |fallback: &str| -> String {
        for key in ["detail", "message", "reason", "error", "status"] {
            if let Some(s) = val.get(key).and_then(|v| v.as_str()) {
                let t = s.trim();
                if !t.is_empty() {
                    return t.to_string();
                }
            }
        }
        fallback.to_string()
    };

    if val.get("ok").and_then(|v| v.as_bool()) == Some(false)
        || val.get("accepted").and_then(|v| v.as_bool()) == Some(false)
        || val.get("success").and_then(|v| v.as_bool()) == Some(false)
    {
        return Some(extract_detail("PoC submission rejected by server"));
    }
    if let Some(status) = val.get("status").and_then(|v| v.as_str()) {
        let lower = status.trim().to_ascii_lowercase();
        if matches!(lower.as_str(), "error" | "rejected" | "failed" | "denied") {
            return Some(extract_detail(&format!("PoC status={lower}")));
        }
    }
    if let Some(err_val) = val.get("error") {
        let has_err = match err_val {
            serde_json::Value::Null => false,
            serde_json::Value::Bool(b) => *b,
            serde_json::Value::String(s) => !s.trim().is_empty(),
            _ => true,
        };
        if has_err {
            return Some(extract_detail(&format!("server error: {err_val}")));
        }
    }
    None
}

/// R39 + R6: Classify a PoC submission outcome (`Result<String, ApiError>`).
/// Only a 2xx response without `registered: false` / `UNREGISTERED_KEY` and
/// without explicit JSON/HTML rejection is accepted.
pub fn classify_poc_response(result: &Result<String, ApiError>) -> PocSubmitVerdict {
    match result {
        Ok(body) => {
            if let Some(reason) = body_indicates_unregistered_key(body) {
                PocSubmitVerdict {
                    accepted: false,
                    unregistered_key: true,
                    unregistered_key_reason: Some(reason.clone()),
                    rejection_reason: Some(reason),
                }
            } else if let Some(reason) = body_indicates_rejection(body) {
                PocSubmitVerdict {
                    accepted: false,
                    unregistered_key: false,
                    unregistered_key_reason: None,
                    rejection_reason: Some(reason),
                }
            } else {
                PocSubmitVerdict {
                    accepted: true,
                    unregistered_key: false,
                    unregistered_key_reason: None,
                    rejection_reason: None,
                }
            }
        }
        Err(err) => {
            if let Some(reason) = is_unregistered_key_error(err) {
                PocSubmitVerdict {
                    accepted: false,
                    unregistered_key: true,
                    unregistered_key_reason: Some(reason.clone()),
                    rejection_reason: Some(reason),
                }
            } else {
                PocSubmitVerdict {
                    accepted: false,
                    unregistered_key: false,
                    unregistered_key_reason: None,
                    rejection_reason: Some(err.to_string()),
                }
            }
        }
    }
}

/// R39 + R6: Append a PoC slot to the local cache ONLY when the backend accepted it.
/// Returns `Ok(true)` if appended, `Ok(false)` if suppressed due to rejection/unregistered key.
#[cfg_attr(not(test), allow(dead_code))]
pub fn record_poc_slot_if_accepted(
    cache: &crate::poc::cache::PocCache,
    slot: &ApiPocSlot,
    verdict: &PocSubmitVerdict,
) -> anyhow::Result<bool> {
    record_poc_slot_if_accepted_at(cache, Utc::now(), slot, verdict)
}

/// R6: Timestamp-pinned variant of [`record_poc_slot_if_accepted`] so a slot
/// built before UTC midnight lands in its own UTC day file even if a 5s retry
/// finishes after 00:00:00 UTC.
pub fn record_poc_slot_if_accepted_at(
    cache: &crate::poc::cache::PocCache,
    at: chrono::DateTime<Utc>,
    slot: &ApiPocSlot,
    verdict: &PocSubmitVerdict,
) -> anyhow::Result<bool> {
    if !verdict.accepted {
        return Ok(false);
    }
    cache.append_at(at, slot)?;
    Ok(true)
}

/// R6: Classify a backlog-retry PUT response and append to the local UTC cache
/// for `date` ONLY when the backend accepted it.
pub fn record_backlog_slot_if_accepted(
    cache: &crate::poc::cache::PocCache,
    date: &str,
    slot: &ApiPocSlot,
    result: &Result<String, ApiError>,
) -> anyhow::Result<PocSubmitVerdict> {
    let verdict = classify_poc_response(result);
    if verdict.accepted {
        cache.append_for_date(date, slot)?;
    }
    Ok(verdict)
}

/// Submit PoC data to hardwareapi
#[allow(dead_code)] // Phase 3: async PoC submission
pub async fn submit_poc(
    client: &ApiClient,
    miner_key: &str,
    registry: &Arc<Mutex<IntegrationRegistry>>,
) -> Result<(), ApiError> {
    let health_map = compute_health_map(registry);
    let doc = {
        let reg = registry.lock().unwrap();
        build_poc_doc(miner_key, &reg, &health_map)
    };
    let slot = current_slot_number();

    info!(
        miner_key = miner_key,
        slot = slot,
        proportion = doc.proportion,
        active = doc.active_count,
        total = doc.total_count,
        "Submitting PoC data"
    );

    let wrapped = PocDocumentWrapper { document: doc };
    match client
        .put_json(&format!("/PoC/{}/hardware", miner_key), &wrapped)
        .await
    {
        Ok(()) => {
            info!(miner_key = miner_key, slot = slot, "PoC submitted");
            Ok(())
        }
        Err(e) => {
            warn!(miner_key = miner_key, error = %e, "PoC submission failed");
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::integrations::{Integration, PocGateData};
    use anyhow::Result;
    use async_trait::async_trait;

    /// Minimal integration whose availability we control, so the denominator
    /// can be tested without touching real disks or partner binaries.
    struct FakeIntegration {
        id: &'static str,
        blocked: Option<&'static str>,
    }

    #[async_trait]
    impl Integration for FakeIntegration {
        fn id(&self) -> &str {
            self.id
        }
        fn display_name(&self) -> &str {
            self.id
        }
        async fn install(&self) -> Result<()> {
            Ok(())
        }
        async fn start(&self) -> Result<()> {
            Ok(())
        }
        async fn stop(&self) -> Result<()> {
            Ok(())
        }
        async fn health_check(&self) -> HealthStatus {
            HealthStatus::Healthy
        }
        async fn check_update(&self) -> Result<Option<String>> {
            Ok(None)
        }
        fn collect_poc_data(&self) -> PocGateData {
            PocGateData::default()
        }
        fn check_requirements(&self) -> Result<(), String> {
            match self.blocked {
                Some(reason) => Err(reason.to_string()),
                None => Ok(()),
            }
        }
    }

    fn registry_with(specs: &[(&'static str, Option<&'static str>)]) -> IntegrationRegistry {
        let mut reg = IntegrationRegistry::new();
        for (id, blocked) in specs {
            reg.register(Arc::new(FakeIntegration {
                id,
                blocked: *blocked,
            }));
        }
        reg
    }

    fn healthy_map(ids: &[&str]) -> HashMap<String, HealthStatus> {
        ids.iter()
            .map(|id| (id.to_string(), HealthStatus::Healthy))
            .collect()
    }

    #[test]
    fn available_count_excludes_integrations_this_machine_cannot_run() {
        let reg = registry_with(&[("a", None), ("b", None), ("c", Some("needs 900 GB"))]);
        assert_eq!(reg.total_count(), 3);
        assert_eq!(reg.available_count(), 2);
    }

    #[test]
    fn proportion_divides_by_available_not_total() {
        // Two healthy out of three registered, one of which this machine can
        // never run. Dividing by total would report 0.667 and quietly dock the
        // user for hardware they do not have; the honest figure is 1.0.
        let reg = registry_with(&[("a", None), ("b", None), ("c", Some("needs 900 GB"))]);
        let doc = build_poc_doc("FEM-TEST", &reg, &healthy_map(&["a", "b"]));
        assert_eq!(doc.proportion, 1.0, "got {}", doc.proportion);
        assert_eq!(doc.slots[0].multiplier, 1.0);
    }

    #[test]
    fn proportion_is_unchanged_when_everything_is_runnable() {
        let reg = registry_with(&[("a", None), ("b", None), ("c", None), ("d", None)]);
        let doc = build_poc_doc("FEM-TEST", &reg, &healthy_map(&["a"]));
        assert_eq!(doc.proportion, 0.25);
    }

    #[test]
    fn all_unavailable_yields_zero_not_a_divide_by_zero() {
        let reg = registry_with(&[("a", Some("dead")), ("b", Some("dead"))]);
        let doc = build_poc_doc("FEM-TEST", &reg, &HashMap::new());
        assert_eq!(doc.proportion, 0.0);
    }

    #[test]
    fn poc_doc_reports_the_software_version_block() {
        // The server eligibility gate fail-closes without software.poc_version_installed;
        // v0.2.19..v0.4.8 omitted the block and zeroed FEM rewards fleet-wide.
        let reg = registry_with(&[("a", None)]);
        let doc = build_poc_doc("FEM-TEST", &reg, &healthy_map(&["a"]));
        let software = doc.software.expect("software block must be present");
        assert_eq!(software.poc_version_installed, "1.0.0");
        assert_eq!(
            software.software_version_installed,
            env!("CARGO_PKG_VERSION")
        );
        assert!(!software.os.is_empty());
    }

    #[test]
    fn total_count_still_reports_the_whole_registry() {
        // total_count remains the registry size — only the denominator moved.
        let reg = registry_with(&[("a", None), ("b", Some("needs 900 GB"))]);
        let doc = build_poc_doc("FEM-TEST", &reg, &healthy_map(&["a"]));
        assert_eq!(doc.total_count, 2);
    }

    /// BUG 13 (Discord: dashboard breakdown math was right, but the reward
    /// multiplier this document actually submits was wrong): 3 of 9 possible
    /// integrations running, all healthy, must earn the FULL gate-pass
    /// multiplier — not a 0.333 slice scaled by how many of the 9 are
    /// running. `proportion` (0.333 here) is the correct, separate figure
    /// the dashboard's own partial-participation breakdown already uses.
    #[test]
    fn three_of_nine_healthy_earns_the_full_multiplier_not_a_third() {
        let reg = registry_with(&[
            ("a", None),
            ("b", None),
            ("c", None),
            ("d", None),
            ("e", None),
            ("f", None),
            ("g", None),
            ("h", None),
            ("i", None),
        ]);
        let doc = build_poc_doc("FEM-TEST", &reg, &healthy_map(&["a", "b", "c"]));
        assert_eq!(
            doc.proportion,
            3.0 / 9.0,
            "fixture sanity check — got {}",
            doc.proportion
        );
        assert_eq!(
            doc.slots[0].multiplier, 1.0,
            "3 of 9 healthy must earn the full multiplier, got {}",
            doc.slots[0].multiplier
        );
    }

    #[test]
    fn zero_healthy_earns_no_multiplier() {
        let reg = registry_with(&[("a", None), ("b", None)]);
        let doc = build_poc_doc("FEM-TEST", &reg, &HashMap::new());
        assert_eq!(doc.slots[0].multiplier, 0.0);
    }
}

#[cfg(test)]
mod health_timeout_tests {
    use super::*;
    use crate::integrations::{Integration, PocGateData};
    use anyhow::Result;
    use async_trait::async_trait;

    /// Integration whose health check never returns — models a docker CLI call
    /// wedged on a dead daemon (v0.4.8 froze the reporting tick for 4.5h).
    struct HangingIntegration;

    #[async_trait]
    impl Integration for HangingIntegration {
        fn id(&self) -> &str {
            "hanger"
        }
        fn display_name(&self) -> &str {
            "hanger"
        }
        async fn install(&self) -> Result<()> {
            Ok(())
        }
        async fn start(&self) -> Result<()> {
            Ok(())
        }
        async fn stop(&self) -> Result<()> {
            Ok(())
        }
        async fn health_check(&self) -> HealthStatus {
            tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
            HealthStatus::Healthy
        }
        async fn check_update(&self) -> Result<Option<String>> {
            Ok(None)
        }
        fn collect_poc_data(&self) -> PocGateData {
            PocGateData::default()
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn hanging_health_check_degrades_that_integration_only() {
        let mut reg = IntegrationRegistry::new();
        reg.register(Arc::new(HangingIntegration));
        reg.set_enabled("hanger", true);
        let registry = Arc::new(Mutex::new(reg));

        let started = std::time::Instant::now();
        let map = tokio::task::spawn_blocking(move || {
            compute_health_map_with_timeout(&registry, std::time::Duration::from_millis(200))
        })
        .await
        .expect("compute_health_map must return, not hang");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(3),
            "took {:?} — stall guard did not fire",
            started.elapsed()
        );

        match map.get("hanger") {
            Some(HealthStatus::Unhealthy(reason)) => {
                assert!(reason.contains("timed out"), "got {reason}")
            }
            other => panic!("expected Unhealthy(timed out), got {other:?}"),
        }
    }
}

#[cfg(test)]
mod health_concurrency_tests {
    use super::*;
    use crate::integrations::{Integration, PocGateData};
    use anyhow::Result;
    use async_trait::async_trait;

    /// Health check that always outlives the ceiling.
    struct SlowIntegration(&'static str);

    #[async_trait]
    impl Integration for SlowIntegration {
        fn id(&self) -> &str {
            self.0
        }
        fn display_name(&self) -> &str {
            self.0
        }
        async fn install(&self) -> Result<()> {
            Ok(())
        }
        async fn start(&self) -> Result<()> {
            Ok(())
        }
        async fn stop(&self) -> Result<()> {
            Ok(())
        }
        async fn health_check(&self) -> HealthStatus {
            tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
            HealthStatus::Healthy
        }
        async fn check_update(&self) -> Result<Option<String>> {
            Ok(None)
        }
        fn collect_poc_data(&self) -> PocGateData {
            PocGateData::default()
        }
    }

    /// Serial evaluation would cost N × timeout; concurrent costs ~1 × timeout.
    /// Guards the reviewer's "10 integrations × 45s = 450s still wedges the
    /// tick" finding.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn stalled_checks_do_not_stack_across_integrations() {
        let mut reg = IntegrationRegistry::new();
        for id in ["a", "b", "c", "d", "e", "f"] {
            reg.register(Arc::new(SlowIntegration(id)));
            reg.set_enabled(id, true);
        }
        let registry = Arc::new(Mutex::new(reg));
        let per_check = std::time::Duration::from_millis(500);

        let started = std::time::Instant::now();
        let map = tokio::task::spawn_blocking(move || {
            compute_health_map_with_timeout(&registry, per_check)
        })
        .await
        .expect("must return");
        let elapsed = started.elapsed();

        assert_eq!(map.len(), 6);
        assert!(
            map.values()
                .all(|s| matches!(s, HealthStatus::Unhealthy(r) if r.contains("timed out"))),
            "all six should time out: {map:?}"
        );
        // Serial would be ~3s (6 × 500ms); concurrent stays near one timeout.
        assert!(
            elapsed < per_check * 3,
            "took {elapsed:?} for 6 stalled checks — evaluation is not concurrent"
        );
    }
}

#[cfg(test)]
#[path = "r39_unregistered_poc_tests.rs"]
mod r39_unregistered_poc_tests;
