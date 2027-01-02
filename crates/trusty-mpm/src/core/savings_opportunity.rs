//! Compression-opportunity rows: what each tool result COULD have saved.
//!
//! Why (#10973): the `compress` ledger records only the Bash calls `tm hook`
//! actually rewrote. Subagent results, MCP output, Read/Grep/WebFetch and every
//! uncovered Bash call reach the model untouched and wrote no row at all, so
//! nobody could say how much compression was left on the table — or notice when
//! the rewrite stopped firing. An opportunity row is the denominator: one per
//! tool result, measured by a dry run of the existing compressor.
//! What: [`OpportunityRow`] lines go to their own ledger,
//! `<root>/usage/opportunity/<YYYY-MM-DD>.jsonl`, never to `savings.jsonl`:
//! the statusline reads that file whole on every refresh, and one row per tool
//! call would grow it by tens of megabytes a day (#10981 review). The ledger is
//! bounded on disk: [`append_opportunity`] drops a row once the day's file
//! reaches [`OPPORTUNITY_DAY_CAP_BYTES`] — counting it in `<day>.dropped`, with
//! one `day_full` sentinel line in the day file — and keeps the newest
//! [`OPPORTUNITY_KEEP_DAYS`] day files. [`tool_type_of`] names the category a
//! tool name belongs to; the `compress` producer tags its rows with the same
//! names ([`TaggedSavingsRow`]).
//! Test: `an_opportunity_row_lands_in_its_day_file`,
//! `the_opportunity_ledger_is_bounded_by_day_cap_and_retention`,
//! `tool_type_of_names_each_category`,
//! `a_tagged_compress_row_still_folds_as_a_saving`.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::core::savings::{SavingsRow, write_row_line};
pub use crate::core::savings_opportunity_reason::{
    OpportunityTally, SkipReason, fold_real_opportunities,
};

/// `tool_type` of a Bash call, on both `compress` and opportunity rows.
pub const TOOL_TYPE_BASH: &str = "bash";

/// Largest a day's opportunity file may grow before further rows are dropped.
///
/// Why (#10981 review): about 88k tool calls a day at ~250 bytes a row is
/// ~22 MB; 8 MiB keeps the busiest day's file small while a normal day fits.
/// Test: `the_opportunity_ledger_is_bounded_by_day_cap_and_retention`.
pub const OPPORTUNITY_DAY_CAP_BYTES: u64 = 8 * 1024 * 1024;

/// How many day files the opportunity ledger keeps; older ones are deleted.
///
/// Why: two weeks covers the issue's 14-day median comparison. With the day
/// cap, the ledger never holds more than 112 MiB.
/// Test: `the_opportunity_ledger_is_bounded_by_day_cap_and_retention`.
pub const OPPORTUNITY_KEEP_DAYS: usize = 14;

/// One tool result's measured compression opportunity.
///
/// What: `bytes_returned` is the result's full text size; `bytes_scanned` the
/// prefix the dry run read (capped by the caller); `would_compress_bytes` the
/// size the result would have had — the dry run's output for the scanned prefix
/// plus the unscanned remainder at full size, so a capped scan can only
/// understate the opportunity. `event` is the hook event that observed it:
/// a subagent's result is seen both as the `Agent` call's `PostToolUse` and as
/// its own `SubagentStop`, so an aggregate picks one event per question.
/// `skip_reason` says why the result was not compressed (#10973).
/// Test: `an_opportunity_row_lands_in_its_day_file`,
/// `a_legacy_row_without_a_skip_reason_parses_as_unknown`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpportunityRow {
    /// RFC 3339 UTC timestamp; its date names the day file.
    pub ts: String,
    /// Claude Code session id from the hook payload; empty when absent.
    pub session_id: String,
    /// `PostToolUse` or `SubagentStop`.
    pub event: String,
    /// Category from [`tool_type_of`].
    pub tool_type: String,
    /// The compressor's dispatch name: the tool name, or for Bash the derived
    /// program and subcommand (`git diff`).
    pub tool_name: String,
    /// Full size of the result text.
    pub bytes_returned: u64,
    /// Bytes the dry run read.
    pub bytes_scanned: u64,
    /// Size the result would have had after compression.
    pub would_compress_bytes: u64,
    /// #10973: why the result was not compressed; additive, so a row written
    /// before the field existed reads as [`SkipReason::Unknown`].
    #[serde(default)]
    pub skip_reason: SkipReason,
    /// #11507: a chained Bash call's sanitised shape — separators and program
    /// names only, no arguments or paths; additive, omitted when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_shape: Option<String>,
    /// #10973: the subagent the hook event named, or [`MAIN_AGENT`] for a call
    /// on the main thread; additive, absent when the event named none and on
    /// every row written before the field existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
}

