use super::*;
use crate::api::client::ApiError;
use crate::api::types::{ApiPocSlot, ReportingStatus};
use crate::poc::cache::PocCache;

fn sample_slot(slot_number: u32) -> ApiPocSlot {
    ApiPocSlot {
        slot_number,
        data: true,
        online: true,
        mac_match: true,
        pol: true,
        poi: true,
        poa: true,
        tools_active: vec!["aem".to_string()],
        tools_count: 1,
        multiplier: 1.0,
    }
}

#[test]
fn r39_classify_poc_response_handles_exact_zeus_payloads_and_403_404_distinction() {
    // Exact ZEUS00 unregistered payload
    let zeus_unreg = classify_poc_response(&Ok(
        r#"{"ok":true,"registered":false,"registration_status":"UNREGISTERED_KEY"}"#.to_string(),
    ));
    assert!(!zeus_unreg.accepted);
    assert!(zeus_unreg.unregistered_key);
    assert!(zeus_unreg
        .unregistered_key_reason
        .as_deref()
        .unwrap()
        .contains("UNREGISTERED_KEY"));

    // Exact ZEUS00 registered payload: registered=true MUST short-circuit to accepted
    let zeus_reg = classify_poc_response(&Ok(
        r#"{"ok":true,"registered":true,"registration_status":"REGISTERED"}"#.to_string(),
    ));
    assert!(zeus_reg.accepted);
    assert!(!zeus_reg.unregistered_key);
    assert!(zeus_reg.unregistered_key_reason.is_none());

    // Minimal legacy ok payload
    let minimal_ok = classify_poc_response(&Ok(r#"{"ok":true}"#.to_string()));
    assert!(minimal_ok.accepted);
    assert!(!minimal_ok.unregistered_key);

    // Unknown registration_status must NOT falsely flag UNREGISTERED_KEY
    let unknown_status = classify_poc_response(&Ok(
        r#"{"ok":true,"registration_status":"unknown"}"#.to_string(),
    ));
    assert!(unknown_status.accepted);
    assert!(!unknown_status.unregistered_key);

    // Explicit 404 JSON UNREGISTERED_KEY
    let err_404 = classify_poc_response(&Err(ApiError::HttpStatus(
        404,
        r#"{"detail":"UNREGISTERED_KEY"}"#.to_string(),
    )));
    assert!(!err_404.accepted);
    assert!(err_404.unregistered_key);

    // Explicit 403 with UNREGISTERED_KEY body -> unregistered
    let err_403_unreg = classify_poc_response(&Err(ApiError::HttpStatus(
        403,
        r#"{"code":"UNREGISTERED_KEY","detail":"miner key is not registered"}"#.to_string(),
    )));
    assert!(!err_403_unreg.accepted);
    assert!(err_403_unreg.unregistered_key);

    // HTTP 403 stale device token (NOT unregistered key) MUST NOT falsely flag unregistered_key
    // so device-token recovery in commands/device.rs stays intact.
    let err_403_stale_token = classify_poc_response(&Err(ApiError::HttpStatus(
        403,
        r#"{"detail":"Token is not authorized to write this miner_key"}"#.to_string(),
    )));
    assert!(!err_403_stale_token.accepted);
    assert!(
        !err_403_stale_token.unregistered_key,
        "stale token 403 must not be misclassified as UNREGISTERED_KEY"
    );

    // HTML WAF/CDN 403 and 404 pages MUST NOT falsely flag unregistered_key
    let html_waf = "<!DOCTYPE html><html><head><title>403 Forbidden</title></head><body>Blocked by CDN</body></html>";
    let err_403_html = classify_poc_response(&Err(ApiError::HttpStatus(403, html_waf.to_string())));
    assert!(!err_403_html.accepted);
    assert!(!err_403_html.unregistered_key);

    let err_404_html = classify_poc_response(&Err(ApiError::HttpStatus(404, html_waf.to_string())));
    assert!(!err_404_html.accepted);
    assert!(!err_404_html.unregistered_key);

    // 503 transient failure
    let err_503 = classify_poc_response(&Err(ApiError::HttpStatus(
        503,
        "Service Unavailable".to_string(),
    )));
    assert!(!err_503.accepted);
    assert!(!err_503.unregistered_key);
}

#[test]
fn r39_record_poc_slot_never_appends_when_backend_rejects_or_unregistered() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cache = PocCache::new(dir.path());
    let today = PocCache::utc_today();

    let rejected = classify_poc_response(&Err(ApiError::HttpStatus(
        404,
        "UNREGISTERED_KEY".to_string(),
    )));
    assert!(!record_poc_slot_if_accepted(&cache, &sample_slot(10), &rejected).unwrap());
    assert!(
        cache.load(&today).unwrap().is_empty(),
        "rejected/unregistered PoC MUST NOT increment local 1..144 slot cache"
    );

    let accepted = classify_poc_response(&Ok(r#"{"status":"ok"}"#.to_string()));
    assert!(record_poc_slot_if_accepted(&cache, &sample_slot(11), &accepted).unwrap());
    let loaded = cache.load(&today).unwrap();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].slot_number, 11);
}

#[test]
fn r39_debug_bundle_sysinfo_surfaces_unregistered_key_warning_without_leaking_pii() {
    let reporting = ReportingStatus {
        registered: true,
        unregistered_key: true,
        unregistered_key_reason: Some("HTTP 404: UNREGISTERED_KEY".to_string()),
        key_auto_generated_unregistered: true,
        consecutive_poc_failures: 3,
        ..Default::default()
    };
    let sysinfo =
        crate::commands::debug::collect_scrubbed_sysinfo_with_reporting(Some(&reporting), 2);
    assert!(sysinfo.contains("unregistered_key: true"));
    assert!(sysinfo.contains("UNREGISTERED KEY"));
    assert!(sysinfo.contains("linked_legacy_keys_count: 2"));
}
