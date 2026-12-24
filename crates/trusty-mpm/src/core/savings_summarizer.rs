//! Trusty Summarizer rows on the savings ledger and their signed net (#13629).
//!
//! Why: the owner asked what Trusty Summarizer saves, net of what it costs. A
//! summary can be smaller than the document (a gain), the same size (a
//! pass-through, `form = full`), or larger (a loss), and every summary first
//! costs a model build. Every other fold on the ledger is positive-only, so a
//! signed row there would be skipped or, worse, inflate a total.
//! What: two row kinds on the one ledger, technique
//! [`TECHNIQUE_SUMMARIZER`]: a read row ([`read_row`]) with
//! `tokens_saved = full_tokens - returned_tokens`, and a build row
//! ([`build_row`]) with negative tokens and cost. [`record_once`] is the one
//! writer and writes a read once per `read_id` and a build once per
//! `doc_version`. [`fold_summarizer`] is the only reader: gain, build cost,
//! loss and net, as a total and per day, for `tm savings status`.
//! Rows carry only numbers and opaque ids, never a path, title or text.
//! Test: `savings_summarizer_tests.rs`.

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::core::savings::{
    AppendOnce, SavingsRow, TECHNIQUE_SUMMARIZER, append_row, cost_unknown_phrase, now_ts,
};

/// The `form` of a read that returned the whole document unchanged.
pub const FORM_FULL: &str = "full";

/// The `form` of a read that returned the built summary.
pub const FORM_SUMMARY: &str = "summary";

/// The `form` of a read that returned an outline because a build failed.
pub const FORM_OUTLINE: &str = "outline";

/// The `form` of a read whose summary was not built yet; it returns an outline.
pub const FORM_NOT_READY: &str = "not_ready";

/// The `form` of a follow-up (`read --lines`, `find`): its own `read_id`,
/// `full_tokens = 0`, so its whole return counts against the net.
pub const FORM_PASSAGE: &str = "passage";

/// #13629: every form the reader writes a row for. `reader_unavailable`
/// writes no row, so it is not here.
pub const READ_FORMS: [&str; 5] = [
    FORM_FULL,
    FORM_SUMMARY,
    FORM_OUTLINE,
    FORM_NOT_READY,
    FORM_PASSAGE,
];

/// Longest id a row may carry; a hash or version tag fits, a text does not.
pub const MAX_ID_LEN: usize = 128;

/// Which of the two summarizer measurements a row records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SummarizerKind {
    /// One read: the full document against what the reader returned.
    Read,
    /// One summary build: the model tokens and cost it took.
    Build,
}

/// A savings row with the summarizer's extra fields.
///
/// Why: flattening keeps every existing reader's [`SavingsRow`] parse, which
/// ignores the extra keys, the way `TaggedSavingsRow` does for `compress`.
/// What: the shared row plus `kind`; the other extra fields are
/// `#[serde(default)]`. `read_id` is empty on a build row, `form` too.
/// Test: `a_row_holds_only_numbers_and_opaque_ids`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SummarizerRow {
    /// The shared ledger fields; `tokens_saved` and `cost_saved_usd` are signed.
    #[serde(flatten)]
    pub row: SavingsRow,
    /// Read or build.
    pub kind: SummarizerKind,
    /// Opaque version id of the summarized document (a content hash).
    #[serde(default)]
    pub doc_version: String,
    /// The form the reader returned (`full`, `summary`, …); empty on a build.
    #[serde(default)]
    pub form: String,
    /// Opaque id of one read, so a retried emit is written once.
    #[serde(default)]
    pub read_id: String,
    /// Whether the token counts are estimates rather than tokenizer counts.
    #[serde(default)]
    pub estimated: bool,
}

