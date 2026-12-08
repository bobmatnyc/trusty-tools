//! Recording one usage reading: `usage.py`'s `record_reading`,
//! `carried_over_from_previous_account`, `same_windows_as_other_account` and
//! `sample_cache`.
//!
//! Why: right after a `/login` a reading can still show the old account's
//! meter. Recorded under the new account it makes a false ledger row, so
//! since Architect 45a62e8470 every write refuses a first reading taken
//! within [`ACCOUNT_CHANGE_WINDOW`] of another account's row that repeats its
//! weekly percent and reset (#12030 P3c0).
//! What: [`record_outcome`] applies the refusal, then the write rule (an
//! unchanged reading is not re-recorded within [`WRITE_EVERY`] unless
//! forced), and says which happened as an [`Outcome`]. [`record_reading`] is
//! the unforced form the poller calls. [`sample_cache`] records the
//! statusline cache and, as the prototype does on that path, prints
//! [`refusal_text`] to stderr for a refused reading.
//! Test: `record_matches_python_goldens`, `poll_step_matches_python_goldens`
//! (`tests/parity_usage.rs`), `test_misattributed_reading_after_account_change_is_refused`,
//! `test_genuine_new_account_reading_is_accepted` (`tests/usage_ported.rs`).

use std::path::Path;

use serde_json::Value;

use super::UsagePaths;
use super::ledger::{
    CACHE_MAX_AGE, CacheData, LedgerRecord, Reading, WRITE_EVERY, append_ledger, detect_account,
    latest, pct_of, py_eq, read_cache, read_ledger, truthy,
};
use super::utc::UtcTime;
use crate::error::UsageError;

/// A first reading this many seconds after another account's row may be
/// that account's meter.
pub const ACCOUNT_CHANGE_WINDOW: f64 = 30.0 * 60.0;
/// ...and is refused when its weekly percent is within this many points.
pub const CARRYOVER_PCT: f64 = 1.0;
/// ...and its weekly reset within this many seconds.
pub const CARRYOVER_RESET: f64 = 10.0 * 60.0;

/// What [`record_outcome`] did.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// The reading was appended to the ledger.
    Written(LedgerRecord),
    /// The reading repeats the account's last one within [`WRITE_EVERY`];
    /// nothing was written.
    Unchanged,
    /// The reading repeats this other account's newest row right after an
    /// account change; nothing was written.
    Refused(Reading),
}

fn as_value(t: &Option<String>) -> Value {
    t.clone().map_or(Value::Null, Value::String)
}

/// `carried_over_from_previous_account(rows, account, when, data)`: the
/// newest row when it belongs to another account, is under
/// [`ACCOUNT_CHANGE_WINDOW`] older than `when` (or newer), and its weekly
/// percent and reset are within [`CARRYOVER_PCT`] and [`CARRYOVER_RESET`] of
/// `data`'s. A null percent or an empty reset on either side is no match.
///
/// # Errors
/// The newest row's `ts`, or either weekly percent or reset, of the wrong
/// form (the prototype raises there too).
pub fn carried_over_from_previous_account<'a>(
    rows: &'a [Reading],
    account: &str,
    when: UtcTime,
    data: &CacheData,
) -> Result<Option<&'a Reading>, UsageError> {
    let Some(prev) = rows.last().filter(|r| r.account != account) else {
        return Ok(None);
    };
    if when.seconds_since(prev.time()?) >= ACCOUNT_CHANGE_WINDOW {
        return Ok(None);
    }
    let Some(data_reset) = data.resetwk.as_deref().filter(|r| !r.is_empty()) else {
        return Ok(None);
    };
    if !prev.has("pctwk") || data.pctwk.is_null() || !truthy(prev.get("resetwk")) {
        return Ok(None);
    }
    let (Some(old_pct), Some(new_pct)) = (prev.pct("pctwk")?, pct_of("pctwk", &data.pctwk)?) else {
        return Ok(None);
    };
    if (old_pct.get() - new_pct.get()).abs() > CARRYOVER_PCT {
        return Ok(None);
    }
    // #12030: parse the old reset only after the percent matches, as usage.py does.
    let Some(old_reset) = prev.reset("resetwk")? else {
        return Ok(None);
    };
    let new_reset = UtcTime::parse_iso(data_reset)?;
    if old_reset.seconds_since(new_reset).abs() > CARRYOVER_RESET {
        return Ok(None);
    }
    Ok(Some(prev))
}

/// The stderr line the prototype prints when it refuses `data` for
/// `account` because it repeats `prev`.
pub fn refusal_text(source: &str, account: &str, data: &CacheData, prev: &Reading) -> String {
    let pct = match pct_of("pctwk", &data.pctwk) {
        Ok(Some(p)) => p.py_str(),
        _ => data.pctwk.to_string(),
    };
    format!(
        "usage: refused {source} reading for {account}: weekly {pct}% resets {} matches {}'s \
         last reading ({}) taken {} min or less after the account change; likely the old \
         account's meter",
        data.resetwk.as_deref().unwrap_or("None"),
        prev.account,
        prev.ts,
        // 30: the window is whole minutes.
        (ACCOUNT_CHANGE_WINDOW / 60.0) as i64,
    )
}

