#[cfg(feature = "desktop")]
use crate::integrations::reward_model;
use serde::Serialize;
#[cfg(feature = "desktop")]
use std::sync::atomic::Ordering;

#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
const DEFAULT_BASE_REWARD: f64 = 0.0;
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
const DEFAULT_REWARD_AMOUNT: f64 = 0.0;
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
const DEFAULT_REWARD_TOKEN_ASA_ID: &str = "";
const DEFAULT_REWARD_TOKEN_NAME: &str = "\u{2014}";
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
const DEFAULT_STAKE_TOKEN_ASA_ID: &str = "";
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
const DEFAULT_STAKE_TOKEN_NAME: &str = "\u{2014}";
const SLOTS_PER_DAY: u32 = 144;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RewardTokenSummary {
    pub name: String,
    pub asa_id: String,
    pub amount: f64,
    pub estimated_daily: f64,
}

#[derive(Debug, Serialize)]
pub struct RewardSummary {
    pub active_count: u32,
    pub total_count: u32,
    pub proportion: f64,
    pub estimated_daily: f64,
    pub base_reward: f64,
    pub reward_amount: f64,
    pub reward_token_asa_id: String,
    pub reward_token_name: String,
    pub reward_tokens: Vec<RewardTokenSummary>,
    pub stake_token_asa_id: String,
    pub stake_token_name: String,
    pub stake_multiplier: f64,
    pub stake_label: String,
    /// Active (enabled AND healthy) counts per reward category. `partner`
    /// excludes the two required integrations, which pay through
    /// `required_component` and `second_required_boost` instead.
    pub required_active: u32,
    pub partner_active: u32,
    pub community_active: u32,
    /// 1.0 once at least one required integration is healthy, else 0.0.
    pub required_component: f64,
    /// Total boost fraction earned on top of `required_component`.
    pub boost: f64,
    /// `required_component + boost` — what `base_reward` is multiplied by.
    pub integration_multiplier: f64,
    /// True once the reward config has been resolved at least once (either a
    /// live `/versions/FEM` fetch succeeded, or a prior PoC-loop tick already
    /// cached a positive base reward). False on the very first render after
    /// launch, before the 60s PoC-loop tick has done its first network
    /// round-trip — the frontend must not present `base_reward`/
    /// `estimated_daily` as real numbers while this is false.
    pub config_ready: bool,
    /// True once the verified-stake lookup has resolved, OR the device has no
    /// miner key at all (an unregistered device's 0x multiplier is truthful,
    /// not a cold-cache placeholder). False means `stake_multiplier`/
    /// `stake_label` are best-guess defaults, not confirmed data.
    pub stake_data_ready: bool,
}

/// Clamp any non-finite (`NaN`, `±Inf`), negative, or `-0.0` reward/multiplier
/// value to `+0.0` so `serde_json` never emits `null` for a non-finite `f64`
/// and negative payouts cannot propagate through calculations.
pub(crate) fn sanitize_non_negative(v: f64) -> f64 {
    if v.is_finite() && v > 0.0 {
        v
    } else {
        0.0
    }
}

/// Pure readiness computation, unit-testable without a `tauri::State`.
///
/// `config_present`  — `cached_reward_config` has resolved at least once.
/// `cached_base`     — the last cached `base_reward` value (0.0 = never warmed).
/// `verified_present` — `cached_verified_status` has resolved at least once.
/// `has_key`         — the device has a saved miner key (i.e. is/was registered).
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
fn readiness(
    config_present: bool,
    cached_base: f64,
    verified_present: bool,
    has_key: bool,
) -> (bool, bool) {
    let config_ready = config_present || sanitize_non_negative(cached_base) > 0.0;
    // An unregistered device has no verified-stake call to wait on — its 0x
    // multiplier is already the whole truth, so it's "ready" by definition.
    let stake_data_ready = verified_present || !has_key;
    (config_ready, stake_data_ready)
}