/// Why a measurement could not become a row.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SummarizerRowError {
    /// The field is not a short opaque id.
    #[error("{field} must be 1-128 ASCII letters, digits or `-_.:`, never a path, title or text")]
    NotOpaque {
        /// The offending field.
        field: &'static str,
    },
    /// The form is not one of [`READ_FORMS`].
    #[error("form must be one of full, summary, outline, not_ready or passage")]
    UnknownForm,
    /// The figure is negative, not finite, or too large.
    #[error("{field} must be a finite, non-negative number in range")]
    BadAmount {
        /// The offending field.
        field: &'static str,
    },
}

/// One read, as the reader measured it.
#[derive(Debug, Clone)]
pub struct ReadMeasure<'a> {
    /// The session the read ran in.
    pub session_id: &'a str,
    /// Opaque id of this read.
    pub read_id: &'a str,
    /// Opaque version id of the document.
    pub doc_version: &'a str,
    /// The form returned.
    pub form: &'a str,
    /// Tokens of the whole document.
    pub full_tokens: u64,
    /// Tokens the reader returned.
    pub returned_tokens: u64,
    /// Input price of the session's model, USD per million tokens.
    pub input_per_million: f64,
    /// Which source named that model; may be empty.
    pub model_source: &'a str,
    /// Whether the counts are estimates.
    pub estimated: bool,
}

/// One summary build, as the reader measured it.
#[derive(Debug, Clone)]
pub struct BuildMeasure<'a> {
    /// The session the build ran in.
    pub session_id: &'a str,
    /// Opaque version id of the document the summary is for.
    pub doc_version: &'a str,
    /// Model input tokens the build used.
    pub input_tokens: u64,
    /// Model output tokens the build produced.
    pub output_tokens: u64,
    /// What the build cost, USD.
    pub cost_usd: f64,
    /// Which source named the model; may be empty.
    pub model_source: &'a str,
    /// Whether the counts are estimates.
    pub estimated: bool,
}

/// #13629: a read's form must be one the reader writes a row for.
fn read_form(value: &str) -> Result<(), SummarizerRowError> {
    if READ_FORMS.contains(&value) {
        Ok(())
    } else {
        Err(SummarizerRowError::UnknownForm)
    }
}

/// Whether `value` is a short opaque id: no separator, space or other text.
fn opaque(field: &'static str, value: &str) -> Result<(), SummarizerRowError> {
    let ok = !value.is_empty()
        && value.len() <= MAX_ID_LEN
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'));
    if ok {
        Ok(())
    } else {
        Err(SummarizerRowError::NotOpaque { field })
    }
}

/// [`opaque`], allowing an empty value.
fn opaque_or_empty(field: &'static str, value: &str) -> Result<(), SummarizerRowError> {
    if value.is_empty() {
        Ok(())
    } else {
        opaque(field, value)
    }
}

/// A finite, non-negative amount.
fn amount(field: &'static str, value: f64) -> Result<f64, SummarizerRowError> {
    if value.is_finite() && value >= 0.0 {
        Ok(value)
    } else {
        Err(SummarizerRowError::BadAmount { field })
    }
}

/// A token count that fits the ledger's signed `tokens_saved`.
fn tokens(field: &'static str, value: u64) -> Result<i64, SummarizerRowError> {
    i64::try_from(value).map_err(|_| SummarizerRowError::BadAmount { field })
}