/// The `agent` of a tool call made on the main thread, on an opportunity row
/// (#10973) and on a `compress` row (#11034).
pub const MAIN_AGENT: &str = "main";

impl OpportunityRow {
    /// This row with the #10973 subagent name set.
    pub fn with_agent(mut self, agent: Option<String>) -> Self {
        self.agent = agent;
        self
    }

    /// This row with its [`SkipReason`] set.
    pub fn with_skip_reason(mut self, skip_reason: SkipReason) -> Self {
        self.skip_reason = skip_reason;
        self
    }

    /// This row with its #11507 command shape set.
    pub fn with_command_shape(mut self, command_shape: Option<String>) -> Self {
        self.command_shape = command_shape;
        self
    }

    /// Build a row from a measurement, stamped now; its reason is `Unknown`.
    pub fn new(
        event: &str,
        session_id: &str,
        tool_type: &str,
        tool_name: &str,
        bytes_returned: u64,
        bytes_scanned: u64,
        would_compress_bytes: u64,
    ) -> Self {
        Self {
            ts: crate::core::savings::now_ts(),
            session_id: session_id.to_string(),
            event: event.to_string(),
            tool_type: tool_type.to_string(),
            // #11563: never a path or pattern from the command line.
            tool_name: ledger_tool_name(tool_name),
            bytes_returned,
            bytes_scanned,
            would_compress_bytes,
            skip_reason: SkipReason::Unknown,
            command_shape: None,
            agent: None,
        }
    }
}

/// The opportunity ledger directory under a framework root.
///
/// What: `<root>/usage/opportunity`, beside — never inside — `savings.jsonl`.
pub fn opportunity_dir_in(root: &Path) -> PathBuf {
    root.join("usage").join("opportunity")
}

/// Largest a day's drop counter may grow: one byte per dropped row.
///
/// Why (#10981 round 2): the counter must be bounded like the day file it
/// describes; a million drops a day is far past any observed day.
/// Test: `hitting_the_day_cap_writes_one_sentinel_and_counts_the_rest`.
pub const OPPORTUNITY_DROP_COUNTER_CAP_BYTES: u64 = 1024 * 1024;

/// Whether [`append_opportunity`] wrote the row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpportunityAppend {
    /// The row is on disk.
    Written,
    /// The day's file had reached its cap: this is the day's first dropped
    /// row, so a `day_full` sentinel was written and the drop counted.
    DayFullMarked,
    /// The day's file had reached its cap; the row was dropped and counted.
    DayFull,
}

/// The one line a full day file gets when it first drops a row (#10981).
///
/// What: `event` is always `day_full`, which readers counting opportunities
/// skip; `<day>.dropped` beside the day file holds the drop count, one byte a
/// row.
#[derive(Debug, Serialize)]
struct DayFullMarker {
    ts: String,
    event: &'static str,
    day_cap_bytes: u64,
}

/// Append `row` to its day file under `root`, within the ledger's bounds.
///
/// What: [`append_opportunity_bounded`] with [`OPPORTUNITY_DAY_CAP_BYTES`] and
/// [`OPPORTUNITY_KEEP_DAYS`].
/// Test: `an_opportunity_row_lands_in_its_day_file`.
pub fn append_opportunity(root: &Path, row: &OpportunityRow) -> std::io::Result<OpportunityAppend> {
    append_opportunity_bounded(
        &opportunity_dir_in(root),
        row,
        OPPORTUNITY_DAY_CAP_BYTES,
        OPPORTUNITY_KEEP_DAYS,
    )
}

