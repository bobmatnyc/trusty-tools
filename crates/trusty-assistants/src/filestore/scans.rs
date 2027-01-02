//! The record's per-scan rows, its `meta` marks, and the log bound.
//!
//! Why: a scan that could not read part of the store must be visible as
//! incomplete, or a reader cannot tell "nothing changed" from "not looked".
//! What: one `scans` row per committed scan (status `complete` or
//! `incomplete`, and the seen, blind, error and hashed counts);
//! [`Record::incomplete_scans`] feeds `ta files log`. `meta` holds the
//! baseline mark and the count of scans since the last full rehash.
//! [`Tx::prune`] bounds `changes` and `scans` alike.
//! Test: `super::tests::an_incomplete_scan_is_logged_and_records_no_delete`,
//! `super::tests::pruning_drops_rows_past_the_age_or_count_bound`.

use rusqlite::params;

use super::record::{Record, Tx, sql_error, to_i64};
use super::{FileStoreError, PruneBounds};

/// The `meta` key set once the first scan wrote its baseline.
const BASELINE_KEY: &str = "baselined_at";

/// The `meta` key counting scans since the last full rehash.
const SINCE_FULL_KEY: &str = "scans_since_full_rehash";

/// One `scans` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanRow {
    pub scan_id: String,
    /// Unix milliseconds, UTC.
    pub at_ms: i64,
    /// Every directory and path was read.
    pub complete: bool,
    /// Paths seen (tracked or not yet tracked).
    pub seen: u64,
    /// Directories not read.
    pub blind: u64,
    /// Issues of any kind.
    pub errors: u64,
    pub hashed: u64,
    pub full_rehash: bool,
}

impl Tx<'_> {
    fn meta(&self, key: &str) -> Result<Option<String>, FileStoreError> {
        let mut stmt = self
            .tx
            .prepare("SELECT value FROM meta WHERE key = ?1")
            .map_err(self.fail())?;
        let mut rows = stmt.query([key]).map_err(self.fail())?;
        match rows.next().map_err(self.fail())? {
            Some(row) => Ok(Some(row.get(0).map_err(self.fail())?)),
            None => Ok(None),
        }
    }

    fn set_meta(&self, key: &str, value: &str) -> Result<(), FileStoreError> {
        self.tx
            .execute(
                "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)",
                params![key, value],
            )
            .map_err(self.fail())?;
        Ok(())
    }

    /// Whether a first scan already wrote its baseline.
    pub(crate) fn baselined(&self) -> Result<bool, FileStoreError> {
        Ok(self.meta(BASELINE_KEY)?.is_some())
    }

    /// Mark the baseline as written.
    pub(crate) fn set_baselined(&self, at_ms: i64) -> Result<(), FileStoreError> {
        self.set_meta(BASELINE_KEY, &at_ms.to_string())
    }

    /// Scans committed since the last full rehash (0 when never counted).
    pub(crate) fn scans_since_full(&self) -> Result<u32, FileStoreError> {
        Ok(self
            .meta(SINCE_FULL_KEY)?
            .and_then(|v| v.parse().ok())
            .unwrap_or(0))
    }

    /// Set the count of scans since the last full rehash.
    pub(crate) fn set_scans_since_full(&self, n: u32) -> Result<(), FileStoreError> {
        self.set_meta(SINCE_FULL_KEY, &n.to_string())
    }

    /// Append one `scans` row.
    pub(crate) fn add_scan(&self, row: &ScanRow) -> Result<(), FileStoreError> {
        let status = if row.complete {
            "complete"
        } else {
            "incomplete"
        };
        self.tx
            .execute(
                "INSERT INTO scans (scan_id, at, status, seen, blind, errors, hashed, \
                 full_rehash) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    row.scan_id,
                    row.at_ms,
                    status,
                    to_i64(row.seen),
                    to_i64(row.blind),
                    to_i64(row.errors),
                    to_i64(row.hashed),
                    row.full_rehash
                ],
            )
            .map_err(self.fail())?;
        Ok(())
    }

    /// Drop `changes` and `scans` rows older than the age bound, then all but
    /// the newest `max_rows` of each; the number of `changes` rows dropped.
    /// Test: `super::tests::pruning_drops_rows_past_the_age_or_count_bound`.
    pub(crate) fn prune(&self, now_ms: i64, bounds: PruneBounds) -> Result<usize, FileStoreError> {
        let age_ms = i64::try_from(bounds.max_age.as_millis()).unwrap_or(i64::MAX);
        let cutoff = now_ms.saturating_sub(age_ms);
        let keep = to_i64(bounds.max_rows);
        let mut dropped = 0;
        for table in ["changes", "scans"] {
            let by_age = self
                .tx
                .execute(&format!("DELETE FROM {table} WHERE at < ?1"), [cutoff])
                .map_err(self.fail())?;
            let by_count = self
                .tx
                .execute(
                    &format!(
                        "DELETE FROM {table} WHERE seq <= \
                         (SELECT seq FROM {table} ORDER BY seq DESC LIMIT 1 OFFSET ?1)"
                    ),
                    [keep],
                )
                .map_err(self.fail())?;
            if table == "changes" {
                dropped = by_age + by_count;
            }
        }
        Ok(dropped)
    }
}

impl Record {
    /// The newest `limit` incomplete scans, newest first.
    /// Test: `super::tests::an_incomplete_scan_is_logged_and_records_no_delete`.
    pub fn incomplete_scans(&self, limit: usize) -> Result<Vec<ScanRow>, FileStoreError> {
        let fail = |e| sql_error(self.path(), e);
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut stmt = self
            .connection()
            .prepare(
                "SELECT scan_id, at, seen, blind, errors, hashed, full_rehash FROM scans \
                 WHERE status = 'incomplete' ORDER BY seq DESC LIMIT ?1",
            )
            .map_err(fail)?;
        let rows = stmt
            .query_map([limit], |r| {
                let count = |i: usize| r.get::<_, i64>(i).map(|n| u64::try_from(n).unwrap_or(0));
                Ok(ScanRow {
                    scan_id: r.get(0)?,
                    at_ms: r.get(1)?,
                    complete: false,
                    seen: count(2)?,
                    blind: count(3)?,
                    errors: count(4)?,
                    hashed: count(5)?,
                    full_rehash: r.get(6)?,
                })
            })
            .map_err(fail)?;
        rows.collect::<Result<_, _>>().map_err(fail)
    }
}