/// Build the read row for one read.
///
/// Why: the signed delta is the whole point — a read that returned more than
/// the document is a loss, and hiding it would overstate the net.
/// What: `tokens_saved = full_tokens - returned_tokens` (0 for a pass-through,
/// negative for a loss), `tokens_before = full_tokens`, `cost_saved_usd` that
/// delta at `input_per_million`. Refuses any id that is not opaque and any
/// form outside [`READ_FORMS`].
/// Test: `read_row_is_signed_full_minus_returned`,
/// `read_row_refuses_a_path_title_or_text`,
/// `read_forms_are_the_readers_five_and_nothing_else`.
pub fn read_row(m: &ReadMeasure<'_>) -> Result<SummarizerRow, SummarizerRowError> {
    opaque("session_id", m.session_id)?;
    opaque("read_id", m.read_id)?;
    opaque("doc_version", m.doc_version)?;
    read_form(m.form)?; // #13629
    opaque_or_empty("model_source", m.model_source)?;
    let rate = amount("input_per_million", m.input_per_million)?;
    let full = tokens("full_tokens", m.full_tokens)?;
    let returned = tokens("returned_tokens", m.returned_tokens)?;
    // Both are non-negative i64, so the difference cannot overflow.
    let tokens_saved = full - returned;
    Ok(SummarizerRow {
        row: SavingsRow {
            ts: now_ts(),
            session_id: m.session_id.to_string(),
            technique: TECHNIQUE_SUMMARIZER.to_string(),
            tokens_saved,
            tokens_before: m.full_tokens,
            cost_saved_usd: tokens_saved as f64 / 1_000_000.0 * rate,
            basis: format!(
                "read: full {full} tok - returned {returned} tok, priced at ${rate} per Mtok input"
            ),
            model_source: m.model_source.to_string(),
            ..SavingsRow::default()
        },
        kind: SummarizerKind::Read,
        doc_version: m.doc_version.to_string(),
        form: m.form.to_string(),
        read_id: m.read_id.to_string(),
        estimated: m.estimated,
    })
}

/// Build the build row for one summary build.
///
/// Why: a summary built and never read is pure cost, so the build is its own
/// row rather than a deduction from some read.
/// What: `tokens_saved = -(input_tokens + output_tokens)`,
/// `cost_saved_usd = -cost_usd`, `tokens_before = 0`. Refuses any id that is
/// not opaque.
/// Test: `build_row_is_negative_tokens_and_cost`.
pub fn build_row(m: &BuildMeasure<'_>) -> Result<SummarizerRow, SummarizerRowError> {
    opaque("session_id", m.session_id)?;
    opaque("doc_version", m.doc_version)?;
    opaque_or_empty("model_source", m.model_source)?;
    let cost = amount("cost_usd", m.cost_usd)?;
    let used =
        m.input_tokens
            .checked_add(m.output_tokens)
            .ok_or(SummarizerRowError::BadAmount {
                field: "input_tokens + output_tokens",
            })?;
    let used = tokens("input_tokens + output_tokens", used)?;
    Ok(SummarizerRow {
        row: SavingsRow {
            ts: now_ts(),
            session_id: m.session_id.to_string(),
            technique: TECHNIQUE_SUMMARIZER.to_string(),
            tokens_saved: -used,
            tokens_before: 0,
            cost_saved_usd: -cost,
            basis: format!(
                "build: input {} tok + output {} tok, cost ${cost:.6}",
                m.input_tokens, m.output_tokens
            ),
            model_source: m.model_source.to_string(),
            ..SavingsRow::default()
        },
        kind: SummarizerKind::Build,
        doc_version: m.doc_version.to_string(),
        form: String::new(),
        read_id: String::new(),
        estimated: m.estimated,
    })
}

