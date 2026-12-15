use std::time::Duration;

use rand::rngs::OsRng;
use rand::RngCore;
use serde::Serialize;

use crate::api::types::InstallationHeartbeat;

/// Walk an error's source chain into a single diagnostic string.
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
fn format_error_chain(err: &dyn std::error::Error) -> String {
    let mut msg = err.to_string();
    let mut source = err.source();
    while let Some(cause) = source {
        msg.push_str(" → ");
        msg.push_str(&cause.to_string());
        source = cause.source();
    }
    msg
}

#[derive(Debug, Serialize)]
pub struct DeviceInfo {
    pub miner_key: Option<String>,
    pub wallet_address: Option<String>,
    pub device_name: Option<String>,
    /// Unchanged meaning: `miner_key.is_some()`. Tightening this would route a
    /// half-registered device back into the Wizard (BUG 10/RC4).
    pub registered: bool,
    /// BUG 10/RC4: true only when the server confirmed an installation. The UI
    /// uses this to show "finishing registration" instead of silently
    /// pretending a half-registered device is done.
    pub registration_complete: bool,
    /// R39: true when migration auto-generated a temporary unregistered FEM key.
    pub key_auto_generated_unregistered: bool,
    /// R40: sibling legacy keys detected on this PC during migration.
    pub linked_legacy_keys: Vec<String>,
}

fn generate_install_id() -> String {
    let mut bytes = [0u8; 16];
    OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// Serializes registration attempts.
///
/// B1: `register_device` snapshots the prior config up front and restores that
/// snapshot on ANY failure. With two attempts in flight — the retry window is
/// 2+4+8s wide, and the wizard's button is clickable throughout — a failure
/// landing after a sibling SUCCESS restored the pre-success snapshot and wrote
/// `miner_key = None`, which `get_device_info` reports as unregistered and
/// `App.tsx` turns into a bounce back to the onboarding wizard with the user's
/// key and wallet apparently gone. The idempotency check below cannot cover
/// this: it needs `install_id` AND `device_token` already set, so it does
/// nothing on a first registration.
static REGISTRATION_IN_FLIGHT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// R39: Carries an unregistered-key diagnostic from `attempt_registration_completion`
/// back to the PoC loop without changing its signature or call-site name (which
/// `c3_reconciler_wiring_tests` pins).
static LAST_REG_UNREGISTERED_REASON: std::sync::RwLock<Option<String>> =
    std::sync::RwLock::new(None);

pub fn take_last_registration_unregistered_reason() -> Option<String> {
    LAST_REG_UNREGISTERED_REASON
        .write()
        .ok()
        .and_then(|mut g| g.take())
}

#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
fn clear_reporting_unregistered_state(
    reporting_status: &std::sync::Arc<std::sync::RwLock<crate::api::types::ReportingStatus>>,
    registered: bool,
) {
    if let Ok(mut st) = reporting_status.write() {
        st.registered = registered;
        st.unregistered_key = false;
        st.unregistered_key_reason = None;
        st.key_auto_generated_unregistered = false;
        st.consecutive_poc_failures = 0;
        st.last_poc_error = None;
        if !registered {
            st.lease_active = false;
            st.lease_error = None;
        }
        crate::events::emit("reporting-status", st.clone());
    }
}

/// Whether a failed attempt may roll the config back to its own snapshot.
///
/// Only when the stored key is still the one this attempt wrote. If something
/// else has since written a different key — a concurrent registration that
/// succeeded, or a deregistration — the snapshot is stale and restoring it
/// would destroy the newer binding. Belt-and-braces behind the in-flight lock
/// above, which is what actually serializes the common case.
/// BUG 10/RC4: finish a registration that was left half-done.
///
/// A device with a miner key but no `install_id` is invisible to every other
/// recovery hook in this file (they all match on the `(miner_key, install_id)`
/// tuple and return early). Without this it stays stuck until the user
/// happens to re-run the wizard — the "did not register until after ANOTHER
/// reboot" report. Reuses the SAME heartbeat shape the other hooks build.
/// PURE: which `install_id` this retry attempt should use.
///
/// Returns the pending id when there is a usable one, otherwise adopts the
/// freshly generated one. Blank/whitespace counts as absent — POSTing an empty
/// install_id would put an empty path segment on the request.
pub fn install_id_for_attempt(pending: Option<&str>, fresh: &str) -> String {
    match pending.map(str::trim).filter(|p| !p.is_empty()) {
        Some(p) => p.to_string(),
        None => fresh.to_string(),
    }
}

pub async fn attempt_registration_completion(
    config: &std::sync::Arc<crate::config::store::ConfigStore>,
    api_client: &std::sync::Arc<crate::api::client::ApiClient>,
) -> bool {
    if let Ok(mut g) = LAST_REG_UNREGISTERED_REASON.write() {
        *g = None;
    }
    // Serialized with every other registration path: a concurrent caller finds
    // the state this one stored and returns instead of minting (and
    // invalidating) a second token.
    let _in_flight = REGISTRATION_IN_FLIGHT.lock().await;
    let cfg = config.get();
    let Some(miner_key) = cfg.miner_key.clone() else {
        return false;
    };
    if cfg.install_id.is_some() {
        return false;
    }
    if holds_device_token(cfg.device_token.as_deref()) {
        // A token is already held, so registering would only rotate it. Keep
        // it and adopt the install id it was minted under, if we know it.
        let pending = cfg.pending_install_id.clone();
        return match pending {
            Some(id) => config
                .update(|c| {
                    c.install_id = Some(id.clone());
                    c.pending_install_id = None;
                })
                .is_ok(),
            None => false,
        };
    }

    // Reuse the pending id if one is already in flight, so a retry re-upserts
    // the SAME server document instead of creating another.
    let install_id =
        install_id_for_attempt(cfg.pending_install_id.as_deref(), &generate_install_id());
    if cfg.pending_install_id.as_deref() != Some(install_id.as_str()) {
        // Persist BEFORE the POST: if the response is lost, the next retry must
        // still know which id the server may already have seen.
        let to_store = install_id.clone();
        if let Err(e) = config.update(|c| c.pending_install_id = Some(to_store.clone())) {
            tracing::warn!(error = %e, "Could not persist the pending install id — retry may not be idempotent");
        }
    }
    let heartbeat = crate::api::types::InstallationHeartbeat {
        miner_key: miner_key.clone(),
        install_id: install_id.clone(),
        miner_code: Some("FEM".to_string()),
        software_version_installed: Some(env!("CARGO_PKG_VERSION").to_string()),
        poc_version_installed: Some("1.0.0".to_string()),
        hostname: std::env::var("COMPUTERNAME")
            .ok()
            .or_else(|| std::env::var("HOSTNAME").ok()),
        os: Some(std::env::consts::OS.to_string()),
        is_installed: Some(true),
        device_name: cfg.device_name.clone(),
    };

    match crate::api::installations::register(api_client, &heartbeat).await {
        Ok(response) => {
            let token = response.device_token.clone();
            if config
                .update(|c| {
                    c.install_id = Some(install_id.clone());
                    // Promoted: the id is no longer "pending".
                    c.pending_install_id = None;
                    c.key_auto_generated_unregistered = false;
                    if let Some(ref t) = token {
                        c.device_token = Some(t.clone());
                    }
                })
                .is_err()
            {
                return false;
            }
            if let Some(t) = token {
                api_client.set_bearer_token(t);
            }
            tracing::info!(
                miner_key = miner_key.as_str(),
                "Half-registered device reconciled — registration completed"
            );
            crate::events::emit("device-registration-completed", serde_json::json!({}));
            true
        }
        Err(e) => {
            if let Some(reason) = crate::poc::reporter::is_unregistered_key_error(&e) {
                if let Ok(mut g) = LAST_REG_UNREGISTERED_REASON.write() {
                    *g = Some(reason);
                }
            }
            tracing::warn!(error = %e, "Registration completion attempt failed — will retry");
            false
        }
    }
}

/// BUG 10/RC4: how completely is this device registered?
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegistrationState {
    /// No miner key at all.
    Unregistered,
    /// A miner key exists but the server never confirmed an installation, so
    /// `install_id` was never persisted. Every startup recovery hook — and
    /// `deregister_device` — is gated on `install_id`, so this device has no
    /// self-service way out.
    Pending,
    /// Key AND install id present.
    Complete,
}

/// PURE. `registered` is derived as `state != Unregistered`, which is
/// BIT-IDENTICAL to the historic `miner_key.is_some()` rule — deliberately so.
/// Tightening `registered` would route a half-registered device back into the
/// Wizard, re-introducing the "keys and wallet go missing" regression class.
pub fn registration_state(miner_key: Option<&str>, install_id: Option<&str>) -> RegistrationState {
    match (miner_key, install_id) {
        (None, _) => RegistrationState::Unregistered,
        (Some(_), None) => RegistrationState::Pending,
        (Some(_), Some(_)) => RegistrationState::Complete,
    }
}

/// How often a half-registered device retries completing its registration.
/// How often a half-registered device retries completing its registration.
/// Driven from the PoC tick, matching the TOKEN_RECOVERY_COOLDOWN idiom.
pub const REGISTRATION_RETRY_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(600);

/// PURE: rate-limited reconciliation gate, mirroring the existing
/// `should_attempt_recovery` / TOKEN_RECOVERY_COOLDOWN idiom so there is one
/// retry policy in this file, not two.
pub fn should_attempt_registration_completion(
    has_miner_key: bool,
    has_install_id: bool,
    last_attempt: Option<std::time::Instant>,
    now: std::time::Instant,
    cooldown: std::time::Duration,
) -> bool {
    if !has_miner_key || has_install_id {
        return false;
    }
    match last_attempt {
        None => true,
        Some(at) => now.duration_since(at) >= cooldown,
    }
}

/// PURE: does this registration error mean the SERVER already holds this
/// binding, so wiping the local key would trap the user in the Wizard?
///
/// `IP_ALREADY_REGISTERED` is deliberately excluded: that means a DIFFERENT
/// device owns the IP slot, so this key genuinely did not register and the
/// rollback is correct.
pub fn conflict_means_keep_local_binding(status: Option<u16>, body: &str) -> bool {
    let lower = body.to_lowercase();
    if lower.contains("ip_already_registered") {
        return false;
    }
    status == Some(409) || lower.contains("already registered")
}

pub fn should_restore_snapshot(current_key: Option<&str>, this_attempt_key: &str) -> bool {
    current_key == Some(this_attempt_key)
}

/// Decide what `get_device_info` reports for a stored miner key.
///
/// Returns `(key_to_report, format_is_valid_by_todays_rules)`.
///
/// A stored key is reported even when it fails the current validator: the key
/// formats accepted by FEM have changed across releases, and dropping an
/// unrecognised-but-present key made the app treat a registered device as new,
/// bouncing the user into the onboarding Wizard with their key and wallet
/// apparently gone. The stored string is also exactly what the server keys the
/// device document by, so it is the right value to send and display.
pub fn resolve_stored_miner_key(stored: Option<&str>) -> (Option<String>, bool) {
    match stored {
        None => (None, false),
        Some(raw) => match crate::config::miner_key::validate_fem_key_preserve_case(raw) {
            Ok(valid) => (Some(valid), true),
            Err(_) => (Some(raw.to_string()), false),
        },
    }
}

#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn get_device_info(
    state: tauri::State<'_, crate::AppState>,
) -> Result<DeviceInfo, String> {
    let config = state.config.get();

    // Validate config-loaded key format before using. Case is preserved:
    // the server-side device doc is keyed by the exact stored string, and a
    // re-cased display key breaks the dashboard's case-sensitive claim (D1).
    let (miner_key, key_format_valid) = resolve_stored_miner_key(config.miner_key.as_deref());
    if config.miner_key.is_some() && !key_format_valid {
        tracing::warn!(
            "Stored miner_key does not match the current format; still reporting the device as registered"
        );
    }

    // Debug diagnostics — no secrets logged
    tracing::debug!(
        key_format_valid,
        device_token_present =
            config.device_token.is_some() && !config.device_token.as_ref().unwrap().is_empty(),
        auth_source = if config
            .device_token
            .as_ref()
            .filter(|s| !s.is_empty())
            .is_some()
        {
            "device_token"
        } else {
            "fallback"
        },
        "get_device_info diagnostics"
    );

    let mut wallet = config.wallet_address.clone();

    // Auto-populate wallet from hardwareapi if missing locally
    if wallet.is_none() {
        if let Some(ref miner_key) = miner_key {
            match crate::api::credentials::lookup(&state.api_client, miner_key).await {
                Ok(creds) => {
                    if let Some(ref addr) = creds.algo_address {
                        let addr_clone = addr.clone();
                        state
                            .config
                            .update(|cfg| {
                                cfg.wallet_address = Some(addr_clone);
                            })
                            .ok();
                        wallet = Some(addr.clone());
                        tracing::info!("Wallet auto-populated from hardwareapi");
                    }
                }
                Err(e) => {
                    tracing::warn!("Failed to fetch credentials for wallet lookup: {}", e);
                }
            }
        }
    }

    Ok(DeviceInfo {
        registered: registration_state(miner_key.as_deref(), config.install_id.as_deref())
            != RegistrationState::Unregistered,
        registration_complete: registration_state(
            miner_key.as_deref(),
            config.install_id.as_deref(),
        ) == RegistrationState::Complete,
        miner_key,
        wallet_address: wallet,
        device_name: config.device_name.clone(),
        key_auto_generated_unregistered: config.key_auto_generated_unregistered,
        linked_legacy_keys: config.linked_legacy_keys.clone(),
    })
}

