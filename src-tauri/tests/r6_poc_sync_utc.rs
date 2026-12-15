//! R6 RED->GREEN integration tests:
//! - Rejected PoC PUT (4xx/5xx AND 2xx with ok:false / accepted:false / status:rejected)
//!   MUST NEVER append to the confirmed local PoC slot cache.
//! - Genuine 2xx server ack DOES append to the local UTC slot cache.
//! - UTC midnight-boundary pinning: a slot built at 23:59:58Z stays in its own
//!   UTC day file even if recorded after retry sleep.
//! - Backlog retry resubmit: only accepted 2xx backlog slots append to cache.
//! - UTC date alignment across `poc/cache.rs` & `commands/rewards.rs` (zero `Local::now()`).

use std::collections::HashMap;

use chrono::{TimeZone, Utc};
use fem_core::api::client::ApiError;
use fem_core::api::types::ApiPocSlot;
use fem_core::integrations::IntegrationRegistry;
use fem_core::poc::cache::PocCache;
use fem_core::poc::reporter::{
    build_poc_doc_at, classify_poc_response, record_backlog_slot_if_accepted,
    record_poc_slot_if_accepted, record_poc_slot_if_accepted_at, utc_date_key,
};

fn sample_slot(slot_number: u32) -> ApiPocSlot {
    ApiPocSlot {
        slot_number,
        data: true,
        online: true,
        mac_match: true,
        pol: true,
        poi: true,
        poa: true,
        tools_active: vec!["fryvpn".to_string()],
        tools_count: 1,
        multiplier: 1.0,
    }
}

#[test]
fn r6_rejected_poc_put_never_appends_to_local_slot_cache() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cache = PocCache::new(dir.path());
    let today = PocCache::utc_today();

    // 1. HTTP 500/503/401/403/404 errors must never append.
    for err in [
        ApiError::HttpStatus(500, "internal error".to_string()),
        ApiError::HttpStatus(503, "service unavailable".to_string()),
        ApiError::HttpStatus(401, r#"{"detail":"unauthorized"}"#.to_string()),
        ApiError::HttpStatus(403, r#"{"detail":"forbidden"}"#.to_string()),
        ApiError::HttpStatus(404, r#"{"detail":"UNREGISTERED_KEY"}"#.to_string()),
    ] {
        let verdict = classify_poc_response(&Err(err));
        assert!(!verdict.accepted, "HTTP error must not be accepted");
        assert!(
            !record_poc_slot_if_accepted(&cache, &sample_slot(12), &verdict).unwrap(),
            "HTTP error must never append to local slot cache"
        );
    }

    // 2. HTTP 2xx with explicit rejection body (ok:false / accepted:false / status:rejected
    //    / bare error / HTML WAF page) MUST NOT be treated as accepted or appended!
    for rejected_body in [
        r#"{"ok":false,"error":"rate_limited"}"#,
        r#"{"accepted":false,"reason":"stale_slot"}"#,
        r#"{"success":false,"message":"payload invalid"}"#,
        r#"{"status":"rejected","detail":"clock skew"}"#,
        r#"{"status":"error","detail":"db write failed"}"#,
        r#"{"error":"rate_limited"}"#,
        "<!DOCTYPE html><html><body>Cloudflare Challenge</body></html>",
        r#"{"ok":true,"registered":false,"registration_status":"UNREGISTERED_KEY"}"#,
    ] {
        let verdict = classify_poc_response(&Ok(rejected_body.to_string()));
        assert!(
            !verdict.accepted,
            "2xx rejection body {rejected_body} must NOT be accepted"
        );
        assert!(
            verdict.rejection_reason.is_some(),
            "2xx rejection body {rejected_body} must populate rejection_reason for status reporting"
        );
        assert!(
            !record_poc_slot_if_accepted(&cache, &sample_slot(13), &verdict).unwrap(),
            "2xx rejection body {rejected_body} must NOT append to local slot cache"
        );
    }

    // C1: PocCache rejects path-traversal and malformed date keys directly.
    for bad_date in [
        "/etc/passwd",
        "../../../etc/hosts",
        "2026-13-99",
        "2026-12-15/../../x",
    ] {
        assert!(
            cache.load(bad_date).is_err(),
            "PocCache::load({bad_date:?}) must reject traversal/malformed date"
        );
        assert!(
            cache.append_for_date(bad_date, &sample_slot(1)).is_err(),
            "PocCache::append_for_date({bad_date:?}) must reject traversal/malformed date"
        );
    }

    assert!(
        cache.load(&today).unwrap().is_empty(),
        "no rejected PoC submission may ever appear in confirmed local slot cache"
    );

    // 3. Genuine 2xx server ack DOES append.
    let ok_verdict = classify_poc_response(&Ok(
        r#"{"ok":true,"registered":true,"registration_status":"REGISTERED"}"#.to_string(),
    ));
    assert!(ok_verdict.accepted);
    assert!(record_poc_slot_if_accepted(&cache, &sample_slot(14), &ok_verdict).unwrap());
    let loaded = cache.load(&today).unwrap();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].slot_number, 14);
}

#[test]
fn r6_utc_midnight_boundary_pins_slot_to_build_utc_day() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cache = PocCache::new(dir.path());
    let reg = IntegrationRegistry::new();
    let health = HashMap::new();

    // Tick started at 2026-12-15 23:59:58 UTC (slot 143).
    let tick_at = Utc
        .with_ymd_and_hms(2026, 12, 15, 23, 59, 58)
        .single()
        .expect("valid timestamp");
    let doc = build_poc_doc_at("FEM-R6-TEST", &reg, &health, tick_at);
    assert_eq!(doc.slots[0].slot_number, 143);
    assert_eq!(utc_date_key(tick_at), "2026-12-15");

    let verdict = classify_poc_response(&Ok(r#"{"ok":true,"registered":true}"#.to_string()));
    assert!(record_poc_slot_if_accepted_at(&cache, tick_at, &doc.slots[0], &verdict).unwrap());

    let day1 = cache.load("2026-12-15").unwrap();
    let day2 = cache.load("2026-12-16").unwrap();
    assert_eq!(day1.len(), 1);
    assert_eq!(day1[0].slot_number, 143);
    assert!(
        day2.is_empty(),
        "slot 143 must never spill into next UTC day"
    );
}

#[test]
fn r6_backlog_resubmit_records_only_on_accepted_2xx() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cache = PocCache::new(dir.path());
    let slot = sample_slot(42);

    let rej = record_backlog_slot_if_accepted(
        &cache,
        "2026-12-15",
        &slot,
        &Ok(r#"{"ok":false,"error":"rejected"}"#.to_string()),
    )
    .unwrap();
    assert!(!rej.accepted);
    assert!(cache.load("2026-12-15").unwrap().is_empty());

    let ok = record_backlog_slot_if_accepted(
        &cache,
        "2026-12-15",
        &slot,
        &Ok(r#"{"ok":true,"registered":true}"#.to_string()),
    )
    .unwrap();
    assert!(ok.accepted);
    let loaded = cache.load("2026-12-15").unwrap();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].slot_number, 42);
}

#[test]
fn r6_utc_date_consistency_in_cache_and_rewards() {
    let cache_src = include_str!("../src/poc/cache.rs");
    let rewards_src = include_str!("../src/commands/rewards.rs");
    assert!(!cache_src.contains("Local::now()"));
    assert!(!rewards_src.contains("Local::now()"));
}