/// Append `row` unless the ledger already holds the same measurement.
///
/// Why: a reader that retries its emit, or two sessions that build the same
/// summary, must not count it twice. A build is keyed on `doc_version`, not
/// on the session, because one build serves every later read.
/// What: under the same `with_exclusive_lock` as `append_row_once`, checks the
/// row's key (`read_id` for a read, `doc_version` for a build) against the key
/// index beside the ledger, never the ledger itself (see [`keys`]). On a miss
/// it appends the row, then the key. A row that fails to append writes no key
/// and returns the error, so a retry can record it. A crash between the two
/// leaves a row with no key; the retry writes it again and
/// [`fold_summarizer`] counts it once. An unreadable index or ledger writes
/// nothing and returns [`AppendOnce::LedgerUnreadable`]; an id that is not
/// opaque is an `InvalidInput` error. Not reentrant: it takes the ledger lock.
/// Test: `a_failed_row_append_writes_no_key_and_a_retry_records_the_row`,
/// `a_row_duplicated_by_a_crash_before_its_key_leaves_the_net_unchanged`,
/// `a_retried_read_id_is_written_once`,
/// `a_second_build_of_one_doc_version_is_written_once`,
/// `record_once_skips_an_unreadable_ledger`,
/// `record_once_skips_an_unreadable_key_index`,
/// `racing_writers_record_one_read_id_once`,
/// `reader_fixture_counts_each_read_and_build_once`.
pub fn record_once(ledger: &Path, row: &SummarizerRow) -> std::io::Result<AppendOnce> {
    // #13629: refuse a key the line-per-key index cannot hold before locking.
    let key =
        keys::key_of(row).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
    let index = keys::index_path(ledger);
    crate::core::home_write_fence::check(ledger); // #8545
    crate::core::home_write_fence::check(&index);
    if let Some(parent) = ledger.parent() {
        std::fs::create_dir_all(parent)?;
    }
    trusty_common::file_lock::with_exclusive_lock(ledger, || {
        record_once_locked(ledger, &index, &key, row)
    })?
}

/// [`record_once`]'s critical section, with the lock held.
fn record_once_locked(
    ledger: &Path,
    index: &Path,
    key: &str,
    row: &SummarizerRow,
) -> std::io::Result<AppendOnce> {
    // #13629: the guard reads the key index only, never the whole ledger.
    let Some(seen) = keys::load(ledger, index)? else {
        return Ok(AppendOnce::LedgerUnreadable);
    };
    if keys::contains(&seen, key) {
        tracing::debug!(kind = ?row.kind, "summarizer row already recorded; appending nothing");
        return Ok(AppendOnce::AlreadyPresent);
    }
    // #13629: row first, then key — a failure or crash between them may
    // duplicate a row (the fold counts it once) but never loses one.
    append_row(ledger, row)?;
    keys::append(index, key)?;
    Ok(AppendOnce::Appended)
}

/// Every parseable summarizer row in ledger text, in file order.
fn summarizer_rows(text: &str) -> impl Iterator<Item = SummarizerRow> + '_ {
    text.lines()
        // #13629: skip the other techniques' lines without parsing them.
        .filter(|line| line.contains(TECHNIQUE_SUMMARIZER))
        .filter_map(|line| serde_json::from_str::<SummarizerRow>(line).ok())
        .filter(|row| row.row.technique == TECHNIQUE_SUMMARIZER)
}

/// One summarizer ledger line as [`fold_summarizer`] reads it.
enum Line {
    /// A row that parses.
    Row(Box<SummarizerRow>),
    /// A summarizer line that does not parse; its day when its `ts` reads.
    Malformed(Option<String>),
}

/// Every summarizer line in ledger text, parsed or not, in file order.
///
/// Why: the coverage count must see the lines [`summarizer_rows`] drops.
/// What: a line naming the technique that parses as a row is a `Row`; one
/// that does not is `Malformed`, unless it is JSON whose `technique` is
/// another technique. A line that is not JSON at all has no day.
/// Test: `fold_counts_each_skipped_summarizer_line_by_reason`.
fn summarizer_lines(text: &str) -> impl Iterator<Item = Line> + '_ {
    text.lines()
        .filter(|line| line.contains(TECHNIQUE_SUMMARIZER))
        .filter_map(|line| match serde_json::from_str::<SummarizerRow>(line) {
            Ok(row) => {
                (row.row.technique == TECHNIQUE_SUMMARIZER).then(|| Line::Row(Box::new(row)))
            }
            Err(_) => malformed(line),
        })
}