#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn register_device(
    wallet: String,
    miner_key: Option<String>,
    device_name: Option<String>,
    state: tauri::State<'_, crate::AppState>,
) -> Result<String, String> {
    // B1: held for the whole attempt, so a second registration cannot snapshot
    // state mid-flight and later restore it over this one's result.
    let _in_flight = REGISTRATION_IN_FLIGHT.lock().await;

    crate::config::wallet::validate_address(&wallet).map_err(|e| e.to_string())?;

    let miner_key = match miner_key {
        // Preserve the case of user-provided keys: re-casing registers a NEW
        // identity server-side and orphans the device's existing records (D1).
        Some(k) => match crate::config::miner_key::validate_fem_key_preserve_case(&k) {
            Ok(validated) => validated,
            Err(e) => return Err(e),
        },
        None => crate::config::miner_key::generate(),
    };
    let install_id = generate_install_id();

    // Snapshot prior state for rollback on failure
    let prior_config = state.config.get();
    let prior_miner_key = prior_config.miner_key.clone();
    let prior_wallet = prior_config.wallet_address.clone();
    let prior_device_token = prior_config.device_token.clone();
    let prior_install_id = prior_config.install_id.clone();

    // B9: idempotent re-registration — if this exact binding already exists
    // locally (same key, same wallet, install + token present) the device is
    // already registered; reuse it instead of re-running the flow.
    if prior_miner_key.as_deref() == Some(miner_key.as_str())
        && prior_wallet.as_deref() == Some(wallet.as_str())
        && prior_install_id.is_some()
        && prior_device_token.is_some()
    {
        tracing::info!(
            miner_key = miner_key.as_str(),
            "Registration idempotent — existing binding reused"
        );
        return Ok(miner_key);
    }

    // Save miner_key + wallet + device_name to config first (install_id saved after API success)
    state
        .config
        .update(|cfg| {
            cfg.miner_key = Some(miner_key.clone());
            cfg.wallet_address = Some(wallet.clone());
            if device_name.is_some() {
                cfg.device_name = device_name.clone();
            }
        })
        .map_err(|e| e.to_string())?;

    // Register with the hardwareapi
    let cfg = state.config.get();
    let heartbeat = InstallationHeartbeat {
        miner_key: miner_key.clone(),
        install_id: install_id.clone(),
        miner_code: Some("FEM".to_string()),
        software_version_installed: Some(env!("CARGO_PKG_VERSION").to_string()),
        poc_version_installed: Some("1.0.0".to_string()),
        hostname: std::env::var("COMPUTERNAME")
            .ok()
            .or_else(|| std::env::var("HOSTNAME").ok()),
        os: Some(std::env::consts::OS.to_string()),
        is_installed: Some(true),
        device_name: cfg.device_name.clone(),
    };

    // Exponential backoff retry on connection-level errors (DNS/TLS/timeout)
    // and transient server errors (HTTP 5xx); not on 4xx or decode errors.
    let mut reg_result = crate::api::installations::register(&state.api_client, &heartbeat).await;
    for attempt in 1..=3u32 {
        let retryable = matches!(
            &reg_result,
            Err(crate::api::client::ApiError::Request(_))
                | Err(crate::api::client::ApiError::HttpStatus(500..=599, _))
        );
        if !retryable {
            break; // success or non-retryable error — stop retrying
        }
        let delay = 2u64.pow(attempt); // 2s, 4s, 8s
        tracing::warn!(
            attempt = attempt,
            max_retries = 3,
            delay_secs = delay,
            "Registration request failed — retrying"
        );
        tokio::time::sleep(Duration::from_secs(delay)).await;
        reg_result = crate::api::installations::register(&state.api_client, &heartbeat).await;
    }

    match reg_result {
        Ok(response) => {
            // Persist install_id and any per-device token returned by the server
            if let Some(token) = response.device_token {
                state
                    .config
                    .update(|cfg| {
                        cfg.install_id = Some(install_id.clone());
                        cfg.device_token = Some(token.clone());
                        cfg.key_auto_generated_unregistered = false;
                    })
                    .map_err(|e| e.to_string())?;
                state.api_client.set_bearer_token(token);
            } else {
                state
                    .config
                    .update(|cfg| {
                        cfg.install_id = Some(install_id);
                        cfg.device_token = None;
                        cfg.key_auto_generated_unregistered = false;
                    })
                    .map_err(|e| e.to_string())?;
                state
                    .api_client
                    .set_bearer_token(state.config.get().effective_api_token());
            }

            tracing::info!(
                miner_key = miner_key,
                wallet = wallet,
                "Device registered with hardwareapi"
            );

            // Mark initial setup done (explicit opt-in only, no auto-install seeding)
            if !state.config.get().initial_setup_done {
                state
                    .config
                    .update(|cfg| {
                        cfg.initial_setup_done = true;
                    })
                    .ok();
            }

            // R39: Clear any stale unregistered_key / failure warning immediately upon
            // successful key registration so the UI updates without waiting for the next tick.
            clear_reporting_unregistered_state(&state.reporting_status, true);

            Ok(miner_key)
        }
        Err(e) => {
            // BUG 10/RC4: a 409 / "already registered" means the SERVER already
            // holds this binding. Wiping the local key there sends the user back
            // to the Wizard to retype the same key and get the same 409 — and
            // the advice to "open Settings" is unreachable because the Wizard
            // owns the whole screen. Keep the binding so the reconciler and
            // Settings can take over. An IP conflict is excluded: that is a
            // different device owning the slot, where rollback IS correct.
            let keep_binding =
                conflict_means_keep_local_binding(api_error_status(&e), &e.to_string());
            if keep_binding {
                tracing::warn!(
                    miner_key = miner_key.as_str(),
                    "Server reports this device is already registered — keeping the local binding"
                );
            }
            if !keep_binding
                && should_restore_snapshot(state.config.get().miner_key.as_deref(), &miner_key)
            {
                state
                    .config
                    .update(|cfg| {
                        cfg.miner_key = prior_miner_key.clone();
                        cfg.wallet_address = prior_wallet.clone();
                        cfg.device_token = prior_device_token.clone();
                        cfg.install_id = prior_install_id.clone();
                    })
                    .map_err(|e| e.to_string())?;
                // Reset API client bearer token to reflect restored state
                state
                    .api_client
                    .set_bearer_token(state.config.get().effective_api_token());
            } else {
                tracing::warn!(
                    "Registration failed, but a different miner key is now stored — leaving it intact rather than restoring a stale snapshot"
                );
            }

            // Connection-level failures get a classified, actionable message
            // (UB-2: some carriers/DNS providers block *.frynetworks.com).
            let msg = match &e {
                crate::api::client::ApiError::Request(req_err) => {
                    crate::api::error_classify::user_facing_registration_error(req_err)
                }
                crate::api::client::ApiError::HttpStatus(code, body)
                    if *code == 409
                        || body.to_lowercase().contains("already registered")
                        || body.contains("IP_ALREADY_REGISTERED") =>
                {
                    if body.contains("IP_ALREADY_REGISTERED") {
                        format!("IP conflict: another miner is already registered from this network address (HTTP {}).\nIf you run multiple devices behind one IP, contact Fry Networks support.\n\nServer detail: {}", code, body)
                    } else {
                        format!("This device key is already registered (HTTP {}).\nIf this is your device, your existing registration is intact — no further action is needed. Open Settings to confirm your miner key and wallet.\n\nServer detail: {}", code, body)
                    }
                }
                crate::api::client::ApiError::HttpStatus(code @ (401 | 403), _) => {
                    format!("Server rejected the request (HTTP {}). Your saved registration was NOT changed. If this persists, check your network/VPN or dashboard.frynetworks.com status, then retry.", code)
                }
                _ => format!("API registration failed: {}", format_error_chain(&e)),
            };
            Err(msg)
        }
    }
}

