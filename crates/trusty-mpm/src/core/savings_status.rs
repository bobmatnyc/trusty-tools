//! Read side of the tool-output savings ledgers (#11033).
//!
//! Why: the `compress` rows in `usage/savings.jsonl` and the per-call
//! opportunity rows in `usage/opportunity/<day>.jsonl` were write-only. The
//! owner could not see how many tool-output tokens were compressed, how many
//! were not, or why. This module folds both ledgers into one per-day,
//! per-group report for `tm savings status`, and counts `compress` rows per
//! day for the `tm doctor` `compress_rows_per_day` row.
//! What: [`fold_status`] builds a [`StatusReport`]; [`render_text`] prints it;
//! [`compress_rows_per_day`] gives the doctor its series. Read-only. Tokens are
//! bytes / [`BYTES_PER_TOKEN`]. Opportunity rows are a dry run, so their
//! "would save" figure is an upper bound.
//! Test: `savings_status_tests.rs`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

use crate::core::savings::{
    BYTES_PER_TOKEN, TECHNIQUE_COMPRESS, cost_unknown_phrase, savings_log_in,
};
use crate::core::savings_opportunity::{
    OPPORTUNITY_DROP_COUNTER_CAP_BYTES, OpportunityRow, opportunity_dir_in,
};
use crate::core::savings_summarizer::{self, SummarizerReport};

/// Group label for a savings row written before rows carried `tool_type`.
pub const UNATTRIBUTED: &str = "unattributed";

/// `--by subagent` label for a row that names no subagent (#10973).
pub const UNKNOWN_AGENT: &str = "unknown";

/// How `tm savings status` groups each day's rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupBy {
    /// By `tool_type` (`bash`, `mcp`, `read`, …). #10973: the `Agent` call's own
    /// row is the group `subagent (Agent result)`, because its text overlaps
    /// the `SubagentStop` row of the same response.
    Tool,
    /// By the subagent the hook event named (#10973): its tool results and its
    /// final response, with `<name> (Agent result)` apart for the same reason.
    /// `main` is the main thread, [`UNKNOWN_AGENT`] a row with no name.
    Subagent,
}

/// One group's figures for one day.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct GroupStats {
    /// Opportunity rows seen.
    pub opportunity_rows: u64,
    /// Tool-output tokens seen (opportunity `bytes_returned` / 4).
    pub tokens_seen: u64,
    /// Upper bound on tokens a compressor could have removed (dry run).
    pub would_save_tokens_upper_bound: u64,
    /// `compress` rows on the savings ledger. #10973: this and the next two are
    /// `None`, JSON `null`, for a subagent no ledger row names: unknown, not 0.
    pub compress_rows: Option<u64>,
    /// Tokens that went through compression (`tokens_before`).
    pub tokens_compressed: Option<u64>,
    /// Tokens compression removed (`tokens_saved`).
    pub tokens_saved: Option<u64>,
    /// `tokens_compressed` as a percent of `tokens_seen`, never above 100;
    /// `None` where [`Self::settle`] cannot compute one.
    pub share_compressed_pct: Option<f64>,
    /// Opportunity rows per skip reason.
    pub skip_reasons: BTreeMap<String, u64>,
    /// Distinct sessions that wrote a row in this group.
    pub sessions: usize,
    #[serde(skip)]
    session_ids: BTreeSet<String>,
    #[serde(skip)]
    bytes_seen: u64,
    #[serde(skip)]
    bytes_would_save: u64,
}

impl GroupStats {
    /// Fill the figures derived from the raw counts.
    ///
    /// #10973: the ledger counts text before compression and the hook counts it
    /// after, so compressed can exceed seen; that is no share. Nor is there one
    /// per subagent, where a seen row can have a name its ledger row lacks.
    /// Test: `a_share_above_100_percent_is_unknown`.
    pub(crate) fn settle(&mut self, by: GroupBy) {
        self.tokens_seen = to_tokens(self.bytes_seen);
        self.would_save_tokens_upper_bound = to_tokens(self.bytes_would_save);
        self.share_compressed_pct = self
            .tokens_compressed
            .filter(|n| by == GroupBy::Tool && self.tokens_seen > 0 && *n <= self.tokens_seen)
            .map(|n| n as f64 * 100.0 / self.tokens_seen as f64);
        self.sessions = self.session_ids.len();
    }