/// [`summarizer_lines`] for a line that is not a summarizer row.
fn malformed(line: &str) -> Option<Line> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
        return Some(Line::Malformed(None));
    };
    if value.get("technique").and_then(serde_json::Value::as_str) != Some(TECHNIQUE_SUMMARIZER) {
        return None;
    }
    let day = value
        .get("ts")
        .and_then(serde_json::Value::as_str)
        .and_then(|ts| ts.get(..10))
        .map(str::to_string);
    Some(Line::Malformed(day))
}

/// #13629: whether a parsed row may be folded — a form its kind writes, and
/// signs that agree with its kind.
fn foldable(row: &SummarizerRow) -> bool {
    let tokens = row.row.tokens_saved;
    let usd = row.row.cost_saved_usd;
    usd.is_finite()
        // #11034: a row with an unknown cost states no amount.
        && (!row.row.cost_unknown || usd == 0.0)
        && match row.kind {
            SummarizerKind::Read => {
                READ_FORMS.contains(&row.form.as_str())
                    && ((tokens > 0 && usd >= 0.0)
                        || (tokens < 0 && usd <= 0.0)
                        || (tokens == 0 && usd == 0.0))
            }
            SummarizerKind::Build => row.form.is_empty() && tokens <= 0 && usd <= 0.0,
        }
}

/// Summarizer lines in the window that the fold did not count, by reason.
///
/// Why: a row the net leaves out must be visible, not silent (#13629).
/// What: `malformed` lines do not parse as a row, `invalid` rows carry a
/// form their kind never writes or signs that contradict their kind, and
/// `duplicate` rows repeat a `read_id` or build `doc_version` already
/// counted. Counted rows plus these equal the summarizer lines in the window.
/// Test: `fold_counts_each_skipped_summarizer_line_by_reason`,
/// `reader_fixture_reports_each_skipped_summarizer_line`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct SummarizerSkips {
    /// Lines that do not parse as a summarizer row.
    pub malformed: u64,
    /// Rows with an unknown form or signs that contradict their kind.
    pub invalid: u64,
    /// Rows whose once-key was already counted.
    pub duplicate: u64,
}

impl SummarizerSkips {
    /// Every skipped line.
    pub fn total(&self) -> u64 {
        self.malformed + self.invalid + self.duplicate
    }
}

/// The signed summarizer figures for one span.
///
/// Why: the owner reads gain, build cost and loss apart, so a net that is
/// negative can be traced to its cause.
/// What: magnitudes for gain, build and loss; `net_*` is the signed sum
/// `gain - build - loss`. `estimated` is true when any folded row is.
/// Test: `fixture_net_is_signed_in_total_and_per_day`.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct SummarizerNet {
    /// Tokens saved by reads that returned less than the document.
    pub gain_tokens: u64,
    /// Tokens spent building summaries.
    pub build_tokens: u64,
    /// Tokens lost by reads that returned more than the document.
    pub loss_tokens: u64,
    /// `gain - build - loss`, signed.
    pub net_tokens: i64,
    /// USD saved by gaining reads.
    pub gain_usd: f64,
    /// USD spent on builds.
    pub build_usd: f64,
    /// USD lost by losing reads.
    pub loss_usd: f64,
    /// `gain - build - loss` in USD, signed.
    pub net_usd: f64,
    /// Read rows folded, including pass-throughs.
    pub reads: u64,
    /// Read rows with a zero delta.
    pub pass_through_reads: u64,
    /// Build rows folded.
    pub builds: u64,
    /// Folded rows with an unknown cost (#11034). Above zero, every `*_usd`
    /// figure here covers the priced rows only.
    pub cost_unknown_rows: u64,
    /// Whether any folded row is an estimate.
    pub estimated: bool,
}

impl SummarizerNet {
    /// Rows folded into this span.
    pub fn rows(&self) -> u64 {
        self.reads + self.builds
    }