/// [`append_opportunity`] with the bounds supplied.
///
/// Why: the bounds are only testable at a size a test can write.
/// What: the day file is `<dir>/<first 10 chars of row.ts>.jsonl`. A file at or
/// over `day_cap` drops the row and counts it ([`record_drop`]). Creating a new
/// day file first prunes the oldest days until `keep_days - 1` remain, so the
/// new one makes `keep_days` ([`prune_day_files`], best effort). Other files in
/// `dir` are never touched. The row leaves in one write (see
/// [`write_row_line`]).
/// Test: `the_opportunity_ledger_is_bounded_by_day_cap_and_retention`.
pub fn append_opportunity_bounded(
    dir: &Path,
    row: &OpportunityRow,
    day_cap: u64,
    keep_days: usize,
) -> std::io::Result<OpportunityAppend> {
    append_opportunity_bounded_with(dir, row, day_cap, keep_days, &|p| std::fs::remove_file(p))
}

/// [`append_opportunity_bounded`] with the prune's file removal injected.
///
/// Why: a removal that fails or races another process is only reachable in a
/// test through this seam.
fn append_opportunity_bounded_with(
    dir: &Path,
    row: &OpportunityRow,
    day_cap: u64,
    keep_days: usize,
    remove: &dyn Fn(&Path) -> std::io::Result<()>,
) -> std::io::Result<OpportunityAppend> {
    append_day_line_with(dir, &row.ts, row, day_cap, keep_days, remove)
}

/// Append any serializable `row` to its day file under `dir`, day-capped.
///
/// Why (#11560): the compress-decline file needs the same bound as the
/// opportunity ledger; one helper keeps the two from drifting.
/// What: [`append_opportunity_bounded`]'s rules, with the day taken from `ts`.
/// Test: `the_opportunity_ledger_is_bounded_by_day_cap_and_retention`,
/// `a_full_decline_day_drops_silently`.
pub fn append_day_line<T: Serialize>(
    dir: &Path,
    ts: &str,
    row: &T,
    day_cap: u64,
    keep_days: usize,
) -> std::io::Result<OpportunityAppend> {
    append_day_line_with(dir, ts, row, day_cap, keep_days, &|p| {
        std::fs::remove_file(p)
    })
}

/// Append every row of `rows` to the day file of `ts`, in one write, or none.
///
/// Why: #14808 — the turns ledger writes a turn as several rows; a cap check
/// per row could store part of a turn.
/// What: [`append_day_line`]'s rules, checked once for the whole batch: a day
/// at its cap drops the batch and counts one drop; otherwise all rows leave in
/// one buffer, so the batch may pass the cap by its own size, as one row can.
/// The write holds an exclusive lock on the day file (`lock_day_file`); a
/// file another writer keeps locked past [`DAY_FILE_LOCK_WAIT`] is an error and
/// nothing is written. A write that fails partway cuts the file back to its
/// length before the batch (`write_batch`), so a retry of the same rows never
/// counts them twice.
/// Test: `a_full_day_drops_every_row_of_a_turn`,
/// `a_failed_batch_write_leaves_no_partial_rows_and_a_retry_writes_them_once`,
/// `a_day_file_locked_by_another_writer_is_never_written`.
pub fn append_day_lines<T: Serialize>(
    dir: &Path,
    ts: &str,
    rows: &[T],
    day_cap: u64,
    keep_days: usize,
) -> std::io::Result<OpportunityAppend> {
    append_day_lines_with(
        dir,
        ts,
        rows,
        day_cap,
        keep_days,
        &|p| std::fs::remove_file(p),
        &write_chunk,
    )
}

/// One `write` of a batch's remaining bytes; a parameter so a test can fail it.
// #14808: `+ 'a`, so a test closure borrowing a local coerces (default is 'static).
type WriteChunk<'a> = dyn Fn(&mut std::fs::File, &[u8]) -> std::io::Result<usize> + 'a;

/// Longest a writer waits for another writer's lock on a day file.
///
/// Why: #14808 — writers hold the lock only for one append, so a longer wait
/// means a stuck holder; the hook then reports the row as not written.
pub const DAY_FILE_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// Take the exclusive lock on `file`, waiting at most [`DAY_FILE_LOCK_WAIT`].
///
/// Why: #14808 — the length noted before a batch, the batch and its cut-back
/// must see no other writer's append in between.
/// What: `File::try_lock` (std, stable since 1.89) every 10 ms until the wait
/// runs out, then an `ErrorKind::WouldBlock` error; any other lock error is
/// returned as it is. The lock is advisory: it orders writers that take it.
/// Test: `a_day_file_locked_by_another_writer_is_never_written`.
fn lock_day_file(file: &std::fs::File) -> std::io::Result<()> {
    let deadline = std::time::Instant::now() + DAY_FILE_LOCK_WAIT;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(()),
            Err(std::fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WouldBlock,
                    "day file is locked by another writer",
                ));
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(e),
        }
    }
}

