//! The savings trend aggregate the console and terminal views read (#11038).
//!
//! Why: a view that refreshes must not parse the savings ledger each time, and
//! its totals must equal `tm savings status` for the same days.
//! What: [`SavingsTrendCache`] lives in the daemon's memory. A refresh reads
//! the bytes appended to `usage/savings.jsonl` and to the two newest
//! opportunity day files since the last one (see
//! [`FoldedFile`](crate::core::folded_file::FoldedFile)), and [`SavingsTrend`]
//! is the answer. It shares `LedgerRow` with the CLI, so both read a row the
//! same way. Tokens and rows only, no price. No path, command or error text
//! from a file goes into the answer.
//! Test: `savings_trend_tests.rs`, `tests/tm_savings_trend_11038.rs`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::core::folded_file::{FoldedFile, LineFold, Refresh};
use crate::core::savings::{SURFACE_TM, TECHNIQUE_COMPRESS, savings_log_in};
use crate::core::savings_opportunity::opportunity_dir_in;
use crate::core::savings_status::{LedgerRow, window};
use crate::core::savings_status_window::{RewriteEvidence, RewriteState};

/// Longest trend, in days, and the default. The opportunity ledger keeps 14.
pub const TREND_DAYS: u32 = 14;

/// How many days back "compression is off" may rest on, as in `tm doctor`.
const REWRITE_DAYS: u32 = 2;

/// Group for a surface whose name is not a short plain word.
const SURFACE_OTHER: &str = "other";

/// Read the caller's `days` argument: absent is [`TREND_DAYS`], and anything
/// but a whole number from 1 to it is an error in words.
///
/// Test: `days_outside_1_to_14_are_refused`.
pub fn trend_days(arg: Option<&Value>) -> Result<u32, String> {
    let Some(arg) = arg.filter(|a| !a.is_null()) else {
        return Ok(TREND_DAYS);
    };
    arg.as_u64()
        .and_then(|days| u32::try_from(days).ok())
        .filter(|days| (1..=TREND_DAYS).contains(days))
        .ok_or_else(|| format!("`days` must be a whole number from 1 to {TREND_DAYS}"))
}

/// One surface's `compress` figures, for one day or for the window.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SurfaceFigures {
    /// `compress` rows.
    pub compress_rows: u64,
    /// Tokens that went through compression.
    pub tokens_compressed: u64,
    /// Tokens the known rows saved; `null` when there are rows and none says.
    pub tokens_saved: Option<u64>,
    /// Rows that do not say what they saved. Above 0, `tokens_saved` is a
    /// minimum.
    pub unknown_saved_rows: u64,
}

impl SurfaceFigures {
    /// No rows: a measured zero.
    const ZERO: Self = Self {
        compress_rows: 0,
        tokens_compressed: 0,
        tokens_saved: Some(0),
        unknown_saved_rows: 0,
    };

    /// The figures of several surfaces or days as one.
    ///
    /// Test: `the_text_shows_the_figures_of_tm_savings_status`,
    /// `unknown_savings_read_unknown_or_at_least`.
    pub fn sum<'a>(figures: impl IntoIterator<Item = &'a Self>) -> Self {
        figures.into_iter().fold(Self::ZERO, |mut sum, other| {
            sum.add(other);
            sum
        })
    }

    /// Add `other`'s rows. Unknown is `null` only while no row is known.
    fn add(&mut self, other: &Self) {
        self.compress_rows = self.compress_rows.saturating_add(other.compress_rows);
        self.tokens_compressed = self
            .tokens_compressed
            .saturating_add(other.tokens_compressed);
        self.unknown_saved_rows = self
            .unknown_saved_rows
            .saturating_add(other.unknown_saved_rows);
        let saved = self
            .tokens_saved
            .unwrap_or(0)
            .saturating_add(other.tokens_saved.unwrap_or(0));
        let all_unknown =
            self.unknown_saved_rows > 0 && self.unknown_saved_rows == self.compress_rows;
        self.tokens_saved = (!all_unknown).then_some(saved);
    }
}

/// One day of the trend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrendDay {
    /// UTC date, `YYYY-MM-DD`.
    pub day: String,
    /// Every surface of the window, so a day without rows shows zeros. Empty
    /// when the ledger could not be read.
    pub surfaces: BTreeMap<String, SurfaceFigures>,
    /// The day's opportunity rows were cut at the size cap. The figures here
    /// come from the savings ledger and are whole.
    pub opportunity_partial: bool,
}

/// The answer of the `savings_trend` tool.
///
/// #11038: `tm tui` reads the tool's JSON back into this type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavingsTrend {
    /// Oldest day first, one entry per day of the window.
    pub days: Vec<TrendDay>,
    /// The window's sums per surface; empty when the ledger could not be read.
    pub totals: BTreeMap<String, SurfaceFigures>,
    /// Whether the hook's Bash rewrite is on, and the day that shows it.
    pub rewrite: RewriteState,
    /// Set when the ledger exists and could not be read: there are no figures,
    /// which is not a zero.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read_errors: Vec<String>,
}

/// The savings ledger's `compress` rows per day and surface.
#[derive(Debug, Default, Clone)]
struct LedgerDays(BTreeMap<String, BTreeMap<String, SurfaceFigures>>);