/// Whether the local registration should be cleared after the server call.
///
/// Normally a failed server-side unregister aborts the whole thing, so the
/// device does not silently detach from a registration the server still
/// believes in. But that left no way out when the call keeps failing: the
/// key stayed in fem_config.json, survived an uninstall/reinstall (the
/// installer does not remove app data), and the device came back registered
/// to the same key forever. `force` is the user explicitly choosing local
/// cleanup anyway, from a second confirmation in Settings.
pub fn should_clear_local(api_ok: bool, force: bool) -> bool {
    api_ok || force
}

#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
pub(crate) fn clear_local_identity_in(
    store: &crate::config::store::ConfigStore,
    api_client: &crate::api::client::ApiClient,
) -> Result<(), String> {
    store
        .update(|cfg| {
            cfg.miner_key = None;
            cfg.wallet_address = None;
            cfg.install_id = None;
            cfg.pending_install_id = None;
            cfg.device_token = None;
            cfg.last_reported_version = None;
            cfg.key_auto_generated_unregistered = false;
            cfg.last_lease_renewed_at = None;
            cfg.last_token_renewed_at = None;
        })
        .map_err(|e| e.to_string())?;

    let cfg = store.get();
    api_client.set_bearer_token(cfg.effective_api_token());
    Ok(())
}

#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn deregister_device(
    force: Option<bool>,
    state: tauri::State<'_, crate::AppState>,
) -> Result<(), String> {
    let force = force.unwrap_or(false);
    let config = state.config.get();
    // clippy(unused_assignments): the initial `true` was never read -- the
    // branch below decides the value before anything observes it.
    #[allow(unused_assignments)]
    let mut api_ok = true;
    if let (Some(ref key), Some(ref id)) = (&config.miner_key, &config.install_id) {
        if let Err(e) = crate::api::installations::unregister(&state.api_client, key, id).await {
            api_ok = false;
            let msg = format!("API deregistration failed: {}", e);
            if !should_clear_local(api_ok, force) {
                return Err(msg);
            }
            tracing::warn!(error = %e, "Deregistration rejected by the server — clearing local registration anyway at the user's request");
        }
    }

    clear_local_identity_in(&state.config, &state.api_client)?;
    clear_reporting_unregistered_state(&state.reporting_status, false);

    tracing::info!("Device deregistered");
    Ok(())
}

/// Clear only this PC's local miner key / identity without calling DELETE on
/// hardwareapi — safe when the user accidentally reused an active key from
/// another PC and needs to switch this PC to a different key.
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn switch_miner_key_local(
    state: tauri::State<'_, crate::AppState>,
) -> Result<(), String> {
    clear_local_identity_in(&state.config, &state.api_client)?;
    clear_reporting_unregistered_state(&state.reporting_status, false);
    tracing::info!("Local miner key cleared for key switch on this device");
    Ok(())
}

#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn set_device_name(
    name: String,
    state: tauri::State<'_, crate::AppState>,
) -> Result<(), String> {
    state
        .config
        .update(|cfg| {
            cfg.device_name = Some(name.clone());
        })
        .map_err(|e| e.to_string())?;

    tracing::info!(name = %name, "Device name set");
    Ok(())
}

/// A stored device token counts only when it is non-blank.
fn holds_device_token(token: Option<&str>) -> bool {
    token.map(str::trim).is_some_and(|t| !t.is_empty())
}

/// Base unit for the registration backoff: attempts wait 2x, 4x, 8x this.
pub const REGISTER_BACKOFF_BASE: Duration = Duration::from_secs(1);

/// Register with bounded retries: one attempt plus up to three retries, only on
/// connection-level errors and 5xx. Any other outcome returns immediately. No
/// fallback credential is ever tried.
pub async fn register_with_backoff(
    api_client: &crate::api::client::ApiClient,
    heartbeat: &InstallationHeartbeat,
    base: Duration,
) -> Result<crate::api::types::RegistrationResponse, crate::api::client::ApiError> {
    let mut result = crate::api::installations::register(api_client, heartbeat).await;
    for attempt in 1..=3u32 {
        let retryable = matches!(
            &result,
            Err(crate::api::client::ApiError::Request(_))
                | Err(crate::api::client::ApiError::HttpStatus(500..=599, _))
        );
        if !retryable {
            break;
        }
        tracing::warn!(
            attempt,
            max_retries = 3,
            "Registration request failed - retrying"
        );
        tokio::time::sleep(base * 2u32.pow(attempt)).await;
        result = crate::api::installations::register(api_client, heartbeat).await;
    }
    result
}