/// The real [`WriteChunk`]: one `write(2)` on the append-mode file.
fn write_chunk(file: &mut std::fs::File, buf: &[u8]) -> std::io::Result<usize> {
    use std::io::Write as _;
    file.write(buf)
}

fn append_day_line_with<T: Serialize>(
    dir: &Path,
    ts: &str,
    row: &T,
    day_cap: u64,
    keep_days: usize,
    remove: &dyn Fn(&Path) -> std::io::Result<()>,
) -> std::io::Result<OpportunityAppend> {
    append_day_lines_with(
        dir,
        ts,
        std::slice::from_ref(row),
        day_cap,
        keep_days,
        remove,
        &write_chunk,
    )
}

fn append_day_lines_with<T: Serialize>(
    dir: &Path,
    ts: &str,
    rows: &[T],
    day_cap: u64,
    keep_days: usize,
    remove: &dyn Fn(&Path) -> std::io::Result<()>,
    write: &WriteChunk<'_>,
) -> std::io::Result<OpportunityAppend> {
    let day = ts.get(..10).filter(|d| is_day(d)).unwrap_or("unknown-day");
    let path = dir.join(format!("{day}.jsonl"));
    crate::core::home_write_fence::check(&path); // #8545
    match std::fs::metadata(&path) {
        // #10981 round 2: a dropped row is counted, never silent.
        Ok(meta) if meta.len() >= day_cap => return record_drop(dir, day, &path, day_cap),
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(dir)?;
            // #10981 round 2: best effort — never costs the row.
            prune_day_files(dir, keep_days.saturating_sub(1), remove);
        }
        Err(e) => return Err(e),
    }
    // #14808: serialize the whole batch first, so a bad row writes nothing.
    let mut batch = Vec::new();
    for row in rows {
        write_row_line(&mut batch, row)?;
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)?;
    // #14808: no write without the lock; it spans the length, the batch and any cut.
    lock_day_file(&file)?;
    // #14808: a failed write never leaves part of a turn behind.
    let written = write_batch(&mut file, &batch, write);
    if let Err(e) = file.unlock() {
        // Closing the file below releases the lock as well.
        tracing::warn!(error = %e, path = %path.display(), "#14808: day file not unlocked");
    }
    written?;
    Ok(OpportunityAppend::Written)
}

/// Write all of `batch` to `file`; on failure, remove the part that landed.
///
/// Why: #14808 — a batch is a whole turn. A write that fails partway used to
/// leave its first rows on disk while the caller saw an error and kept its
/// fold offset, so the next stop wrote those rows a second time.
/// What: notes the file length, then writes in a loop (retrying
/// `Interrupted`). On an error, or a write of zero bytes, it cuts the file back
/// to the noted length with `set_len`. The caller holds the day file's lock,
/// so no locking writer appends in between; the cut still runs only when the
/// file is exactly that length plus the bytes this batch wrote. Best effort:
/// the returned error says whether the part was removed.
/// Test: `a_failed_batch_write_leaves_no_partial_rows_and_a_retry_writes_them_once`.
fn write_batch(
    file: &mut std::fs::File,
    batch: &[u8],
    write: &WriteChunk<'_>,
) -> std::io::Result<()> {
    let before = file.metadata()?.len();
    let mut done = 0;
    while let Some(rest) = batch.get(done..).filter(|rest| !rest.is_empty()) {
        match write(&mut *file, rest) {
            Ok(0) => {
                let error = std::io::Error::from(std::io::ErrorKind::WriteZero);
                return Err(undo_partial(file, before, done, error));
            }
            Ok(n) => done += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(undo_partial(file, before, done, e)),
        }
    }
    Ok(())
}