impl LineFold for LedgerDays {
    fn line(&mut self, line: &str) {
        let Ok(row) = serde_json::from_str::<LedgerRow>(line) else {
            return;
        };
        let Some(day) = row.ts.get(..10) else { return };
        if row.technique != TECHNIQUE_COMPRESS || day.parse::<NaiveDate>().is_err() {
            return;
        }
        let saved = row.saved();
        self.0
            .entry(day.to_string())
            .or_default()
            .entry(surface_name(row.surface.as_deref()))
            .or_insert(SurfaceFigures::ZERO)
            .add(&SurfaceFigures {
                compress_rows: 1,
                tokens_compressed: row.tokens_before,
                tokens_saved: saved,
                unknown_saved_rows: u64::from(saved.is_none()),
            });
    }
}

/// The group of a row's `surface`: a missing one is tm, the only writer before
/// #11034, and a value that is not a short plain name is not repeated in the answer.
fn surface_name(surface: Option<&str>) -> String {
    let plain = |name: &str| {
        (1..=24).contains(&name.len())
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    };
    match surface {
        None => SURFACE_TM,
        Some(name) if plain(name) => name,
        Some(_) => SURFACE_OTHER,
    }
    .to_string()
}

#[derive(Debug, Default)]
struct Folded {
    ledger: FoldedFile<LedgerDays>,
    /// The newest [`REWRITE_DAYS`] opportunity day files.
    rewrite: BTreeMap<String, FoldedFile<RewriteEvidence>>,
}

/// The aggregate one daemon keeps, behind one lock.
///
/// Why in memory: the console's bridge process only forwards to the daemon, so
/// the daemon is the one long-lived reader. A restart costs one full read.
#[derive(Debug, Default)]
pub struct SavingsTrendCache(Mutex<Folded>);

impl SavingsTrendCache {
    /// The aggregate; one a panic may have left half-read starts again empty.
    fn folded(&self) -> MutexGuard<'_, Folded> {
        self.0.lock().unwrap_or_else(|poisoned: PoisonError<_>| {
            self.0.clear_poison();
            let mut folded = poisoned.into_inner();
            *folded = Folded::default();
            folded
        })
    }

    /// The trend over the `days` days ending `today`, and what was read for it.
    ///
    /// What: brings the aggregate up to date first. Blocks on file reads and
    /// on another caller's refresh.
    /// Test: `the_trend_equals_the_cli_totals_and_reads_only_new_rows`,
    /// `the_trend_equals_the_cli_after_a_repair`,
    /// `unknown_savings_are_null_with_a_count`,
    /// `rows_group_by_surface_and_a_row_without_one_is_tm`,
    /// `an_unreadable_ledger_is_not_a_zero`,
    /// `the_rewrite_state_and_the_partial_day_come_from_the_hook_rows`,
    /// `parallel_readers_get_the_same_figures`.
    pub fn trend(&self, root: &Path, days: u32, today: NaiveDate) -> (SavingsTrend, Refresh) {
        let mut folded = self.folded();
        let mut refresh = Refresh::default();
        let mut note = |read: Refresh| {
            refresh.bytes_read += read.bytes_read;
            refresh.rebuilt |= read.rebuilt;
        };

        let mut read_errors = Vec::new();
        match folded.ledger.refresh(&savings_log_in(root)) {
            Ok(read) => note(read),
            // The kind only: the full error may name a path.
            Err(e) => read_errors.push(format!("savings ledger: {}", e.kind())),
        }

        let opportunity = opportunity_dir_in(root);
        let evidence_days = window(today, REWRITE_DAYS);
        folded.rewrite.retain(|day, _| evidence_days.contains(day));
        let mut rewrite = RewriteState::Unknown;
        for day in evidence_days {
            let file = folded.rewrite.entry(day.clone()).or_default();
            // An unreadable day shows nothing, as in `rewrite_state`.
            if let Ok(read) = file.refresh(&opportunity.join(format!("{day}.jsonl"))) {
                note(read);
            }
            if rewrite == RewriteState::Unknown {
                rewrite = file.view().state(&day).unwrap_or(RewriteState::Unknown);
            }
        }

        let mut window_days = window(today, days);
        window_days.reverse();
        let ledger = &folded.ledger.view().0;
        let mut totals = BTreeMap::new();
        if read_errors.is_empty() {
            let mut surfaces = BTreeSet::from([SURFACE_TM.to_string()]);
            for day in &window_days {
                surfaces.extend(ledger.get(day).into_iter().flat_map(|d| d.keys().cloned()));
            }
            totals.extend(surfaces.into_iter().map(|s| (s, SurfaceFigures::ZERO)));
        }
        let days = window_days
            .into_iter()
            .map(|day| {
                let mut surfaces: BTreeMap<_, _> = totals
                    .keys()
                    .map(|s| (s.clone(), SurfaceFigures::ZERO))
                    .collect();
                for (surface, figures) in ledger.get(&day).into_iter().flatten() {
                    surfaces.insert(surface.clone(), *figures);
                    if let Some(total) = totals.get_mut(surface) {
                        total.add(figures);
                    }
                }
                TrendDay {
                    opportunity_partial: opportunity.join(format!("{day}.dropped")).exists(),
                    surfaces,
                    day,
                }
            })
            .collect();
        let trend = SavingsTrend {
            days,
            totals,
            rewrite,
            read_errors,
        };
        (trend, refresh)
    }

    /// [`Self::trend`] as the tool's JSON.
    pub fn answer(&self, root: &Path, days: u32, today: NaiveDate) -> Result<Value, String> {
        let (trend, refresh) = self.trend(root, days, today);
        tracing::debug!(
            bytes_read = refresh.bytes_read,
            rebuilt = refresh.rebuilt,
            "savings trend refreshed"
        );
        serde_json::to_value(trend).map_err(|_| "savings_trend: encode failed".to_string())
    }
}

#[cfg(test)]
#[path = "savings_trend_tests.rs"]
mod tests;