/// Attempt to obtain per-device token at startup if missing.
/// Fail-safe: any error logs and leaves the device without a token; it retries on a later launch.
pub async fn attempt_device_token_migration(
    config: &std::sync::Arc<crate::config::store::ConfigStore>,
    api_client: &std::sync::Arc<crate::api::client::ApiClient>,
) {
    let cfg = config.get();

    // Only migrate if registered (miner_key + install_id) but no device_token
    let (miner_key, install_id) = match (&cfg.miner_key, &cfg.install_id) {
        (Some(k), Some(id)) if cfg.device_token.is_none() => {
            // Validate key format before using in heartbeat. Case preserved —
            // an uppercased key here would upsert a DUPLICATE server-side
            // device doc for lowercase-keyed installs (D1 twin-doc bug).
            match crate::config::miner_key::validate_fem_key_preserve_case(k) {
                Ok(validated) => (validated, id.clone()),
                Err(_) => {
                    tracing::warn!("Migration skipped: stored miner_key has invalid format");
                    return;
                }
            }
        }
        _ => return, // nothing to do
    };

    // Serialized with the version-change hook; whichever runs second finds the
    // token the first one stored and does nothing.
    let _in_flight = REGISTRATION_IN_FLIGHT.lock().await;
    if holds_device_token(config.get().device_token.as_deref()) {
        return;
    }

    tracing::info!(miner_key = %miner_key, "Attempting device token migration");

    // Field sourcing: identical to register_device (device.rs:78-89)
    let heartbeat = crate::api::types::InstallationHeartbeat {
        miner_key: miner_key.clone(),
        install_id: install_id.clone(),
        miner_code: Some("FEM".to_string()),
        software_version_installed: Some(env!("CARGO_PKG_VERSION").to_string()),
        poc_version_installed: Some("1.0.0".to_string()),
        hostname: std::env::var("COMPUTERNAME")
            .ok()
            .or_else(|| std::env::var("HOSTNAME").ok()),
        os: Some(std::env::consts::OS.to_string()),
        is_installed: Some(true),
        device_name: cfg.device_name.clone(),
    };

    match register_with_backoff(api_client, &heartbeat, REGISTER_BACKOFF_BASE).await {
        Ok(resp) => {
            if let Some(token) = resp.device_token {
                match config.update(|c| {
                    c.device_token = Some(token.clone());
                }) {
                    Ok(()) => {
                        api_client.set_bearer_token(token);
                        tracing::info!(miner_key = %miner_key, "Device auto-migrated to per-device token");
                    }
                    Err(e) => {
                        tracing::warn!(
                            "Failed to persist device_token: {} — continuing without a device token",
                            e
                        );
                    }
                }
            } else {
                tracing::debug!(miner_key = %miner_key, "Server returned no device_token");
            }
        }
        Err(e) => {
            tracing::warn!(
                miner_key = %miner_key,
                error = %e,
                "Device token migration failed — continuing without a device token"
            );
        }
    }
}

/// Cooldown between automatic device-token recovery attempts.
pub const TOKEN_RECOVERY_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(300);

/// HTTP status carried by an API error, when it has one.
pub fn api_error_status(err: &crate::api::client::ApiError) -> Option<u16> {
    match err {
        crate::api::client::ApiError::HttpStatus(code, _) => Some(*code),
        _ => None,
    }
}

/// Whether a failed request should trigger device-token recovery.
///
/// Only a 401 raised *while holding a per-device token* means the token is
/// stale: `/credentials/{miner_key}/verified` rejects the shared FEM token by
/// design, so a device without a device_token 401s there normally and must not
/// be dragged through recovery. Repeat attempts are bounded by `cooldown`.
pub fn should_attempt_recovery(
    status: Option<u16>,
    has_device_token: bool,
    last_attempt: Option<std::time::Instant>,
    now: std::time::Instant,
    cooldown: std::time::Duration,
) -> bool {
    if status != Some(401) || !has_device_token {
        return false;
    }
    match last_attempt {
        Some(prev) => now.saturating_duration_since(prev) >= cooldown,
        None => true,
    }
}

/// Like `should_attempt_recovery`, but a 403 also marks the stored token as
/// rejected. Same cooldown, so one rejection episode causes one re-registration.
pub fn should_attempt_rejection_recovery(
    status: Option<u16>,
    has_device_token: bool,
    last_attempt: Option<std::time::Instant>,
    now: std::time::Instant,
    cooldown: std::time::Duration,
) -> bool {
    let status = if status == Some(403) {
        Some(401)
    } else {
        status
    };
    should_attempt_recovery(status, has_device_token, last_attempt, now, cooldown)
}

/// Consecutive PoC hardware-PUT 401s required before a shared-token device is
/// treated as stranded. A single 401 can be by-design (see
/// should_attempt_recovery); a persistent run of them on the hardware PUT is
/// not.
pub const STRANDED_401_THRESHOLD: u32 = 3;

/// Whether a device holding NO per-device token should recover via
/// re-registration.
///
/// Field case (v0.4.7): the server holds a per-device token binding this
/// miner_key (minted by another/older install), so every shared-token
/// hardware PUT 401s forever — one device logged 48/48 failed PUTs in 24h
/// with no way out. Re-registering mints a fresh device token and unsticks
/// it. Requires a RUN of consecutive 401s so the by-design single-401
/// endpoints never trigger it, plus the same cooldown as normal recovery.
pub fn should_attempt_stranded_recovery(
    status: Option<u16>,
    has_device_token: bool,
    consecutive_401s: u32,
    last_attempt: Option<std::time::Instant>,
    now: std::time::Instant,
    cooldown: std::time::Duration,
) -> bool {
    if status != Some(401) || has_device_token {
        return false;
    }
    if consecutive_401s < STRANDED_401_THRESHOLD {
        return false;
    }
    match last_attempt {
        Some(prev) => now.saturating_duration_since(prev) >= cooldown,
        None => true,
    }
}

/// Drop the stored per-device token. Returns true when one was actually held.
#[cfg_attr(not(test), allow(dead_code))] // kept for its pinned unit tests; attempt_token_recovery now preserves the old token until register succeeds
pub fn clear_device_token_in(cfg: &mut crate::config::FemConfig) -> bool {
    if cfg.device_token.is_none() {
        return false;
    }
    cfg.device_token = None;
    true
}

/// Recover from a rejected device token: clear it, re-register on the shared
/// token, and store the freshly issued device token. Returns true on success.
///
/// Fail-safe: any failure leaves the device without a token and logs; the
/// caller retries on a later tick once the cooldown has elapsed.
pub async fn attempt_token_recovery(
    config: &std::sync::Arc<crate::config::store::ConfigStore>,
    api_client: &std::sync::Arc<crate::api::client::ApiClient>,
    observed_token: Option<&str>,
) -> bool {
    // Serialized with every other registration path. A 401 observed against
    // `observed_token` says nothing about a token stored since: skip then, so a
    // stale rejection never rotates a fresh token.
    let _in_flight = REGISTRATION_IN_FLIGHT.lock().await;
    let cfg = config.get();
    if cfg.device_token.as_deref() != observed_token {
        tracing::info!("Token recovery skipped: the stored token changed since the rejection");
        return false;
    }

    let (miner_key, install_id) = match (&cfg.miner_key, &cfg.install_id) {
        (Some(k), Some(id)) => {
            // Case preserved — see attempt_device_token_migration (D1 twin-doc bug).
            match crate::config::miner_key::validate_fem_key_preserve_case(k) {
                Ok(validated) => (validated, id.clone()),
                Err(_) => {
                    tracing::warn!("Token recovery skipped: stored miner_key has invalid format");
                    return false;
                }
            }
        }
        _ => return false,
    };

    tracing::warn!(
        miner_key = %miner_key,
        "Server rejected the device token (HTTP 401/403) — requesting a replacement token without wiping the current one first"
    );

    // R8 (C2 fix): NEVER wipe `cfg.device_token` on disk or clear `api_client`'s
    // bearer token BEFORE `installations::register()` succeeds — otherwise a
    // transient 5xx/network outage during recovery permanently destroys the
    // stored device token. Send the recovery registration through an
    // unauthenticated clone of the HTTP client, and only persist + swap the
    // bearer token once the server returns a fresh non-empty `device_token`.
    let unauth_client = api_client.without_bearer();

    // Field sourcing: identical to register_device and attempt_device_token_migration.
    let heartbeat = crate::api::types::InstallationHeartbeat {
        miner_key: miner_key.clone(),
        install_id: install_id.clone(),
        miner_code: Some("FEM".to_string()),
        software_version_installed: Some(env!("CARGO_PKG_VERSION").to_string()),
        poc_version_installed: Some("1.0.0".to_string()),
        hostname: std::env::var("COMPUTERNAME")
            .ok()
            .or_else(|| std::env::var("HOSTNAME").ok()),
        os: Some(std::env::consts::OS.to_string()),
        is_installed: Some(true),
        device_name: cfg.device_name.clone(),
    };

    match crate::api::installations::register(&unauth_client, &heartbeat).await {
        Ok(resp) => match resp.device_token.filter(|t| !t.trim().is_empty()) {
            Some(token) => match config.update(|c| {
                c.device_token = Some(token.clone());
                c.last_token_renewed_at = Some(chrono::Utc::now().to_rfc3339());
            }) {
                Ok(()) => {
                    api_client.set_bearer_token(token);
                    tracing::info!(miner_key = %miner_key, "Device token recovered — re-registered");
                    true
                }
                Err(e) => {
                    tracing::warn!(error = %e, "Recovered token could not be persisted");
                    false
                }
            },
            None => {
                tracing::warn!(miner_key = %miner_key, "Re-registration returned no device_token");
                false
            }
        },
        Err(e) => {
            tracing::warn!(
                miner_key = %miner_key,
                error = %e,
                "Token recovery failed — retaining existing token and retrying after the cooldown"
            );
            false
        }
    }
}