    /// Fold one row that [`foldable`] accepted.
    fn add(&mut self, row: &SummarizerRow) {
        let tokens = row.row.tokens_saved;
        let usd = row.row.cost_saved_usd;
        let magnitude = tokens.unsigned_abs();
        match (row.kind, tokens.signum()) {
            (SummarizerKind::Build, _) => {
                self.builds += 1;
                self.build_tokens = self.build_tokens.saturating_add(magnitude);
                self.build_usd -= usd;
            }
            (SummarizerKind::Read, 1) => {
                self.reads += 1;
                self.gain_tokens = self.gain_tokens.saturating_add(magnitude);
                self.gain_usd += usd;
            }
            (SummarizerKind::Read, -1) => {
                self.reads += 1;
                self.loss_tokens = self.loss_tokens.saturating_add(magnitude);
                self.loss_usd -= usd;
            }
            (SummarizerKind::Read, _) => {
                self.reads += 1;
                self.pass_through_reads += 1;
            }
        }
        self.net_tokens = self.net_tokens.saturating_add(tokens);
        self.net_usd += usd;
        self.estimated |= row.estimated;
        self.cost_unknown_rows += u64::from(row.row.cost_unknown);
    }
}

/// One day of the summarizer net.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct SummarizerDay {
    /// `YYYY-MM-DD` (UTC).
    pub day: String,
    /// That day's figures.
    pub net: SummarizerNet,
}

/// The summarizer section of `tm savings status`.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct SummarizerReport {
    /// The whole window.
    pub total: SummarizerNet,
    /// Days in the window that hold a summarizer row, newest first.
    pub days: Vec<SummarizerDay>,
    /// #13629: summarizer lines in the window the fold did not count.
    pub skipped: SummarizerSkips,
}

impl SummarizerReport {
    /// No summarizer line in the window, counted or skipped; the section is
    /// then omitted.
    pub fn is_empty(&self) -> bool {
        self.total.rows() == 0 && self.skipped.total() == 0
    }
}

/// Fold the summarizer rows of `text` dated on one of `days`.
///
/// Why: the signed net must come from a fold no positive-only total shares.
/// What: groups rows by `ts[..10]`, keeps the days in `days` order (newest
/// first in `tm savings status`), and sums the same accepted rows into the
/// total. A row with an unknown form or signs that contradict its kind is
/// skipped with a `warn!`. Each `read_id` and each build `doc_version` counts
/// once, the first foldable row in file order, whatever its day; an invalid
/// row claims no key. A later row with the same key is a retry after a
/// crash between row and key (see
/// [`record_once`]). Every line in the window it does not count lands in
/// `skipped` with its reason (see [`SummarizerSkips`]); a malformed line with
/// no readable day counts as in the window.
/// Test: `fixture_net_is_signed_in_total_and_per_day`,
/// `a_row_duplicated_by_a_crash_before_its_key_leaves_the_net_unchanged`,
/// `fold_counts_each_skipped_summarizer_line_by_reason`,
/// `an_invalid_row_does_not_claim_the_once_key_of_a_later_valid_row`.
pub fn fold_summarizer(text: &str, days: &[String]) -> SummarizerReport {
    let mut by_day: BTreeMap<String, SummarizerNet> = BTreeMap::new();
    let mut total = SummarizerNet::default();
    let mut seen: HashSet<String> = HashSet::new();
    let mut skipped = SummarizerSkips::default();
    let in_window = |d: &str| days.iter().any(|w| w.as_str() == d);
    for line in summarizer_lines(text) {
        let row = match line {
            Line::Row(row) => row,
            // #13629: a line the fold cannot read is counted, not silent.
            Line::Malformed(day) => {
                if day.as_deref().is_none_or(in_window) {
                    skipped.malformed += 1;
                }
                continue;
            }
        };
        let day = row.row.ts.get(..10).filter(|d| in_window(d));
        let key = keys::key_of(&row).ok();
        // #13629: a duplicate row from a crash before its key counts once.
        if key.as_ref().is_some_and(|key| seen.contains(key)) {
            if day.is_some() {
                skipped.duplicate += 1;
            }
            continue;
        }
        if !foldable(&row) {
            if day.is_some() {
                skipped.invalid += 1; // #13629
                tracing::warn!(kind = ?row.kind, "skipping a summarizer row with an unknown form or signs that contradict its kind");
            }
            continue;
        }
        // #13629: only a foldable row claims its once-key, so an invalid row
        // never turns a later valid row with the same key into a duplicate.
        if let Some(key) = key {
            seen.insert(key);
        }
        let Some(day) = day else {
            continue;
        };
        by_day.entry(day.to_string()).or_default().add(&row);
        total.add(&row);
    }
    let days = days
        .iter()
        .filter_map(|day| {
            let net = by_day.remove(day)?;
            Some(SummarizerDay {
                day: day.clone(),
                net,
            })
        })
        .collect();
    SummarizerReport {
        total,
        days,
        skipped,
    }
}