    /// Count `rows` ledger rows with their tokens (#10973); 0 rows makes an
    /// absent figure a measured 0.
    fn add_ledger(&mut self, rows: u64, compressed: u64, saved: u64) {
        *self.compress_rows.get_or_insert(0) += rows;
        *self.tokens_compressed.get_or_insert(0) += compressed;
        *self.tokens_saved.get_or_insert(0) += saved;
    }

    /// Add `other`'s raw counts (#10973); [`Self::settle`] then derives the rest,
    /// so a session seen on two days counts once.
    pub(crate) fn absorb(&mut self, other: &GroupStats) {
        self.opportunity_rows += other.opportunity_rows;
        if let (Some(rows), Some(compressed), Some(saved)) = (
            other.compress_rows,
            other.tokens_compressed,
            other.tokens_saved,
        ) {
            self.add_ledger(rows, compressed, saved);
        }
        self.bytes_seen += other.bytes_seen;
        self.bytes_would_save += other.bytes_would_save;
        for (reason, n) in &other.skip_reasons {
            *self.skip_reasons.entry(reason.clone()).or_default() += n;
        }
        self.session_ids.extend(other.session_ids.iter().cloned());
    }
}

/// `dropped` as a percent of all rows; `None` when none were dropped (#10973).
pub(crate) fn dropped_share_pct(stored: u64, dropped: u64) -> Option<f64> {
    (dropped > 0).then(|| dropped as f64 * 100.0 / (stored + dropped) as f64)
}

/// One day of the report.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct DayReport {
    /// `YYYY-MM-DD` (UTC).
    pub day: String,
    /// A `<day>.dropped` marker exists: the day hit its size cap.
    pub undercounted: bool,
    /// Rows the opportunity writer dropped that day (the marker's length).
    pub dropped_rows: u64,
    /// #10973: the drop counter is full or empty, so `dropped_rows` is a minimum.
    pub dropped_rows_is_minimum: bool,
    /// #10973: opportunity rows on disk for the day.
    pub stored_rows: u64,
    /// #10973: `dropped_rows` as a percent of the day's rows; `None` on a whole
    /// day. The day's seen and would-save figures cover stored rows only.
    pub dropped_share_pct: Option<f64>,
    /// Distinct sessions that wrote a `compress` savings row.
    pub compress_sessions: usize,
    /// Distinct sessions in the opportunity ledger.
    pub opportunity_sessions: usize,
    /// `compress` rows whose cost is unknown (#11034); their tokens are counted.
    pub cost_unknown_rows: u64,
    /// `compress` rows that do not say what they saved (#11038); they add 0 to
    /// `tokens_saved`, so above 0 that figure is a minimum.
    pub unknown_saved_rows: u64,
    /// Figures per group label.
    pub groups: BTreeMap<String, GroupStats>,
}

impl DayReport {
    /// `75.0%`, or `at least 97.0%`, on a cut day; `None` on a whole one (#10973).
    pub(crate) fn partial_label(&self) -> Option<String> {
        let least = if self.dropped_rows_is_minimum {
            "at least "
        } else {
            ""
        };
        self.dropped_share_pct
            .map(|share| format!("{least}{share:.1}%"))
    }
}

/// The whole `tm savings status` report.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StatusReport {
    /// The grouping used.
    pub by: GroupBy,
    /// Newest day first.
    pub days: Vec<DayReport>,
    /// `compress` rows with no `tool_type` (old format) inside the window.
    pub unattributed_rows: u64,
    /// #10973: ledger files that exist and could not be read, with the error;
    /// their rows are missing from every figure.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub read_errors: Vec<String>,
    /// #13629: the summarizer's signed net, total and per day, and the lines
    /// it skipped; omitted from the JSON when the window holds no summarizer
    /// line.
    #[serde(skip_serializing_if = "SummarizerReport::is_empty")]
    pub summarizer: SummarizerReport,
}