/// R8: Classification of an HTTP error returned by a lease or PoC endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthRejectionKind {
    /// Server explicitly revoked this device/token — stop automatic rotation
    /// and retain safe manual re-enrollment fallback.
    ExplicitRevocation(String),
    /// Transient or expired 401/403 token rejection — safe to auto-recover in
    /// the background without any manual user intervention or QR scan.
    TransientOrExpired,
    /// Non-auth error (network, 5xx, 404, 409, etc.).
    NotAuthError,
}

/// PURE (R8): distinguish explicit server revocation from a transient/expired
/// token 401/403 so multi-PC fleets auto-renew indefinitely while honoring an
/// explicit operator revocation cleanly.
pub fn classify_auth_rejection(status: Option<u16>, body: &str) -> AuthRejectionKind {
    if !matches!(status, Some(401 | 403)) {
        return AuthRejectionKind::NotAuthError;
    }
    let upper = body.to_ascii_uppercase();
    for marker in [
        "TOKEN_REVOKED",
        "DEVICE_REVOKED",
        "INSTALL_REVOKED",
        "REVOKED_BY_OPERATOR",
        "UNREGISTERED_KEY",
    ] {
        if upper.contains(marker) {
            return AuthRejectionKind::ExplicitRevocation(format!(
                "Server revoked device authorization ({marker}) — re-enroll this device in Settings if intended"
            ));
        }
    }
    AuthRejectionKind::TransientOrExpired
}

/// PURE (R8): deterministic per-node jitter derived from SHA-256(`install_id`)
/// so multi-PC fleets starting or waking together spread lease renewals evenly
/// instead of thundering-herding the API at the exact same second.
pub fn compute_renewal_jitter(install_id: &str, max_jitter: Duration) -> Duration {
    use sha2::{Digest, Sha256};
    let max_ms = max_jitter.as_millis() as u64;
    if max_ms == 0 {
        return Duration::ZERO;
    }
    let digest = Sha256::digest(install_id.as_bytes());
    let hash_u64 = u64::from_le_bytes(digest[..8].try_into().unwrap_or([0u8; 8]));
    Duration::from_millis(hash_u64 % (max_ms + 1))
}

/// PURE (R8): proactive lease renewal delay given the server's reported TTL
/// (or default 900s) and `install_id`. Fires at 55% of TTL + up to 15%
/// deterministic jitter (strictly <= 70% of TTL, bounded to [15s, 600s]) so
/// leases never expire across multi-PC setups.
pub fn next_lease_renewal_delay(
    ttl_seconds: Option<i64>,
    default_ttl_secs: u64,
    install_id: &str,
) -> Duration {
    let ttl = ttl_seconds
        .filter(|&t| t > 0)
        .map(|t| (t as u64).clamp(1, 86_400))
        .unwrap_or_else(|| default_ttl_secs.clamp(60, 86_400));
    let base_secs = ttl.saturating_mul(55) / 100;
    let max_jitter_secs = (ttl.saturating_mul(15) / 100).max(1);
    let jitter = compute_renewal_jitter(install_id, Duration::from_secs(max_jitter_secs));
    let total = Duration::from_secs(base_secs).saturating_add(jitter);
    let floor = if ttl >= 120 {
        Duration::from_secs(30)
    } else {
        Duration::from_secs(15)
    };
    let ceiling = Duration::from_secs((ttl.saturating_mul(75) / 100).clamp(15, 600));
    total.clamp(floor, ceiling)
}

/// R8: Outcome of a single background lease renewal + auto-recovery cycle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeaseRenewalOutcome {
    Active {
        ttl_seconds: Option<i64>,
        expires_at: Option<String>,
        token_rotated: bool,
    },
    Revoked(String),
    TransientError(String),
}

pub fn api_error_status_and_body(err: &crate::api::client::ApiError) -> (Option<u16>, String) {
    match err {
        crate::api::client::ApiError::HttpStatus(code, body) => (Some(*code), body.clone()),
        _ => (None, err.to_string()),
    }
}

fn should_persist_lease_timestamp(last: Option<&str>, force: bool) -> bool {
    if force {
        return true;
    }
    let Some(raw) = last else {
        return true;
    };
    chrono::DateTime::parse_from_rfc3339(raw)
        .map(|dt| (chrono::Utc::now() - dt.with_timezone(&chrono::Utc)).num_seconds() >= 300)
        .unwrap_or(true)
}

/// R8: Renew or acquire a mining lease with automatic transient 401/403 token
/// recovery and atomic 0600 persistence, retaining safe manual fallback ONLY on
/// explicit server revocation.
pub async fn renew_or_acquire_lease_with_recovery(
    config: &std::sync::Arc<crate::config::store::ConfigStore>,
    api_client: &std::sync::Arc<crate::api::client::ApiClient>,
    miner_key: &str,
    install_id: &str,
    last_recovery_at: &std::sync::Arc<std::sync::RwLock<Option<std::time::Instant>>>,
) -> LeaseRenewalOutcome {
    let action = crate::api::types::LeaseAction::default();
    let mut token_rotated = false;

    // Single `.write()` lock guard across cooldown check + timestamp claim
    // prevents TOCTOU races between concurrent callers. Allows recovery on
    // lease 401/403 whenever the device holds a token OR has an `install_id`
    // with no stored token yet.
    enum RecoveryDecision {
        Proceed(Option<String>),
        Skip,
        Revoked(String),
    }

    let claim_recovery_if_transient = |err: &crate::api::client::ApiError| -> RecoveryDecision {
        let (status, body) = api_error_status_and_body(err);
        match classify_auth_rejection(status, &body) {
            AuthRejectionKind::ExplicitRevocation(reason) => RecoveryDecision::Revoked(reason),
            AuthRejectionKind::TransientOrExpired => {
                let cfg = config.get();
                let eligible = cfg.device_token.is_some() || cfg.install_id.is_some();
                if !eligible {
                    return RecoveryDecision::Skip;
                }
                let Ok(mut guard) = last_recovery_at.write() else {
                    return RecoveryDecision::Skip;
                };
                let now = std::time::Instant::now();
                let cooldown_ok = match *guard {
                    Some(prev) => now.saturating_duration_since(prev) >= TOKEN_RECOVERY_COOLDOWN,
                    None => true,
                };
                if cooldown_ok {
                    *guard = Some(now);
                    RecoveryDecision::Proceed(cfg.device_token)
                } else {
                    RecoveryDecision::Skip
                }
            }
            AuthRejectionKind::NotAuthError => RecoveryDecision::Skip,
        }
    };

    // Step 1: PATCH renew existing lease.
    match crate::api::leases::renew(api_client, miner_key, install_id, &action).await {
        Ok(resp) if resp.granted => {
            if should_persist_lease_timestamp(config.get().last_lease_renewed_at.as_deref(), false)
            {
                let now = chrono::Utc::now().to_rfc3339();
                let _ = config.update(|c| c.last_lease_renewed_at = Some(now));
            }
            return LeaseRenewalOutcome::Active {
                ttl_seconds: resp.ttl_seconds,
                expires_at: resp.expires_at,
                token_rotated: false,
            };
        }
        Err(ref e) => match claim_recovery_if_transient(e) {
            RecoveryDecision::Revoked(revoked_reason) => {
                tracing::warn!(
                    miner_key,
                    reason = %revoked_reason,
                    "Lease renewal rejected with explicit server revocation"
                );
                return LeaseRenewalOutcome::Revoked(revoked_reason);
            }
            RecoveryDecision::Proceed(observed_token) => {
                if attempt_token_recovery(config, api_client, observed_token.as_deref()).await {
                    token_rotated = true;
                    if let Ok(resp) =
                        crate::api::leases::renew(api_client, miner_key, install_id, &action).await
                    {
                        if resp.granted {
                            let now = chrono::Utc::now().to_rfc3339();
                            let _ = config.update(|c| c.last_lease_renewed_at = Some(now));
                            return LeaseRenewalOutcome::Active {
                                ttl_seconds: resp.ttl_seconds,
                                expires_at: resp.expires_at,
                                token_rotated: true,
                            };
                        }
                    }
                }
            }
            RecoveryDecision::Skip => {}
        },
        Ok(_) => {}
    }

    // Step 2: Fallback to POST acquire (no active lease or renew denied).
    match crate::api::leases::acquire(api_client, miner_key, install_id, &action).await {
        Ok(resp) if resp.granted => {
            if should_persist_lease_timestamp(
                config.get().last_lease_renewed_at.as_deref(),
                token_rotated,
            ) {
                let now = chrono::Utc::now().to_rfc3339();
                let _ = config.update(|c| c.last_lease_renewed_at = Some(now));
            }
            LeaseRenewalOutcome::Active {
                ttl_seconds: resp.ttl_seconds,
                expires_at: resp.expires_at,
                token_rotated,
            }
        }
        Ok(resp) => {
            let code = resp.error_code.as_deref().unwrap_or("no active lease");
            tracing::warn!(miner_key, error_code = code, "Lease denied");
            LeaseRenewalOutcome::TransientError(format!("lease denied ({code})"))
        }
        Err(ref e) => match claim_recovery_if_transient(e) {
            RecoveryDecision::Revoked(revoked_reason) => {
                tracing::warn!(
                    miner_key,
                    reason = %revoked_reason,
                    "Lease acquire rejected with explicit server revocation"
                );
                LeaseRenewalOutcome::Revoked(revoked_reason)
            }
            RecoveryDecision::Proceed(observed_token) if !token_rotated => {
                if attempt_token_recovery(config, api_client, observed_token.as_deref()).await {
                    match crate::api::leases::acquire(api_client, miner_key, install_id, &action)
                        .await
                    {
                        Ok(resp) if resp.granted => {
                            let now = chrono::Utc::now().to_rfc3339();
                            let _ = config.update(|c| c.last_lease_renewed_at = Some(now));
                            return LeaseRenewalOutcome::Active {
                                ttl_seconds: resp.ttl_seconds,
                                expires_at: resp.expires_at,
                                token_rotated: true,
                            };
                        }
                        Ok(resp) => {
                            let code = resp.error_code.as_deref().unwrap_or("no active lease");
                            return LeaseRenewalOutcome::TransientError(format!(
                                "lease denied ({code})"
                            ));
                        }
                        Err(err2) => return LeaseRenewalOutcome::TransientError(err2.to_string()),
                    }
                }
                LeaseRenewalOutcome::TransientError(e.to_string())
            }
            RecoveryDecision::Proceed(_) | RecoveryDecision::Skip => {
                LeaseRenewalOutcome::TransientError(e.to_string())
            }
        },
    }
}

