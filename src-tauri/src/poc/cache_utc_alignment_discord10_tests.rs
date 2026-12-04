//! Discord Bug #10 (minerman): UTC alignment between `poc::reporter`,
//! `poc::cache`, and `commands::rewards::get_poc_slots` so all 24 hourly
//! columns (`00h..23h UTC`, including columns 0–3!) land in the same UTC day
//! file with zero timezone-offset gaps or cross-day slot mixing.

use chrono::{TimeZone, Utc};

use crate::api::types::ApiPocSlot;
use crate::commands::rewards::load_poc_slots_for_date;
use crate::poc::cache::PocCache;
use crate::poc::reporter::{slot_number_for, utc_date_key};

#[test]
fn poc_cache_and_rewards_command_use_utc_not_local_calendar_day() {
    let cache_src = include_str!("cache.rs");
    let rewards_src = include_str!("../commands/rewards.rs");
    assert!(
        !cache_src.contains("Local::now()"),
        "poc/cache.rs must bucket daily JSONL files in UTC to match reporter.rs Utc::now()"
    );
    assert!(
        !rewards_src.contains("Local::now()"),
        "commands/rewards.rs get_poc_slots must query daily JSONL files in UTC to match reporter.rs Utc::now()"
    );
}

#[test]
fn all_24_utc_hours_including_first_4_columns_align_in_one_utc_day_file() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let cache = PocCache::new(tmp.path());

    // Simulate a miner running continuously across the entire UTC day 2026-10-29.
    // In US Eastern Daylight Time (UTC-4, minerman's timezone on 2026-10-29),
    // UTC 00:00..03:59 (slots 0..23, columns 0..3) occurred on local 2026-10-28
    // 20:00..23:59, which previously split those 4 columns into the prior local
    // day file and left columns 0..3 permanently blank all day!
    for hour in 0..24u32 {
        for ten_min in 0..6u32 {
            let minute = ten_min * 10 + 5;
            let ts = Utc
                .with_ymd_and_hms(2026, 10, 29, hour, minute, 0)
                .single()
                .expect("valid utc timestamp");
            let slot_num = slot_number_for(ts);
            assert_eq!(slot_num, hour * 6 + ten_min);
            assert_eq!(utc_date_key(ts), "2026-10-29");

            let slot = ApiPocSlot {
                slot_number: slot_num,
                data: true,
                online: true,
                mac_match: true,
                pol: true,
                poi: true,
                poa: true,
                tools_active: vec!["aem".to_string(), "fryvpn".to_string()],
                tools_count: 2,
                multiplier: 1.0,
            };
            cache.append_at(ts, &slot).expect("append slot");
        }
    }

    // Loading 2026-10-29 returns all 144 slots — including the first 4 hours (0..24)!
    let loaded = load_poc_slots_for_date(&cache, Some("2026-10-29".to_string()))
        .expect("load UTC day slots");
    assert_eq!(loaded.len(), 144);
    for (idx, slot) in loaded.iter().enumerate() {
        assert_eq!(slot.slot_index as usize, idx);
        assert!(
            slot.online && slot.data,
            "slot {idx} (hour {:02}h UTC) must be populated — first 4 columns must never go blank",
            idx / 6
        );
    }

    // Prior day file must NOT have received slots 0..23.
    let prior =
        load_poc_slots_for_date(&cache, Some("2026-10-28".to_string())).expect("load prior day");
    assert!(
        prior.iter().all(|s| !s.online && !s.data),
        "no 2026-10-29 UTC slots may leak into 2026-10-28"
    );
}
