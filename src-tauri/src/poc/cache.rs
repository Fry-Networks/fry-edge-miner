use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use anyhow::Result;
use chrono::{DateTime, Utc};

use crate::api::types::ApiPocSlot;

/// On-disk JSONL cache for submitted PoC slots.
///
/// One file per UTC calendar day under `<app_data_dir>/poc_slots/<YYYY-MM-DD>.jsonl`.
/// Using UTC matches `poc::reporter::current_slot_number()` (`Utc::now()`), so
/// slots `0..143` align 1:1 with `00:00–23:59 UTC` without missing leading
/// columns or cross-day slot mixing in negative-offset timezones (Discord Bug #10).
/// Each 10-minute tick appends one line. Reads deduplicate by slot number so the
/// latest value for a slot wins and callers always get a stable 0..143 sequence.
pub struct PocCache {
    root: PathBuf,
}

/// Day-files older than this are deleted — without a sweep the cache grows
/// forever (one file per day, ~1440 lines each).
const RETENTION_DAYS: i64 = 30;

impl PocCache {
    pub fn new(root: impl AsRef<Path>) -> Self {
        Self {
            root: root.as_ref().to_path_buf().join("poc_slots"),
        }
    }

    /// Today's UTC date key (`YYYY-MM-DD`), matching `reporter::current_slot_number()`.
    pub fn utc_today() -> String {
        crate::poc::reporter::utc_date_key(Utc::now())
    }

    /// Strictly validate a UTC calendar date key (`YYYY-MM-DD`) so user-supplied
    /// query parameters can never traverse outside `<app_data_dir>/poc_slots/`.
    pub fn is_valid_utc_date_key(date: &str) -> bool {
        date.len() == 10
            && chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d")
                .map(|d| d.format("%Y-%m-%d").to_string() == date)
                .unwrap_or(false)
    }

    /// Append a submitted slot to today's UTC JSONL file.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn append(&self, slot: &ApiPocSlot) -> Result<()> {
        self.append_at(Utc::now(), slot)
    }

    /// Append a submitted slot keyed to the UTC calendar day of `at`.
    pub fn append_at(&self, at: DateTime<Utc>, slot: &ApiPocSlot) -> Result<()> {
        let date = crate::poc::reporter::utc_date_key(at);
        self.append_for_date_with_prune(&date, slot, Some(at))
    }

    /// Append a confirmed PoC slot keyed to an explicit UTC date (`YYYY-MM-DD`),
    /// e.g. when draining an earlier-tick retry backlog entry.
    pub fn append_for_date(&self, date: &str, slot: &ApiPocSlot) -> Result<()> {
        if !Self::is_valid_utc_date_key(date) {
            anyhow::bail!("invalid UTC date key: must be YYYY-MM-DD");
        }
        self.append_for_date_with_prune(date, slot, None)
    }

    fn append_for_date_with_prune(
        &self,
        date: &str,
        slot: &ApiPocSlot,
        prune_at: Option<DateTime<Utc>>,
    ) -> Result<()> {
        let path = self.root.join(format!("{}.jsonl", date));
        fs::create_dir_all(&self.root)?;
        let first_write_of_day = !path.exists();

        let mut file = OpenOptions::new().create(true).append(true).open(&path)?;

        let line = serde_json::to_string(slot)?;
        writeln!(file, "{}", line)?;

        if first_write_of_day {
            if let Some(at) = prune_at {
                self.prune_old_files_at(at);
            }
        }
        Ok(())
    }

    /// Best-effort deletion of day-files past retention (UTC). Runs once per
    /// UTC day, on the first append to a fresh day file.
    fn prune_old_files_at(&self, now: DateTime<Utc>) {
        let cutoff = now.date_naive() - chrono::Duration::days(RETENTION_DAYS);
        if let Ok(entries) = fs::read_dir(&self.root) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if let Some(stem) = name.strip_suffix(".jsonl") {
                    if let Ok(d) = chrono::NaiveDate::parse_from_str(stem, "%Y-%m-%d") {
                        if d < cutoff {
                            let _ = fs::remove_file(entry.path());
                        }
                    }
                }
            }
        }
    }

    /// Load all unique slots for a given date (`YYYY-MM-DD`).
    pub fn load(&self, date: &str) -> Result<Vec<ApiPocSlot>> {
        if !Self::is_valid_utc_date_key(date) {
            anyhow::bail!("invalid UTC date key: must be YYYY-MM-DD");
        }
        let path = self.root.join(format!("{}.jsonl", date));
        if !path.exists() {
            return Ok(vec![]);
        }

        let file = fs::File::open(&path)?;
        let reader = BufReader::new(file);
        let mut by_slot: HashMap<u32, ApiPocSlot> = HashMap::new();

        for line in reader.lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let slot: ApiPocSlot = serde_json::from_str(&line)?;
            by_slot.insert(slot.slot_number, slot);
        }

        let mut slots: Vec<ApiPocSlot> = by_slot.into_values().collect();
        slots.sort_by_key(|s| s.slot_number);
        Ok(slots)
    }
}

#[cfg(test)]
#[path = "cache_utc_alignment_discord10_tests.rs"]
mod cache_utc_alignment_discord10_tests;