#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn get_reporting_status(
    state: tauri::State<'_, crate::AppState>,
) -> Result<crate::api::types::ReportingStatus, String> {
    Ok(state.reporting_status.read().unwrap().clone())
}

#[cfg(test)]
mod recovery_tests {
    use super::*;
    use std::time::{Duration, Instant};

    const COOLDOWN: Duration = Duration::from_secs(300);

    fn cfg_with(device_token: Option<&str>) -> crate::config::FemConfig {
        crate::config::FemConfig {
            api_token: "bootstrap-token".to_string(),
            device_token: device_token.map(|s| s.to_string()),
            ..Default::default()
        }
    }

    // Field reports (georgeparis, tickler): "keys and wallet go missing after
    // FEM runs for a few minutes" / "settings not holding credentials".
    // fem_config.json was intact; get_device_info reported registered:false
    // because the STORED key failed today's validator, and App.tsx routes the
    // whole UI back to the onboarding Wizard on that flag.
    #[test]
    fn a_stored_key_that_fails_todays_validator_still_reports_registered() {
        // Wrong key-part length — the shape an older release could have stored.
        let legacy = "FEM-SHORTKEY123";
        let (reported, valid) = resolve_stored_miner_key(Some(legacy));
        assert!(!valid, "fixture must actually fail the current validator");
        assert_eq!(
            reported.as_deref(),
            Some(legacy),
            "the stored key must still be reported, verbatim"
        );
        assert!(
            reported.is_some(),
            "registered is derived from this being Some — a stored key must never read as unregistered"
        );
    }

    #[test]
    fn a_valid_stored_key_is_reported_unchanged_and_marked_valid() {
        let good = "FEM-15CCB0C7A857E62200373CCF72EAA7D4";
        let (reported, valid) = resolve_stored_miner_key(Some(good));
        assert!(valid);
        assert_eq!(reported.as_deref(), Some(good), "case must be preserved");
    }

    #[test]
    fn no_stored_key_is_genuinely_unregistered() {
        let (reported, valid) = resolve_stored_miner_key(None);
        assert!(reported.is_none(), "a device with no key is unregistered");
        assert!(!valid);
    }

    #[test]
    fn stale_device_token_401_triggers_recovery() {
        assert!(should_attempt_recovery(
            Some(401),
            true,
            None,
            Instant::now(),
            COOLDOWN
        ));
    }

    #[test]
    fn recovery_skipped_without_a_device_token() {
        // /credentials/{miner_key}/verified rejects the shared FEM token by design,
        // so a 401 while holding no device token is expected — not a stale token.
        assert!(!should_attempt_recovery(
            Some(401),
            false,
            None,
            Instant::now(),
            COOLDOWN
        ));
    }

    #[test]
    fn non_401_failures_do_not_trigger_recovery() {
        let now = Instant::now();
        assert!(!should_attempt_recovery(
            Some(500),
            true,
            None,
            now,
            COOLDOWN
        ));
        assert!(!should_attempt_recovery(
            Some(403),
            true,
            None,
            now,
            COOLDOWN
        ));
        assert!(!should_attempt_recovery(None, true, None, now, COOLDOWN));
    }

    #[test]
    fn cooldown_bounds_repeated_recovery_attempts() {
        let base = Instant::now();
        let now = base + Duration::from_secs(600);
        // last attempt 60s ago — still inside the cooldown
        assert!(!should_attempt_recovery(
            Some(401),
            true,
            Some(base + Duration::from_secs(540)),
            now,
            COOLDOWN
        ));
        // last attempt 600s ago — cooldown elapsed
        assert!(should_attempt_recovery(
            Some(401),
            true,
            Some(base),
            now,
            COOLDOWN
        ));
    }

    #[test]
    fn clearing_the_device_token_falls_back_to_the_shared_token() {
        let mut cfg = cfg_with(Some("dead-device-token"));
        assert_eq!(cfg.effective_api_token(), "dead-device-token");
        assert!(clear_device_token_in(&mut cfg));
        assert!(cfg.device_token.is_none());
        assert_eq!(cfg.effective_api_token(), "bootstrap-token");
    }

    #[test]
    fn clearing_is_idempotent_when_no_device_token_is_held() {
        let mut cfg = cfg_with(None);
        assert!(!clear_device_token_in(&mut cfg));
        assert_eq!(cfg.effective_api_token(), "bootstrap-token");
    }

    // --- stranded recovery (v0.4.8): shared-token device stuck on 401s ---

    #[test]
    fn stranded_device_recovers_after_a_run_of_401s() {
        // Repro of the field case: no device token, hardware PUT 401s every
        // tick — before this path existed the device stayed stuck forever
        // (should_attempt_recovery correctly refuses no-token devices).
        assert!(should_attempt_stranded_recovery(
            Some(401),
            false,
            STRANDED_401_THRESHOLD,
            None,
            Instant::now(),
            COOLDOWN
        ));
    }

    #[test]
    fn a_single_401_without_a_token_stays_excluded() {
        // Guards the by-design case documented on should_attempt_recovery.
        assert!(!should_attempt_stranded_recovery(
            Some(401),
            false,
            1,
            None,
            Instant::now(),
            COOLDOWN
        ));
    }

    #[test]
    fn stranded_path_never_fires_while_holding_a_device_token() {
        assert!(!should_attempt_stranded_recovery(
            Some(401),
            true,
            STRANDED_401_THRESHOLD + 5,
            None,
            Instant::now(),
            COOLDOWN
        ));
    }

    #[test]
    fn stranded_recovery_respects_the_cooldown() {
        let base = Instant::now();
        let now = base + Duration::from_secs(600);
        assert!(!should_attempt_stranded_recovery(
            Some(401),
            false,
            STRANDED_401_THRESHOLD,
            Some(base + Duration::from_secs(540)),
            now,
            COOLDOWN
        ));
        assert!(should_attempt_stranded_recovery(
            Some(401),
            false,
            STRANDED_401_THRESHOLD,
            Some(base),
            now,
            COOLDOWN
        ));
    }

    #[test]
    fn non_401_failures_never_trigger_stranded_recovery() {
        let now = Instant::now();
        assert!(!should_attempt_stranded_recovery(
            Some(500),
            false,
            10,
            None,
            now,
            COOLDOWN
        ));
        assert!(!should_attempt_stranded_recovery(
            None, false, 10, None, now, COOLDOWN
        ));
    }

    #[test]
    fn api_error_status_extracts_the_http_code() {
        let unauthorized =
            crate::api::client::ApiError::HttpStatus(401, "Invalid token".to_string());
        assert_eq!(api_error_status(&unauthorized), Some(401));
    }
}

/// B1: overlapping registrations must not roll each other back.
#[cfg(test)]
mod registration_race_tests {
    use super::*;

    const KEY_A: &str = "FEM-15CCB0C7A857E62200373CCF72EAA7D4";
    const KEY_B: &str = "FEM-2A2A2A2A2A2A2A2A2A2A2A2A2A2A2A2A";