/// Cut `file` back to `before` after a failed batch, and say so in the error.
fn undo_partial(
    file: &std::fs::File,
    before: u64,
    done: usize,
    error: std::io::Error,
) -> std::io::Error {
    if done == 0 {
        return error;
    }
    let landed = before + done as u64;
    let outcome = match file.metadata().map(|meta| meta.len()) {
        Ok(len) if len == landed => match file.set_len(before) {
            Ok(()) => format!("partial batch of {done} byte(s) removed"),
            Err(e) => format!("partial batch of {done} byte(s) left: {e}"),
        },
        Ok(len) => {
            format!("partial batch of {done} byte(s) left: the file is {len} bytes, not {landed}")
        }
        Err(e) => format!("partial batch of {done} byte(s) left: {e}"),
    };
    std::io::Error::new(error.kind(), format!("{error}; {outcome}"))
}

/// Count one dropped row for `day`; the day's first drop also writes the sentinel.
///
/// Why (#10981 round 2): a silent drop makes a full day read as a quiet one.
/// What: appends one byte to `<dir>/<day>.dropped` (up to
/// [`OPPORTUNITY_DROP_COUNTER_CAP_BYTES`]). `O_APPEND` keeps concurrent hook
/// processes from losing a count. The process that creates the counter — the
/// day's first drop — appends one [`DayFullMarker`] to the day file.
/// Test: `hitting_the_day_cap_writes_one_sentinel_and_counts_the_rest`,
/// `a_full_day_counts_drops_across_hook_processes`.
fn record_drop(
    dir: &Path,
    day: &str,
    day_file: &Path,
    day_cap: u64,
) -> std::io::Result<OpportunityAppend> {
    use std::io::Write;
    let counter_path = dir.join(format!("{day}.dropped"));
    crate::core::home_write_fence::check(&counter_path); // #8545
    let open = |create_new| {
        std::fs::OpenOptions::new()
            .append(true)
            .create_new(create_new)
            .open(&counter_path)
    };
    let (mut counter, first) = match open(true) {
        Ok(file) => (file, true),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (open(false)?, false),
        Err(e) => return Err(e),
    };
    if counter.metadata()?.len() < OPPORTUNITY_DROP_COUNTER_CAP_BYTES {
        counter.write_all(b".")?;
    }
    if !first {
        return Ok(OpportunityAppend::DayFull);
    }
    let marker = DayFullMarker {
        ts: crate::core::savings::now_ts(),
        event: "day_full",
        day_cap_bytes: day_cap,
    };
    let mut day_out = std::fs::OpenOptions::new().append(true).open(day_file)?;
    write_row_line(&mut day_out, &marker)?;
    Ok(OpportunityAppend::DayFullMarked)
}

/// [`prune_day_files`] with real removal, for a day-file ledger that creates
/// its own day file (the issue-scan log creates it 0600 before appending).
///
/// Test: `old_issue_scan_day_files_are_pruned`.
pub fn prune_day_files_in(dir: &Path, keep: usize) {
    prune_day_files(dir, keep, &|p| std::fs::remove_file(p));
}

/// Delete every file of the oldest days in `dir` until at most `keep` days remain.
///
/// Why (#10981 round 2): retention is housekeeping, so it must never cost the
/// row being appended.
/// What: a day is any `YYYY-MM-DD` with a `.jsonl` or `.dropped` file; both
/// leave together. A file already gone (another hook pruned it) is ignored;
/// any other failure, including an unreadable `dir`, is a warning.
/// Test: `a_prune_that_cannot_delete_an_old_day_still_appends`,
/// `a_prune_that_races_a_vanished_file_still_appends`,
/// `drop_counters_are_pruned_with_their_day_files`.
fn prune_day_files(dir: &Path, keep: usize, remove: &dyn Fn(&Path) -> std::io::Result<()>) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => {
            tracing::warn!(dir = %dir.display(), error = %e, "opportunity ledger: prune skipped");
            return;
        }
    };
    let files: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let name = path.file_name()?.to_str()?;
            let day = name
                .strip_suffix(".jsonl")
                .or_else(|| name.strip_suffix(".dropped"))?;
            is_day(day).then(|| (day.to_string(), path.clone()))
        })
        .collect();
    let mut days: Vec<&str> = files.iter().map(|(day, _)| day.as_str()).collect();
    days.sort_unstable();
    days.dedup();
    let excess = days.len().saturating_sub(keep);
    let old: std::collections::HashSet<&str> = days[..excess].iter().copied().collect();
    for (day, path) in &files {
        if !old.contains(day.as_str()) {
            continue;
        }
        match remove(path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => tracing::warn!(
                file = %path.display(),
                error = %e,
                "opportunity ledger: could not prune an old day"
            ),
        }
    }
}