/// A signed USD figure, `-$0.0012` or `$0.0012`.
fn usd(value: f64) -> String {
    if value < 0.0 {
        format!("-${:.4}", -value)
    } else {
        format!("${value:.4}")
    }
}

/// The money part of a net figure, never a $0 that stands for an unknown cost.
///
/// What: `$X`; `$X, incomplete: cost unknown for N rows` when some rows have no
/// price; `cost unknown for N rows` when none has one (#11034).
/// Test: `unpriced_summarizer_rows_keep_tokens_and_never_read_as_zero_dollars`.
fn money_phrase(net: &SummarizerNet) -> String {
    let unknown = cost_unknown_phrase(net.cost_unknown_rows, "row");
    match net.cost_unknown_rows {
        0 => usd(net.net_usd),
        n if n == net.rows() => unknown,
        _ => format!("{}, incomplete: {unknown}", usd(net.net_usd)),
    }
}

/// `net +N tok ($X)`, or `net -N tok (-$X), a loss` when the net is negative.
fn net_phrase(net: &SummarizerNet) -> String {
    let money = money_phrase(net);
    if net.net_tokens < 0 {
        format!("net {} tok ({money}), a loss", net.net_tokens)
    } else {
        format!("net +{} tok ({money})", net.net_tokens)
    }
}

/// The summarizer lines of `tm savings status`, or nothing when empty.
///
/// Why: a report with no summarizer row prints exactly what it printed before.
/// What: one total line with gain, build, loss and net, then one net line per
/// day, then a coverage line only when the fold skipped a line.
/// Test: `status_text_shows_the_summarizer_line_and_a_daily_loss`,
/// `reader_fixture_reports_each_skipped_summarizer_line`.
pub fn render_text(report: &SummarizerReport) -> String {
    if report.is_empty() {
        return String::new();
    }
    let t = &report.total;
    let label = if t.estimated { "estimated" } else { "measured" };
    let mut out = format!(
        "\nsummarizer ({label}): gain +{} tok, build -{} tok, loss -{} tok, {}\n",
        t.gain_tokens,
        t.build_tokens,
        t.loss_tokens,
        net_phrase(t)
    );
    for day in &report.days {
        let _ = writeln!(
            out,
            "  {}  {}  (reads {}, builds {})",
            day.day,
            net_phrase(&day.net),
            day.net.reads,
            day.net.builds
        );
    }
    // #13629: coverage, apart from the opportunity dry-run drop marker.
    let s = &report.skipped;
    if s.total() > 0 {
        let _ = writeln!(
            out,
            "  summarizer coverage: {} rows counted, {} skipped (malformed {}, invalid {}, duplicate {})",
            t.rows(),
            s.total(),
            s.malformed,
            s.invalid,
            s.duplicate
        );
    }
    out
}

// #13629: the once-guard key index beside the ledger.
#[path = "savings_summarizer_keys.rs"]
pub mod keys;

#[cfg(test)]
#[path = "savings_summarizer_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "savings_summarizer_once_tests.rs"]
mod once_tests;