    #[test]
    fn a_failed_attempt_rolls_back_its_own_write() {
        // The ordinary case: nothing else touched the config, so the snapshot
        // is still the right thing to restore.
        assert!(should_restore_snapshot(Some(KEY_A), KEY_A));
    }

    #[test]
    fn a_failed_attempt_never_overwrites_a_sibling_that_succeeded() {
        // The field bug: this attempt failed, but another registration has
        // since stored a different key. Restoring here would write
        // miner_key = None and bounce a registered device to the wizard.
        assert!(!should_restore_snapshot(Some(KEY_B), KEY_A));
    }

    #[test]
    fn a_cleared_key_is_left_cleared() {
        // A deregistration landing during the retry window. The user asked for
        // that; a late failure path must not resurrect anything.
        assert!(!should_restore_snapshot(None, KEY_A));
    }

    #[tokio::test]
    async fn registration_attempts_are_serialized() {
        // Proves the guard actually excludes: the second lock cannot be taken
        // while the first is held, and becomes available once it is dropped.
        let first = REGISTRATION_IN_FLIGHT.lock().await;
        assert!(
            REGISTRATION_IN_FLIGHT.try_lock().is_err(),
            "a second registration must not proceed while one is in flight"
        );
        drop(first);
        assert!(
            REGISTRATION_IN_FLIGHT.try_lock().is_ok(),
            "the guard must release once the attempt finishes"
        );
    }
}

/// JuggaCrypto's report: Deregister appeared to do nothing, and reinstalling
/// FEM brought the device back registered to the same key. The server call
/// failed, so the local clear never ran, and the installer does not remove
/// %APPDATA% state — leaving no way to detach the device at all.
#[cfg(test)]
mod deregistration_tests {
    use super::should_clear_local;

    #[test]
    fn a_successful_server_call_clears_local_state() {
        assert!(should_clear_local(true, false));
    }

    #[test]
    fn a_failed_server_call_leaves_local_state_alone_by_default() {
        // Default behaviour is unchanged: don't silently detach from a
        // registration the server still believes in.
        assert!(!should_clear_local(false, false));
    }

    #[test]
    fn force_clears_local_state_even_when_the_server_call_failed() {
        // The user explicitly chose local cleanup from the second confirm.
        assert!(should_clear_local(false, true));
    }
}

/// BUG 11/12: pure decision — does this launch need to report the installed
/// version out of band (immediate heartbeat + lease action) instead of
/// waiting for the next periodic PoC tick to pick it up?
pub fn should_report_version_change(stored: Option<&str>, current: &str) -> bool {
    stored != Some(current)
}

/// PURE: may a version-change heartbeat be recorded as successful, given what
/// the server sent back?
///
/// The installation endpoint treats a FEM key as open registration and mints a
/// NEW device token on every upsert, so a heartbeat that does not come back
/// with one has left this device holding a token the server has already
/// replaced. Recording that as success would persist `last_reported_version`
/// and stop us ever retrying, while the device sits on dead credentials.
/// Treating it as a failure costs one duplicate POST on the next launch, which
/// is idempotent.
#[allow(dead_code)] // kept for its pinned unit tests; the version heartbeat no longer registers
pub fn version_heartbeat_succeeded(device_token: Option<&str>) -> bool {
    device_token.map(str::trim).is_some_and(|t| !t.is_empty())
}

/// BUG 11/12: on every launch of a device that is already registered
/// (miner_key + install_id present), if the installed binary version
/// differs from the last version this device told the server about, send an
/// immediate heartbeat carrying the new `software_version_installed` and
/// renew/acquire the mining lease right away, instead of waiting for the
/// next periodic PoC tick (which previously left the dashboard showing a
/// stale version, sometimes indefinitely if that tick's submission kept
/// failing). Only persists `last_reported_version` when the heartbeat
/// actually succeeds, so a failed attempt retries on the next launch.
pub async fn attempt_version_change_heartbeat(
    config: &std::sync::Arc<crate::config::store::ConfigStore>,
    api_client: &std::sync::Arc<crate::api::client::ApiClient>,
    current_version: &str,
) {
    let cfg = config.get();
    let (miner_key, install_id) = match (&cfg.miner_key, &cfg.install_id) {
        (Some(k), Some(id)) => (k.clone(), id.clone()),
        _ => return, // not registered yet — register_device reports the version itself
    };

    if !should_report_version_change(cfg.last_reported_version.as_deref(), current_version) {
        return;
    }

    tracing::info!(
        miner_key = %miner_key,
        from = cfg.last_reported_version.as_deref().unwrap_or("(none)"),
        to = current_version,
        "App version changed since last report — sending immediate heartbeat + lease action"
    );

    // Registering mints a NEW device token every time, so a device that already
    // holds one never registers just to report a version: the PoC document
    // carries the installed version, and the authenticated lease call below
    // proves the stored token still works. Only a device holding NO token
    // registers here, serialized with `attempt_device_token_migration` so the
    // two startup hooks cannot each mint (and invalidate) the other's token.
    {
        let _in_flight = REGISTRATION_IN_FLIGHT.lock().await;
        let cfg = config.get();
        if !holds_device_token(cfg.device_token.as_deref()) {
            let heartbeat = InstallationHeartbeat {
                miner_key: miner_key.clone(),
                install_id: install_id.clone(),
                miner_code: Some("FEM".to_string()),
                software_version_installed: Some(current_version.to_string()),
                poc_version_installed: Some("1.0.0".to_string()),
                hostname: std::env::var("COMPUTERNAME")
                    .ok()
                    .or_else(|| std::env::var("HOSTNAME").ok()),
                os: Some(std::env::consts::OS.to_string()),
                is_installed: Some(true),
                device_name: cfg.device_name.clone(),
            };
            match register_with_backoff(api_client, &heartbeat, REGISTER_BACKOFF_BASE).await {
                Ok(resp) => {
                    if let Some(token) = resp.device_token.filter(|t| !t.trim().is_empty()) {
                        match config.update(|c| c.device_token = Some(token.clone())) {
                            Ok(()) => api_client.set_bearer_token(token),
                            Err(e) => {
                                tracing::warn!(error = %e, "Device token could not be persisted");
                                return;
                            }
                        }
                    } else {
                        tracing::warn!(
                            "Registration returned no device token - will retry on next launch"
                        );
                        return;
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "Registration failed - will retry on next launch");
                    return;
                }
            }
        }
    }

    // Best-effort lease action. A failure here doesn't block persisting the
    // heartbeat success — the regular PoC tick's own lease renewal covers it.
    let action = crate::api::types::LeaseAction::default();
    let renew_result =
        crate::api::leases::renew(api_client, &miner_key, &install_id, &action).await;
    let lease_ok = match &renew_result {
        Ok(resp) if resp.granted => true,
        _ => {
            match crate::api::leases::acquire(api_client, &miner_key, &install_id, &action).await {
                Ok(resp) => resp.granted,
                Err(_) => false,
            }
        }
    };
    if !lease_ok {
        tracing::warn!(miner_key = %miner_key, "Version-change lease action did not grant — the next PoC tick will retry");
    }

    if lease_ok {
        if let Err(e) =
            config.update(|c| c.last_reported_version = Some(current_version.to_string()))
        {
            tracing::warn!(error = %e, "Failed to persist last_reported_version");
        }
    }
}

/// BUG 11/12 (Discord: "auto-update disconnects the device from the
/// dashboard, have to touch each device" / rozell 9/03; "config overwritten
/// on restart" / georgeparis 8/20): a device already on a per-device token
/// only reported its installed version via the periodic PoC tick, so the
/// dashboard could show a stale `software_version_installed` for up to a
/// full tick interval after an update — and if that tick's PUT failed for
/// any reason, indefinitely, until someone manually re-touched the device.
/// `should_report_version_change` is the pure decision this launch's startup
/// hook uses to force an immediate heartbeat + lease action instead of
/// waiting for the next tick.
#[cfg(test)]
mod version_change_tests {
    use super::should_report_version_change;

    #[test]
    fn a_version_bump_since_the_last_report_must_report() {
        assert!(should_report_version_change(Some("0.4.27"), "0.4.28"));
    }

    #[test]
    fn the_same_version_as_last_report_must_not_report_again() {
        assert!(!should_report_version_change(Some("0.4.28"), "0.4.28"));
    }

    #[test]
    fn no_prior_report_on_a_registered_device_must_report() {
        // e.g. a device registered before this field existed.
        assert!(should_report_version_change(None, "0.4.28"));
    }
}

/// The version-change heartbeat POSTs to the installation endpoint, which for a
/// FEM key is open registration and therefore mints a NEW device token every
/// time. v0.4.32 and earlier discarded the response (`Ok(_) => true`) while the
/// other four heartbeat call sites all persisted it, so every auto-update left
/// the device holding a token the server had just replaced.
///
/// Observed on a real device, v0.4.31 -> v0.4.32:
///   01:22:04  WARN Version-change lease action did not grant
///   01:22:16  WARN PoC submission failed  HTTP 401 Unauthorized: Invalid token
///   01:22:21  WARN Server rejected the device token (HTTP 401) — re-registering
///
/// which is the Discord report quoted above ("auto-update disconnects the
/// device from the dashboard"). The stale `software_version_installed` in
/// PoC.installations was the visible residue of the same thing.
#[cfg(test)]
mod version_heartbeat_token_tests {
    use super::version_heartbeat_succeeded;