/// A savings row read leniently: every field an old row may lack defaults.
///
/// #11038: the trend aggregate (`savings_trend`) reads rows through it too.
#[derive(Debug, Deserialize)]
pub(crate) struct LedgerRow {
    #[serde(default)]
    pub(crate) ts: String,
    #[serde(default)]
    session_id: String,
    #[serde(default)]
    pub(crate) technique: String,
    /// #11038: which product wrote the row; rows before #11034 have none.
    #[serde(default)]
    pub(crate) surface: Option<String>,
    /// #11038: `None` when the row does not say, by absence or `null`.
    #[serde(default)]
    tokens_saved: Option<i64>,
    #[serde(default)]
    pub(crate) tokens_before: u64,
    #[serde(default)]
    tool_type: Option<String>,
    /// #10973: the subagent's name, or `main`; set by `tm compress` since #11034.
    #[serde(default)]
    agent: Option<String>,
    #[serde(default)]
    cost_unknown: bool,
}

impl LedgerRow {
    /// Tokens the row saved; `None` is unknown (#11038). A negative figure
    /// counts as 0.
    ///
    /// Test: `unknown_savings_are_null_with_a_count`.
    pub(crate) fn saved(&self) -> Option<u64> {
        self.tokens_saved.map(|n| u64::try_from(n).unwrap_or(0))
    }
}

/// The file's text, empty when it does not exist; any other failure goes to
/// `errors` (#10973), because an unreadable ledger is not an empty one.
fn read_ledger(path: &Path, errors: &mut Vec<String>) -> String {
    match std::fs::read(path) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => {
            errors.push(format!("{}: {e}", path.display()));
            String::new()
        }
    }
}

/// The `days` newest UTC dates ending at `today`, newest first.
pub(crate) fn window(today: NaiveDate, days: u32) -> Vec<String> {
    (0..days.max(1))
        .filter_map(|i| today.checked_sub_days(chrono::Days::new(u64::from(i))))
        .map(|d| d.format("%Y-%m-%d").to_string())
        .collect()
}

/// Suffix of a group of `Agent` call results (#10973).
const AGENT_RESULT: &str = " (Agent result)";

fn opportunity_group(by: GroupBy, row: &OpportunityRow) -> String {
    let group = match by {
        GroupBy::Tool => row.tool_type.as_str(),
        GroupBy::Subagent => row.agent.as_deref().unwrap_or(UNKNOWN_AGENT),
    };
    // #10973: the subagent's own `SubagentStop` row already counts the response.
    match row.tool_name.as_str() {
        "Agent" | "Task" => format!("{group}{AGENT_RESULT}"),
        _ => group.to_string(),
    }
}

fn ledger_group(by: GroupBy, row: &LedgerRow) -> String {
    match by {
        GroupBy::Tool => row
            .tool_type
            .clone()
            .unwrap_or_else(|| UNATTRIBUTED.to_string()),
        // #11034: the hook hands `tm compress` the name; an older row, or a
        // call the hook did not name, has none.
        GroupBy::Subagent => row
            .agent
            .clone()
            .unwrap_or_else(|| UNKNOWN_AGENT.to_string()),
    }
}