/// Whether `s` is shaped `YYYY-MM-DD`.
// #12897: crate-visible so the turn ledger reader names day files the same way.
pub(crate) fn is_day(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b.iter().enumerate().all(|(i, c)| match i {
            4 | 7 => *c == b'-',
            _ => c.is_ascii_digit(),
        })
}

/// A `compress` savings row tagged with the Bash command it compressed.
///
/// Why (#10973): the per-tool breakdown the issue asks for needs the tool on
/// the row; flattening keeps every existing reader's [`SavingsRow`] parse.
#[derive(Debug, Serialize)]
pub struct TaggedSavingsRow<'a> {
    /// The saving itself, unchanged.
    #[serde(flatten)]
    pub row: &'a SavingsRow,
    /// [`TOOL_TYPE_BASH`] for a `compress` row.
    pub tool_type: &'a str,
    /// The `tm compress --tool` value, e.g. `git diff`.
    pub tool_name: &'a str,
    /// #11034: the subagent that made the call, or `main`; omitted when the
    /// writer cannot know it, which reads as unknown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// #11507: the chain's sanitised shape (`cd ; git diff && cargo test`),
    /// for a row one step of a chained call wrote; additive, omitted otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chain_shape: Option<&'a str>,
    /// #11507: how many steps that chain has; omitted outside a chain.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub steps: Option<usize>,
}

/// Programs whose second word is a subcommand verb, never an argument (#11563).
const VERB_PROGRAMS: &[&str] = &[
    "git", "cargo", "gh", "npm", "pnpm", "yarn", "go", "docker", "kubectl", "uv", "tm",
];

/// The `tool_name` a savings or opportunity ledger row may store (#11563).
///
/// Why: the dispatch key is `<program> <second token>`, so `ls <path>` or
/// `grep -n <pattern>` put a path or a search pattern in local ledgers that
/// `tm savings status`, doctor and bug reports read.
/// What: the first word's basename, plus the second word only when the program
/// is in [`VERB_PROGRAMS`] and the word is verb-shaped (lowercase ASCII letter
/// first, then letters, digits or `-`). A one-word name (`Read`, `mcp__a__b`)
/// is returned unchanged. Applied at write time only; old rows stay as written.
/// Test: `ledger_tool_name_keeps_verbs_and_drops_paths_and_patterns`,
/// `a_compress_row_never_stores_a_path_or_pattern`.
pub fn ledger_tool_name(tool_name: &str) -> String {
    let mut words = tool_name.split_whitespace();
    let Some(first) = words.next() else {
        return String::new();
    };
    let program = first.rsplit('/').next().unwrap_or(first);
    let verb_shaped = |w: &str| {
        w.starts_with(|c: char| c.is_ascii_lowercase())
            && w.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    };
    match words.next() {
        Some(verb) if VERB_PROGRAMS.contains(&program) && verb_shaped(verb) => {
            format!("{program} {verb}")
        }
        _ => program.to_string(),
    }
}

/// The category a Claude Code tool name belongs to.
///
/// What: `mcp` for `mcp__<server>__<tool>`; `subagent` for `Agent`/`Task` and
/// for a `SubagentStop`; `bash` for `Bash`; otherwise the name lowercased
/// (`read`, `grep`, `webfetch`, …).
/// Test: `tool_type_of_names_each_category`.
pub fn tool_type_of(tool_name: &str) -> String {
    match tool_name {
        name if name.starts_with("mcp__") => "mcp".to_string(),
        "Agent" | "Task" | "SubagentStop" => "subagent".to_string(),
        "Bash" => TOOL_TYPE_BASH.to_string(),
        name => name.to_ascii_lowercase(),
    }
}

#[cfg(test)]
#[path = "savings_opportunity_tests.rs"]
mod tests;