    #[test]
    fn a_returned_token_means_the_heartbeat_can_be_recorded() {
        assert!(version_heartbeat_succeeded(Some("fem_abc123")));
    }

    /// The case that matters: no token back means this device is now holding
    /// credentials the server has already rotated away from. Recording that as
    /// success persists `last_reported_version` and guarantees we never retry.
    #[test]
    fn no_returned_token_must_not_be_recorded_as_success() {
        assert!(
            !version_heartbeat_succeeded(None),
            "a heartbeat that returned no token has left this device on a dead \
             token — it must retry, not persist last_reported_version"
        );
    }

    /// A blank token is not a token. Adopting one would set the bearer header
    /// to an empty string and 401 every subsequent request.
    #[test]
    fn a_blank_token_is_treated_as_no_token() {
        assert!(!version_heartbeat_succeeded(Some("")));
        assert!(!version_heartbeat_succeeded(Some("   ")));
    }

    /// The predicate above has been unit-testable all along; what actually broke
    /// was the CALL SITE, which discarded the response entirely. That path is an
    /// async fn doing real network I/O and cannot be unit-tested, so it is
    /// pinned by source assertion — scoped to this one function, comments
    /// stripped, needles assembled at runtime so the assertion cannot match
    /// itself.
    #[test]
    fn the_version_change_heartbeat_adopts_the_rotated_token() {
        let code: String = include_str!("device.rs")
            .lines()
            .map(|l| l.split("//").next().unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n");
        let start = code
            .find("pub async fn attempt_version_change_heartbeat")
            .expect("the version-change hook must exist");
        let end = code[start..]
            .find("\n#[cfg(test)]")
            .map(|i| start + i)
            .unwrap_or(code.len());
        let body = &code[start..end];

        let persist = format!("c.device_token = Som{}", "e(token");
        let adopt = format!("api_client.set_bearer{}token(", '_');
        assert!(
            body.contains(&persist),
            "the rotated token must be persisted, or the next launch starts on a dead token"
        );
        assert!(
            body.contains(&adopt),
            "the rotated token must also be adopted in-process, or THIS run keeps \
             401ing until the app is restarted"
        );
    }
}

/// BUG 10 / RC4 (RailgunDude): "On reinstall + miner-key entry, the device did
/// not register until after ANOTHER reboot."
///
/// Two compounding traps.
///
/// (1) HALF-REGISTRATION. `register_device` writes `miner_key` BEFORE the API
/// call but persists `install_id` only on success. `DeviceInfo.registered` is
/// `miner_key.is_some()`, and `App.tsx` uses exactly that to choose AppShell
/// over Wizard — so after a failed first registration the wizard never comes
/// back, while all three startup recovery hooks AND `deregister_device` are
/// gated on `install_id.is_some()` and return early. The device is stuck with
/// no self-service exit at all.
///
/// (2) THE 409 TRAP. On a reinstall the server returns 409 / "already
/// registered" for the key the user just re-entered. That is non-retryable, so
/// the error arm rolls `miner_key` back to `None`, which puts the user back in
/// the Wizard to retype the same key and get the same 409. The error text says
/// "Open Settings to confirm your miner key" — but Settings is unreachable,
/// because the Wizard owns the whole screen. Independently corroborated: a peer
/// measured 485 `main.devices` rows with `is_registered:true` and NO address,
/// which is exactly the population that answers ALREADY_REGISTERED.
#[cfg(test)]
mod bug10_registration_recovery_tests {
    use super::*;

    #[test]
    fn a_key_without_an_install_id_is_pending_not_complete() {
        assert_eq!(
            registration_state(Some("FEM-A"), None),
            RegistrationState::Pending
        );
        assert_eq!(
            registration_state(Some("FEM-A"), Some("i-1")),
            RegistrationState::Complete
        );
        assert_eq!(
            registration_state(None, None),
            RegistrationState::Unregistered
        );
        // A stray install_id with no key is not a registration.
        assert_eq!(
            registration_state(None, Some("i-1")),
            RegistrationState::Unregistered
        );
    }

    /// SAFETY NET: `registered` must stay bit-identical to the old rule, or a
    /// half-registered device gets routed back into the Wizard — the exact
    /// regression class `resolve_stored_miner_key` and `should_restore_snapshot`
    /// were written to fix.
    #[test]
    fn the_registered_flag_is_bit_identical_to_the_old_rule() {
        for (k, i) in [
            (None, None),
            (None, Some("i")),
            (Some("FEM-A"), None),
            (Some("FEM-A"), Some("i")),
        ] {
            let old_rule = k.is_some();
            assert_eq!(
                registration_state(k, i) != RegistrationState::Unregistered,
                old_rule,
                "registered must not change meaning for ({k:?}, {i:?})"
            );
        }
    }

    #[test]
    fn a_half_registered_device_is_reconciled_after_the_cooldown() {
        let now = std::time::Instant::now();
        let cooldown = std::time::Duration::from_secs(600);
        // Never attempted -> go now.
        assert!(should_attempt_registration_completion(
            true, false, None, now, cooldown
        ));
        // Just attempted -> wait.
        assert!(!should_attempt_registration_completion(
            true,
            false,
            Some(now),
            now,
            cooldown
        ));
        // Cooldown elapsed -> go again.
        assert!(should_attempt_registration_completion(
            true,
            false,
            Some(now - cooldown - std::time::Duration::from_secs(1)),
            now,
            cooldown
        ));
    }

    #[test]
    fn a_complete_or_unregistered_device_is_never_reconciled() {
        let now = std::time::Instant::now();
        let cooldown = std::time::Duration::from_secs(600);
        assert!(!should_attempt_registration_completion(
            true, true, None, now, cooldown
        ));
        assert!(!should_attempt_registration_completion(
            false, false, None, now, cooldown
        ));
    }

    #[test]
    fn an_already_registered_conflict_keeps_the_local_binding() {
        assert!(conflict_means_keep_local_binding(Some(409), ""));
        assert!(conflict_means_keep_local_binding(
            Some(400),
            "device already registered"
        ));
        assert!(conflict_means_keep_local_binding(
            None,
            "Already Registered"
        ));
    }

    /// An IP conflict is a DIFFERENT device owning the slot — this key genuinely
    /// did not register, so rolling back is correct there.
    #[test]
    fn an_ip_conflict_still_rolls_back() {
        assert!(!conflict_means_keep_local_binding(
            Some(409),
            "IP_ALREADY_REGISTERED"
        ));
        assert!(!conflict_means_keep_local_binding(
            Some(500),
            "internal error"
        ));
        assert!(!conflict_means_keep_local_binding(
            Some(401),
            "unauthorized"
        ));
    }
}

/// Commit 3: a half-registered device now retries on the 60s PoC tick, not only
/// at startup. That turns a one-shot into a loop, which makes the identity of
/// the retry matter.
///
/// hardwareapi's `upsert_installation` is keyed on `{miner_key, install_id}`, so
/// a fresh id per attempt is a DIFFERENT document. If the server succeeds but the
/// response is lost, the next retry would create another row — once per 10
/// minutes, per device, indefinitely. The retry must reuse one pending id so the
/// POST is idempotent server-side.
#[cfg(test)]
mod c3_retry_identity_tests {
    use super::*;

    #[test]
    fn a_pending_install_id_is_reused_rather_than_regenerated() {
        let fresh = "fresh-id-should-not-win";
        assert_eq!(
            install_id_for_attempt(Some("pending-abc"), fresh),
            "pending-abc",
            "a retry must re-upsert the SAME server document, not create a new one"
        );
    }

    #[test]
    fn the_first_attempt_adopts_the_freshly_generated_id() {
        assert_eq!(install_id_for_attempt(None, "fresh-abc"), "fresh-abc");
    }

    /// A blank or whitespace pending value is not a usable id — treat it as
    /// absent rather than POSTing an empty install_id into the path.
    #[test]
    fn a_blank_pending_id_is_treated_as_absent() {
        assert_eq!(install_id_for_attempt(Some(""), "fresh"), "fresh");
        assert_eq!(install_id_for_attempt(Some("   "), "fresh"), "fresh");
    }

    /// Two consecutive retries with the same pending value must produce the
    /// same id — this is the whole point.
    #[test]
    fn repeated_retries_all_target_one_document() {
        let ids: Vec<String> = (0..5)
            .map(|i| install_id_for_attempt(Some("stable-id"), &format!("fresh-{i}")))
            .collect();
        assert!(
            ids.iter().all(|id| id == "stable-id"),
            "every retry must reuse the pending id, got {ids:?}"
        );
    }
}