/// Fold both ledgers under `root` into a report over `days` days ending `today`.
///
/// Why: one pure-over-the-filesystem entry point the CLI and tests share.
/// What: reads `<root>/usage/savings.jsonl` (`compress` rows only) and
/// `<root>/usage/opportunity/<day>.jsonl` plus `<day>.dropped` for each day in
/// the window. Unparsable lines and marker rows are skipped; a missing file is
/// an empty day, an unreadable one is named in `read_errors` (#10973). A
/// savings row with no `tool_type` folds into [`UNATTRIBUTED`]; one with no
/// `tokens_before` adds 0 compressed tokens. #10973: by subagent, every day has
/// an [`UNKNOWN_AGENT`] group holding what no ledger row assigns, and a group
/// no ledger row names has no ledger figures.
/// The `summarizer` field is [`savings_summarizer::fold_summarizer`] over the
/// same window (#13629).
/// Test: `fold_reports_seen_compressed_saved_and_skip_split`,
/// `status_json_carries_the_signed_net_total_and_per_day`,
/// `old_format_savings_row_folds_as_unattributed`,
/// `dropped_marker_marks_the_day_undercounted`,
/// `subagent_grouping_names_the_agent_and_keeps_old_rows_as_unknown`,
/// `savings_no_row_assigns_to_a_subagent_are_unknown_not_zero`,
/// `a_ledger_row_that_names_its_subagent_shows_a_real_zero`,
/// `by_tool_a_subagent_response_counts_once`,
/// `a_cut_day_reports_the_share_it_dropped`,
/// `a_full_drop_counter_reads_as_at_least`,
/// `rows_with_unknown_savings_are_counted_and_named`.
pub fn fold_status(root: &Path, by: GroupBy, days: u32, today: NaiveDate) -> StatusReport {
    let mut reports: Vec<DayReport> = window(today, days)
        .into_iter()
        .map(|day| DayReport {
            day,
            ..DayReport::default()
        })
        .collect();
    let index: BTreeMap<String, usize> = reports
        .iter()
        .enumerate()
        .map(|(i, d)| (d.day.clone(), i))
        .collect();
    let mut compress_sessions = vec![BTreeSet::<String>::new(); reports.len()];
    let mut opportunity_sessions = vec![BTreeSet::<String>::new(); reports.len()];
    let mut unattributed_rows = 0;
    let mut read_errors = Vec::new();

    let dir = opportunity_dir_in(root);
    for (i, report) in reports.iter_mut().enumerate() {
        if let Ok(meta) = std::fs::metadata(dir.join(format!("{}.dropped", report.day))) {
            report.undercounted = true;
            // #10973: the counter exists only once a row was dropped, and stops
            // at its own cap.
            report.dropped_rows = meta.len().max(1);
            report.dropped_rows_is_minimum =
                meta.len() == 0 || meta.len() >= OPPORTUNITY_DROP_COUNTER_CAP_BYTES;
        }
        let day_file = dir.join(format!("{}.jsonl", report.day));
        let text = read_ledger(&day_file, &mut read_errors);
        for row in text
            .lines()
            .filter_map(|l| serde_json::from_str::<OpportunityRow>(l).ok())
        {
            let g = report
                .groups
                .entry(opportunity_group(by, &row))
                .or_default();
            report.stored_rows += 1;
            g.opportunity_rows += 1;
            g.bytes_seen += row.bytes_returned;
            g.bytes_would_save += row.bytes_returned.saturating_sub(row.would_compress_bytes);
            let reason = serde_json::to_value(row.skip_reason)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_else(|| "unknown".to_string());
            *g.skip_reasons.entry(reason).or_default() += 1;
            g.session_ids.insert(row.session_id.clone());
            opportunity_sessions[i].insert(row.session_id);
        }
        report.dropped_share_pct = dropped_share_pct(report.stored_rows, report.dropped_rows);
    }

    let ledger = read_ledger(&savings_log_in(root), &mut read_errors);
    // #13629: the summarizer rows fold apart from the compress groups below.
    let window_days: Vec<String> = reports.iter().map(|d| d.day.clone()).collect();
    let summarizer = savings_summarizer::fold_summarizer(&ledger, &window_days);
    for row in ledger
        .lines()
        .filter_map(|l| serde_json::from_str::<LedgerRow>(l).ok())
        .filter(|r| r.technique == TECHNIQUE_COMPRESS)
    {
        let Some(&i) = row.ts.get(..10).and_then(|d| index.get(d)) else {
            continue;
        };
        if row.tool_type.is_none() {
            unattributed_rows += 1;
        }
        reports[i].cost_unknown_rows += u64::from(row.cost_unknown); // #11034
        let g = reports[i].groups.entry(ledger_group(by, &row)).or_default();
        // #11038: a `null` figure no longer drops the whole row; it is counted.
        let saved = row.saved();
        g.add_ledger(1, row.tokens_before, saved.unwrap_or(0));
        g.session_ids.insert(row.session_id.clone());
        reports[i].unknown_saved_rows += u64::from(saved.is_none());
        compress_sessions[i].insert(row.session_id);
    }

    for (i, report) in reports.iter_mut().enumerate() {
        report.compress_sessions = compress_sessions[i].len();
        report.opportunity_sessions = opportunity_sessions[i].len();
        if by == GroupBy::Subagent {
            report.groups.entry(UNKNOWN_AGENT.to_string()).or_default();
        }
        for (name, g) in &mut report.groups {
            // #10973: only these groups have a measured 0 without a ledger row.
            if by == GroupBy::Tool || name == UNKNOWN_AGENT {
                g.add_ledger(0, 0, 0);
            }
            g.settle(by);
        }
    }
    StatusReport {
        by,
        days: reports,
        unattributed_rows,
        read_errors,
        summarizer,
    }
}