/// Build a backward-compatible `RewardConfig` from `/versions/FEM` that supports
/// both FRY 2.0 multi-token `reward_tokens` arrays (`fNODE`, `fVPN`, `tFRY`) and
/// legacy scalar `reward_amount` / `reward_token_asa_id` / `reward_token_name`.
pub fn build_reward_config_from_version(
    info: &crate::api::types::VersionInfo,
) -> Option<crate::api::types::RewardConfig> {
    let valid_tokens: Vec<crate::api::types::RewardToken> = info
        .reward_tokens
        .as_ref()
        .map(|list| {
            list.iter()
                .filter_map(|t| {
                    let name = t.name.trim();
                    if name.is_empty() || name == DEFAULT_REWARD_TOKEN_NAME {
                        return None;
                    }
                    Some(crate::api::types::RewardToken {
                        name: name.to_string(),
                        asa_id: t.asa_id.trim().to_string(),
                        amount: sanitize_non_negative(t.amount),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    if !valid_tokens.is_empty() {
        let primary = valid_tokens
            .iter()
            .find(|t| t.amount > 0.0)
            .unwrap_or(&valid_tokens[0]);
        let reward_amount = info
            .reward_amount
            .filter(|a| a.is_finite() && *a > 0.0)
            .or_else(|| info.base_reward.filter(|a| a.is_finite() && *a > 0.0))
            .unwrap_or(primary.amount);
        let reward_token_asa_id = info
            .reward_token_asa_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| primary.asa_id.clone());
        let reward_token_name = info
            .reward_token_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != DEFAULT_REWARD_TOKEN_NAME)
            .map(str::to_string)
            .unwrap_or_else(|| primary.name.clone());
        return Some(crate::api::types::RewardConfig {
            key: "FEM".to_string(),
            reward_amount: sanitize_non_negative(reward_amount),
            reward_token_asa_id,
            reward_token_name,
            reward_tokens: valid_tokens,
            stake_token_asa_id: String::new(),
            stake_token_name: String::new(),
        });
    }

    if let (Some(amount), Some(name)) = (info.reward_amount, info.reward_token_name.as_deref()) {
        let clean_name = name.trim();
        if clean_name.is_empty() || clean_name == DEFAULT_REWARD_TOKEN_NAME {
            return None;
        }
        let clean_asa = info
            .reward_token_asa_id
            .as_deref()
            .unwrap_or("")
            .trim()
            .to_string();
        let clean_amount = sanitize_non_negative(amount);
        return Some(crate::api::types::RewardConfig {
            key: "FEM".to_string(),
            reward_amount: clean_amount,
            reward_token_asa_id: clean_asa.clone(),
            reward_token_name: clean_name.to_string(),
            reward_tokens: vec![crate::api::types::RewardToken {
                name: clean_name.to_string(),
                asa_id: clean_asa,
                amount: clean_amount,
            }],
            stake_token_asa_id: String::new(),
            stake_token_name: String::new(),
        });
    }

    None
}

/// Resolve per-token summaries from either `RewardConfig.reward_tokens` (multi-token)
/// or scalar fields (backward-compatible single-token fallback).
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
pub(crate) fn resolve_reward_tokens(
    config: Option<&crate::api::types::RewardConfig>,
    base_reward: f64,
    integration_multiplier: f64,
    stake_multiplier: f64,
) -> Vec<RewardTokenSummary> {
    let clean_integ = sanitize_non_negative(integration_multiplier);
    let clean_stake = sanitize_non_negative(stake_multiplier);
    let mult = sanitize_non_negative(clean_integ * clean_stake);
    let Some(cfg) = config else {
        return Vec::new();
    };

    let valid_multi: Vec<&crate::api::types::RewardToken> = cfg
        .reward_tokens
        .iter()
        .filter(|t| !t.name.trim().is_empty() && t.name.trim() != DEFAULT_REWARD_TOKEN_NAME)
        .collect();

    if !valid_multi.is_empty() {
        return valid_multi
            .into_iter()
            .map(|t| {
                let amount = sanitize_non_negative(t.amount);
                RewardTokenSummary {
                    name: t.name.trim().to_string(),
                    asa_id: t.asa_id.trim().to_string(),
                    amount,
                    estimated_daily: sanitize_non_negative(amount * mult),
                }
            })
            .collect();
    }

    let scalar_name = cfg.reward_token_name.trim();
    if scalar_name.is_empty() || scalar_name == DEFAULT_REWARD_TOKEN_NAME {
        return Vec::new();
    }

    let clean_cfg_amount = sanitize_non_negative(cfg.reward_amount);
    let amount = if clean_cfg_amount > 0.0 {
        clean_cfg_amount
    } else {
        sanitize_non_negative(base_reward)
    };
    vec![RewardTokenSummary {
        name: scalar_name.to_string(),
        asa_id: cfg.reward_token_asa_id.trim().to_string(),
        amount,
        estimated_daily: sanitize_non_negative(amount * mult),
    }]
}

/// Load the 144 UTC PoC slots for `date` (defaulting to today's UTC date key so
/// slot indices `0..143` align 1:1 with `poc::reporter::current_slot_number()`).
pub fn load_poc_slots_for_date(
    poc_cache: &crate::poc::cache::PocCache,
    date: Option<String>,
) -> Result<Vec<crate::poc::PocSlot>, String> {
    let date = date.unwrap_or_else(crate::poc::cache::PocCache::utc_today);
    let cached = poc_cache.load(&date).map_err(|e| e.to_string())?;

    let mut by_index: std::collections::HashMap<u32, crate::poc::PocSlot> =
        std::collections::HashMap::new();
    for slot in cached {
        by_index.insert(
            slot.slot_number,
            crate::poc::PocSlot {
                slot_index: slot.slot_number,
                data: slot.data,
                online: slot.online,
                mac_match: slot.mac_match,
                pol: slot.pol,
                poi: slot.poi,
                poa: slot.poa,
                tools_active: slot.tools_active,
                tools_count: slot.tools_count,
                multiplier: slot.multiplier,
            },
        );
    }

    let mut slots = Vec::with_capacity(SLOTS_PER_DAY as usize);
    for i in 0..SLOTS_PER_DAY {
        slots.push(by_index.remove(&i).unwrap_or(crate::poc::PocSlot {
            slot_index: i,
            data: false,
            online: false,
            mac_match: false,
            pol: false,
            poi: false,
            poa: false,
            tools_active: Vec::new(),
            tools_count: 0,
            multiplier: 0.0,
        }));
    }
    Ok(slots)
}

#[cfg(test)]
mod readiness_tests {
    use super::{
        build_reward_config_from_version, readiness, resolve_reward_tokens, sanitize_non_negative,
    };
    use crate::api::types::{RewardConfig, RewardToken, VersionInfo};

    #[test]
    fn cold_cache_registered_device_is_not_ready() {
        assert_eq!(readiness(false, 0.0, false, true), (false, false));
    }

    #[test]
    fn warm_cache_registered_device_is_ready() {
        assert_eq!(readiness(true, 1.5, true, true), (true, true));
    }

    #[test]
    fn unregistered_device_stake_data_is_always_ready() {
        // No miner key → nothing to wait on; the 0x multiplier is truthful.
        let (config_ready, stake_data_ready) = readiness(false, 0.0, false, false);
        assert!(!config_ready);
        assert!(stake_data_ready);
    }

    #[test]
    fn a_previously_cached_positive_base_reward_counts_as_config_ready() {
        // config re-resolves to None on a transient API hiccup, but a prior
        // tick already cached a real number — don't regress to a placeholder.
        let (config_ready, _) = readiness(false, 2.75, false, true);
        assert!(config_ready);
    }

    #[test]
    fn multi_token_version_info_builds_and_scales_three_fry2_tokens() {
        let json = r#"{
            "software_version_needed": "0.4.46",
            "poc_version_needed": "2.0.0",
            "reward_tokens": [
                {"name": "fNODE", "asa_id": "2485202024", "amount": 14.88},
                {"name": "fVPN", "asa_id": 2485198745, "amount": 10.0},
                {"name": "tFRY", "asa_id": "2681521901", "amount": 25.0}
            ]
        }"#;
        let info: VersionInfo = serde_json::from_str(json).expect("VersionInfo parses");
        let cfg = build_reward_config_from_version(&info).expect("RewardConfig built");
        assert_eq!(cfg.reward_token_name, "fNODE");
        assert_eq!(cfg.reward_token_asa_id, "2485202024");
        assert_eq!(cfg.reward_tokens.len(), 3);
        assert_eq!(
            cfg.reward_tokens[1],
            RewardToken {
                name: "fVPN".to_string(),
                asa_id: "2485198745".to_string(),
                amount: 10.0,
            }
        );

        let summaries = resolve_reward_tokens(Some(&cfg), cfg.reward_amount, 1.25, 3.0);
        assert_eq!(summaries.len(), 3);
        assert_eq!(summaries[0].name, "fNODE");
        assert!((summaries[0].estimated_daily - 55.80).abs() < 1e-9);
        assert_eq!(summaries[1].name, "fVPN");
        assert!((summaries[1].estimated_daily - 37.50).abs() < 1e-9);
        assert_eq!(summaries[2].name, "tFRY");
        assert!((summaries[2].estimated_daily - 93.75).abs() < 1e-9);
    }

    #[test]
    fn legacy_scalar_version_info_remains_backward_compatible() {
        let json = r#"{
            "reward_amount": 14.88,
            "reward_token_asa_id": "2485202024",
            "reward_token_name": "fNODE"
        }"#;
        let info: VersionInfo = serde_json::from_str(json).expect("legacy VersionInfo parses");
        let cfg = build_reward_config_from_version(&info).expect("legacy RewardConfig built");
        assert_eq!(cfg.reward_token_name, "fNODE");
        assert_eq!(cfg.reward_tokens.len(), 1);
        let summaries = resolve_reward_tokens(Some(&cfg), cfg.reward_amount, 1.0, 2.0);
        assert_eq!(summaries.len(), 1);
        assert!((summaries[0].estimated_daily - 29.76).abs() < 1e-9);
    }

    #[test]
    fn serde_null_and_integer_asa_hardening_and_trimming() {
        let json = r#"{
            "reward_amount": 0.0,
            "base_reward": 0.0,
            "reward_token_asa_id": 2485202024,
            "reward_token_name": "  fNODE  ",
            "reward_tokens": [
                {"name": null, "asa_id": -99, "amount": null},
                {"name": "  fNODE ", "asa_id": " 2485202024 ", "amount": 0.0},
                {"name": " fVPN ", "asa_id": 2485198745.0, "amount": 10.0},
                {"name": "tFRY", "asa_id": -5, "amount": -12.5}
            ]
        }"#;
        let info: VersionInfo = serde_json::from_str(json).expect("hardened VersionInfo parses");
        assert_eq!(info.reward_token_asa_id.as_deref(), Some("2485202024"));

        let cfg = build_reward_config_from_version(&info).expect("RewardConfig built");
        // Zero scalar reward_amount/base_reward falls back to first positive token amount (10.0).
        assert_eq!(cfg.reward_amount, 10.0);
        assert_eq!(cfg.reward_token_name, "fNODE");
        assert_eq!(cfg.reward_token_asa_id, "2485202024");
        // Null-name entry filtered out; remaining 3 entries trimmed and sanitized.
        assert_eq!(cfg.reward_tokens.len(), 3);
        assert_eq!(cfg.reward_tokens[0].name, "fNODE");
        assert_eq!(cfg.reward_tokens[0].asa_id, "2485202024");
        assert_eq!(cfg.reward_tokens[1].name, "fVPN");
        assert_eq!(cfg.reward_tokens[1].asa_id, "2485198745");
        assert_eq!(cfg.reward_tokens[2].name, "tFRY");
        assert_eq!(cfg.reward_tokens[2].asa_id, "");
        assert_eq!(cfg.reward_tokens[2].amount, 0.0);

        // RewardConfig with explicit null reward_tokens deserializes to empty Vec.
        let cfg_null: RewardConfig =
            serde_json::from_str(r#"{"key":"FEM","reward_tokens":null}"#).expect("null tokens ok");
        assert!(cfg_null.reward_tokens.is_empty());
    }

    #[test]
    fn sanitize_non_negative_clamps_nan_infinity_negatives_and_overflow() {
        assert_eq!(sanitize_non_negative(f64::NAN), 0.0);
        assert_eq!(sanitize_non_negative(f64::INFINITY), 0.0);
        assert_eq!(sanitize_non_negative(f64::NEG_INFINITY), 0.0);
        assert_eq!(sanitize_non_negative(-5.0), 0.0);
        assert_eq!(sanitize_non_negative(4.25), 4.25);

        let cfg = RewardConfig {
            key: "FEM".to_string(),
            reward_amount: f64::NAN,
            reward_token_asa_id: "2485202024".to_string(),
            reward_token_name: "fNODE".to_string(),
            reward_tokens: vec![
                RewardToken {
                    name: "fNODE".to_string(),
                    asa_id: "2485202024".to_string(),
                    amount: f64::INFINITY,
                },
                RewardToken {
                    name: "fVPN".to_string(),
                    asa_id: "2485198745".to_string(),
                    amount: -4.0,
                },
                RewardToken {
                    name: "tFRY".to_string(),
                    asa_id: "2681521901".to_string(),
                    amount: f64::MAX,
                },
            ],
            stake_token_asa_id: String::new(),
            stake_token_name: String::new(),
        };

        let out = resolve_reward_tokens(Some(&cfg), f64::NAN, 2.0, 2.0);
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].amount, 0.0);
        assert_eq!(out[0].estimated_daily, 0.0);
        assert_eq!(out[1].amount, 0.0);
        assert_eq!(out[1].estimated_daily, 0.0);
        // f64::MAX * 4.0 overflows to INFINITY -> clamped to 0.0 (never serialized as JSON null).
        assert_eq!(out[2].estimated_daily, 0.0);
        let serialized = serde_json::to_string(&out).expect("serializes cleanly");
        assert!(!serialized.contains("null"));
    }

    #[test]
    fn asa_f64_rejects_huge_and_negative_zero_and_normalizes_neg_zero() {
        // -0.0 normalizes strictly to +0.0 (positive sign bit)
        let norm = sanitize_non_negative(-0.0);
        assert_eq!(norm, 0.0);
        assert!(norm.is_sign_positive());

        // Huge floats (1e308), > u64::MAX (18446744073709551617), and -0.0 must be rejected to ""
        let json = r#"{
            "reward_tokens": [
                {"name": "A", "asa_id": 1e308, "amount": 0.0},
                {"name": "B", "asa_id": 18446744073709551617, "amount": 5.0},
                {"name": "C", "asa_id": -0.0, "amount": 1.0}
            ]
        }"#;
        let info: VersionInfo = serde_json::from_str(json).expect("edge-case ASA parses");
        let cfg = build_reward_config_from_version(&info).expect("RewardConfig built");
        assert_eq!(cfg.reward_tokens[0].asa_id, "");
        assert_eq!(cfg.reward_tokens[1].asa_id, "");
        assert_eq!(cfg.reward_tokens[2].asa_id, "");
        // Primary picks first positive token ("B", amount 5.0) so name & amount stay consistent
        assert_eq!(cfg.reward_token_name, "B");
        assert_eq!(cfg.reward_amount, 5.0);

        // Legacy scalar without reward_token_asa_id still builds RewardConfig
        let legacy_no_asa: VersionInfo =
            serde_json::from_str(r#"{"reward_amount": 7.5, "reward_token_name": "fNODE"}"#)
                .expect("legacy no-asa parses");
        let legacy_cfg =
            build_reward_config_from_version(&legacy_no_asa).expect("legacy no-asa builds");
        assert_eq!(legacy_cfg.reward_token_name, "fNODE");
        assert_eq!(legacy_cfg.reward_token_asa_id, "");
        assert_eq!(legacy_cfg.reward_amount, 7.5);

        // RewardConfig.stake_token_asa_id also uses deserialize_asa_id
        let cfg_stake_asa: RewardConfig =
            serde_json::from_str(r#"{"key":"FEM","stake_token_asa_id":3612979527}"#)
                .expect("stake_token_asa_id int parses");
        assert_eq!(cfg_stake_asa.stake_token_asa_id, "3612979527");
    }
}

#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn get_reward_summary(
    state: tauri::State<'_, crate::AppState>,
) -> Result<RewardSummary, String> {
    let registry = state.registry.lock().map_err(|e| e.to_string())?;

    // The estimate multiplies by the integration reward model, not by a raw
    // enabled/total proportion: one healthy required integration earns the full
    // base, the second adds a boost, and optional integrations pay whether or
    // not a required one is running. "Active" is enabled AND healthy, matching
    // what the PoC reporter submits — an enabled-but-unhealthy integration
    // earns nothing, so counting it would promise a reward that never arrives.
    let counts = {
        let last = state.last_health.read().map_err(|e| e.to_string())?;
        let states: Vec<(String, bool, bool)> = registry
            .list()
            .into_iter()
            .map(|i| {
                let id = i.id().to_string();
                let healthy = matches!(
                    last.get(&id),
                    Some(crate::integrations::HealthStatus::Healthy)
                );
                (id, registry.is_enabled(i.id()), healthy)
            })
            .collect();
        reward_model::count_active(
            states
                .iter()
                .map(|(id, enabled, healthy)| (id.as_str(), *enabled, *healthy)),
        )
    };
    let integration_multiplier = sanitize_non_negative(counts.multiplier());
    // Kept for the frontend's existing breakdown row: the base component only.
    let proportion = sanitize_non_negative(reward_model::required_component(counts.required));

    let bits = state.cached_base_reward.load(Ordering::Relaxed);
    let cached = sanitize_non_negative(f64::from_bits(bits));

    let config = state
        .cached_reward_config
        .read()
        .map_err(|e| e.to_string())?;
    let (
        reward_amount,
        reward_token_asa_id,
        reward_token_name,
        stake_token_asa_id,
        stake_token_name,
    ) = config.as_ref().map_or(
        (
            DEFAULT_REWARD_AMOUNT,
            DEFAULT_REWARD_TOKEN_ASA_ID.to_string(),
            DEFAULT_REWARD_TOKEN_NAME.to_string(),
            DEFAULT_STAKE_TOKEN_ASA_ID.to_string(),
            DEFAULT_STAKE_TOKEN_NAME.to_string(),
        ),
        |c| {
            (
                sanitize_non_negative(c.reward_amount),
                c.reward_token_asa_id.clone(),
                c.reward_token_name.clone(),
                c.stake_token_asa_id.clone(),
                c.stake_token_name.clone(),
            )
        },
    );

    let base_reward = sanitize_non_negative(if config.is_some() {
        reward_amount
    } else if cached > 0.0 {
        cached
    } else {
        DEFAULT_BASE_REWARD
    });

    // Stake multiplier: look up from cached stake_tiers (from /versions/FEM)
    // and cached verified status (from /credentials/{key}/verified)
    let tiers = state.cached_stake_tiers.read().map_err(|e| e.to_string())?;
    let verified = state
        .cached_verified_status
        .read()
        .map_err(|e| e.to_string())?;
    let has_key = state.config.get().miner_key.is_some();
    let (config_ready, stake_data_ready) =
        readiness(config.is_some(), cached, verified.is_some(), has_key);

    let (stake_multiplier, stake_label) = match (&*tiers, &*verified) {
        (Some(tiers), Some(vs)) => {
            // /credentials call succeeded → device IS registered.
            // verified = "has verification stake", NOT "is registered".
            // Look up tier from staked.type; default to "none" (registered, no stake = 1×)
            let tier_key = vs
                .staked
                .as_ref()
                .and_then(|s| s.stake_type.as_deref())
                .unwrap_or("none");
            tiers
                .get(tier_key)
                .map_or((1.0, "No stake".to_string()), |t| {
                    (t.multiplier, t.label.clone())
                })
        }
        (Some(tiers), None) => {
            // Verified status not yet fetched — check if device is registered
            if has_key {
                tiers
                    .get("none")
                    .map_or((1.0, "No stake".to_string()), |t| {
                        (t.multiplier, t.label.clone())
                    })
            } else {
                tiers
                    .get("unregistered")
                    .map_or((0.0, "Not registered".to_string()), |t| {
                        (t.multiplier, t.label.clone())
                    })
            }
        }
        _ => {
            // No cached data yet — use registration state as best guess
            if has_key {
                (1.0, "No stake".to_string())
            } else {
                (0.0, "Not registered".to_string())
            }
        }
    };

    let stake_multiplier = sanitize_non_negative(stake_multiplier);
    let effective_mult = sanitize_non_negative(integration_multiplier * stake_multiplier);
    let estimated_daily = sanitize_non_negative(base_reward * effective_mult);
    let reward_tokens = resolve_reward_tokens(
        config.as_ref(),
        base_reward,
        integration_multiplier,
        stake_multiplier,
    );

    Ok(RewardSummary {
        active_count: counts.required + counts.partner + counts.community,
        total_count: registry.total_count(),
        proportion,
        estimated_daily,
        base_reward,
        reward_amount,
        reward_token_asa_id,
        reward_token_name,
        reward_tokens,
        stake_token_asa_id,
        stake_token_name,
        stake_multiplier,
        stake_label,
        required_active: counts.required,
        partner_active: counts.partner,
        community_active: counts.community,
        required_component: sanitize_non_negative(reward_model::required_component(
            counts.required,
        )),
        boost: sanitize_non_negative(reward_model::boost(
            counts.required,
            counts.partner,
            counts.community,
        )),
        integration_multiplier,
        config_ready,
        stake_data_ready,
    })
}

#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn get_poc_slots(
    date: Option<String>,
    state: tauri::State<'_, crate::AppState>,
) -> Result<Vec<crate::poc::PocSlot>, String> {
    load_poc_slots_for_date(&state.poc_cache, date)
}