/// `record_reading(account, source, when, data, rows, force=force)`: refuses
/// a carried-over reading, skips one that repeats the account's last within
/// [`WRITE_EVERY`] (unless `force`), else appends it. The refusal applies
/// even when forced.
///
/// # Errors
/// As [`carried_over_from_previous_account`]; a stored `ts` that does not
/// parse; the append failing.
pub fn record_outcome(
    ledger: &Path,
    account: &str,
    source: &str,
    when: UtcTime,
    data: &CacheData,
    rows: &[Reading],
    force: bool,
) -> Result<Outcome, UsageError> {
    // #12030 (45a62e8470): refuse the old account's meter after a /login.
    if let Some(prev) = carried_over_from_previous_account(rows, account, when, data)? {
        return Ok(Outcome::Refused(prev.clone()));
    }
    if let (false, Some(prev)) = (force, latest(rows, account)) {
        let same = [
            ("pct5h", data.pct5h.clone()),
            ("pctwk", data.pctwk.clone()),
            ("reset5h", as_value(&data.reset5h)),
            ("resetwk", as_value(&data.resetwk)),
        ]
        .iter()
        .all(|(k, new)| py_eq(prev.get(k), new));
        if same && when.seconds_since(prev.time()?) < WRITE_EVERY {
            return Ok(Outcome::Unchanged);
        }
    }
    let rec = LedgerRecord {
        ts: when.iso(),
        account: account.to_owned(),
        pct5h: data.pct5h.clone(),
        reset5h: data.reset5h.clone(),
        pctwk: data.pctwk.clone(),
        resetwk: data.resetwk.clone(),
        weekly_models: data.weekly_models.clone(),
        source: source.to_owned(),
    };
    append_ledger(ledger, &rec)?;
    Ok(Outcome::Written(rec))
}

/// [`record_outcome`] unforced: the written record, or `None` when the
/// reading was refused or unchanged.
///
/// # Errors
/// As [`record_outcome`].
pub fn record_reading(
    ledger: &Path,
    account: &str,
    source: &str,
    when: UtcTime,
    data: &CacheData,
    rows: &[Reading],
) -> Result<Option<LedgerRecord>, UsageError> {
    Ok(
        match record_outcome(ledger, account, source, when, data, rows, false)? {
            Outcome::Written(rec) => Some(rec),
            Outcome::Unchanged | Outcome::Refused(_) => None,
        },
    )
}

/// `sample_cache`: one no-typing sample from the statusline cache, recorded
/// when the cache is fresh, written under the logged-in account, and not a
/// carry-over of another account's windows right after a `/login`. `rows`
/// is the ledger already read, else it is read here. A refused reading
/// prints [`refusal_text`] to stderr, as the prototype's poller does.
///
/// # Errors
/// As [`read_cache`], [`read_ledger`] and [`record_outcome`].
pub fn sample_cache(
    paths: &UsagePaths,
    now: UtcTime,
    rows: Option<&[Reading]>,
) -> Result<Option<LedgerRecord>, UsageError> {
    let (rec, refused) = sample_outcome(paths, now, rows)?;
    if let Some(line) = refused {
        eprintln!("{line}");
    }
    Ok(rec)
}

/// [`sample_cache`] with the refusal line returned, not printed: the
/// record, and the [`refusal_text`] of a refused reading (#12030 P3c3: the
/// CLI's `sample` prints it into its own stderr).
///
/// # Errors
/// As [`sample_cache`].
pub(crate) fn sample_outcome(
    paths: &UsagePaths,
    now: UtcTime,
    rows: Option<&[Reading]>,
) -> Result<(Option<LedgerRecord>, Option<String>), UsageError> {
    let account = detect_account(&paths.claude_json);
    let got = read_cache(now, &paths.cache, CACHE_MAX_AGE)?;
    let (Some(account), Some(got)) = (account, got) else {
        return Ok((None, None));
    };
    if got.account.as_deref() != Some(account.as_str()) {
        return Ok((None, None));
    }
    let read;
    let rows = match rows {
        Some(r) => r,
        None => {
            read = read_ledger(&paths.ledger)?;
            &read
        }
    };
    if same_windows_as_other_account(rows, &account, &got.data) {
        return Ok((None, None));
    }
    let source = "statusline-cache";
    Ok(
        match record_outcome(&paths.ledger, &account, source, now, &got.data, rows, false)? {
            Outcome::Written(rec) => (Some(rec), None),
            Outcome::Unchanged => (None, None),
            Outcome::Refused(prev) => {
                (None, Some(refusal_text(source, &account, &got.data, &prev)))
            }
        },
    )
}

/// True when the newest reading of a different account has the same reset
/// times: right after a `/login` the cache can still carry the old figures.
fn same_windows_as_other_account(rows: &[Reading], account: &str, data: &CacheData) -> bool {
    let Some(other) = rows.iter().rev().find(|r| r.account != account) else {
        return false;
    };
    data.resetwk.is_some()
        && py_eq(other.get("reset5h"), &as_value(&data.reset5h))
        && py_eq(other.get("resetwk"), &as_value(&data.resetwk))
}