fn to_tokens(bytes: u64) -> u64 {
    (bytes as f64 / BYTES_PER_TOKEN) as u64
}

/// Render the report as plain text for the terminal.
///
/// Why: the owner reads this, so every figure carries its unit and the dry-run
/// column says it is an upper bound.
/// What: one header per day (sessions gap), then, on its own line, any
/// dry-run opportunity rows dropped at the day cap (savings totals unaffected),
/// then one line per group with the five figures and the skip-reason split.
/// #10973: a cut day also names the share it lost, and its seen and would-save
/// figures print as `>=`, its share as `<=`. A figure that is `None` prints as
/// `unknown`, and notes below say why. Rows with an unknown cost (#11034) or
/// unknown savings (#11038) each get a line with their count.
/// Test: `render_labels_upper_bound_and_undercount`,
/// `savings_no_row_assigns_to_a_subagent_are_unknown_not_zero`,
/// `a_cut_day_reports_the_share_it_dropped`,
/// `rows_with_unknown_savings_are_counted_and_named`.
pub fn render_text(report: &StatusReport) -> String {
    use std::fmt::Write;
    let by = match report.by {
        GroupBy::Tool => "tool",
        GroupBy::Subagent => "subagent (named by the hook event; `unknown` has no name)",
    };
    let figure = |n: Option<u64>| n.map_or_else(|| "unknown".to_string(), |n| n.to_string());
    let mut out = format!(
        "tm savings status — by {by}, {} day(s), tokens = bytes/4\n\
         would-save is an UPPER BOUND (opportunity rows are a dry run)\n",
        report.days.len()
    );
    for error in &report.read_errors {
        let _ = writeln!(out, "UNREADABLE, rows missing below: {error}");
    }
    for day in &report.days {
        let _ = write!(
            out,
            "\n{}  sessions: {} wrote compress rows / {} in opportunity ledger",
            day.day, day.compress_sessions, day.opportunity_sessions
        );
        out.push('\n');
        // #13629: the cap drops dry-run opportunity rows, not savings rows.
        if day.undercounted {
            let _ = writeln!(
                out,
                "  opportunity ledger: {} dry-run rows dropped (day cap); savings totals are not affected",
                day.dropped_rows
            );
        }
        if let Some(share) = day.partial_label() {
            let _ = writeln!(
                out,
                "  PARTIAL: {share} of the day's opportunity rows are missing; \
                 seen and would-save count stored rows only"
            );
        }
        // #11034: the tokens below include these rows; no money is claimed.
        if day.cost_unknown_rows > 0 {
            let _ = writeln!(
                out,
                "  {}; tokens are counted",
                cost_unknown_phrase(day.cost_unknown_rows, "compress row")
            );
        }
        // #11038: without this line the 0 they add would read as measured.
        if day.unknown_saved_rows > 0 {
            let n = day.unknown_saved_rows;
            let plural = if n == 1 { "" } else { "s" };
            let _ = writeln!(
                out,
                "  saved tokens unknown for {n} compress row{plural}; counted as 0 below"
            );
        }
        if day.groups.is_empty() {
            out.push_str("  (no rows)\n");
            continue;
        }
        let _ = writeln!(
            out,
            "  {:<30} {:>12} {:>12} {:>10} {:>7} {:>18} {:>5}  skip reasons",
            "group", "seen tok", "compressed", "saved", "share", "would-save (upper)", "sess"
        );
        // #10973: a figure from a cut day never prints as a whole one.
        let (least, most) = if day.undercounted {
            (">=", "<=")
        } else {
            ("", "")
        };
        for (name, g) in &day.groups {
            let share = g
                .share_compressed_pct
                .map_or_else(|| "unknown".to_string(), |p| format!("{most}{p:.1}%"));
            let reasons: Vec<String> = g
                .skip_reasons
                .iter()
                .map(|(r, n)| format!("{r}={n}"))
                .collect();
            let seen = format!("{least}{}", g.tokens_seen);
            let would_save = format!("{least}{}", g.would_save_tokens_upper_bound);
            let _ = writeln!(
                out,
                "  {:<30} {:>12} {:>12} {:>10} {:>7} {:>18} {:>5}  {}",
                name,
                seen,
                figure(g.tokens_compressed),
                figure(g.tokens_saved),
                share,
                would_save,
                g.sessions,
                reasons.join(" ")
            );
        }
    }
    if report.by == GroupBy::Tool && report.unattributed_rows > 0 {
        let _ = writeln!(
            out,
            "\n{} compress row(s) predate tool_type and are shown as `{UNATTRIBUTED}`",
            report.unattributed_rows
        );
    }
    if report.by == GroupBy::Subagent {
        let _ = writeln!(
            out,
            "\nThe compressed and saved figures of `{UNKNOWN_AGENT}` cannot be assigned to a \
             subagent: their ledger rows carry no name"
        );
    }
    let mut names = report.days.iter().flat_map(|d| d.groups.keys());
    if names.any(|name| name.ends_with(AGENT_RESULT)) {
        let _ = writeln!(
            out,
            "\n`…{AGENT_RESULT}` is the dispatching call's result; it overlaps the group \
             without the suffix, so do not add the two"
        );
    }
    // #13629: empty when the window holds no summarizer row.
    out.push_str(&savings_summarizer::render_text(&report.summarizer));
    out
}

/// `compress` rows per day for the `days` days ending `end`, oldest first.
///
/// Why: the doctor's `compress_rows_per_day` row needs the series to spot a
/// drop, which is how a hook or version gap first shows.
/// What: counts `technique == "compress"` rows by `ts[..10]`. A missing ledger
/// is all zeros; an unreadable one is `Err` with the IO error text.
/// Test: `compress_rows_per_day_counts_only_compress_rows`.
pub fn compress_rows_per_day(
    root: &Path,
    end: NaiveDate,
    days: u32,
) -> Result<Vec<(String, u64)>, String> {
    let text = match std::fs::read_to_string(savings_log_in(root)) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.to_string()),
    };
    let mut counts: BTreeMap<String, u64> = window(end, days).into_iter().map(|d| (d, 0)).collect();
    for row in text
        .lines()
        .filter_map(|l| serde_json::from_str::<LedgerRow>(l).ok())
        .filter(|r| r.technique == TECHNIQUE_COMPRESS)
    {
        if let Some(n) = row.ts.get(..10).and_then(|d| counts.get_mut(d)) {
            *n += 1;
        }
    }
    Ok(counts.into_iter().collect())
}

#[cfg(test)]
#[path = "savings_status_tests.rs"]
mod tests;
