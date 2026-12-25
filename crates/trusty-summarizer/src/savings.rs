//! The savings rows of one `open` call, handed to `tm savings record`.
//!
//! Why: `tm savings status` counts what the reader saves, net of what its
//! summaries cost (#13629). tm is the only ledger writer, and this crate must
//! work the same on a machine with no tm, a broken tm or one that hangs.
//!
//! What: `open` measures a [`ReadRow`] and, when it built a summary, a
//! [`BuildRow`]. After the answer is printed, [`Rows::emit`] starts this
//! executable again as a detached recorder (`record-savings`, hidden) and
//! does not wait. The recorder ([`Rows::record`]) runs `tm savings record`
//! once per row, with no shell and no inherited pipe, and kills tm's process
//! group after [`TM_TIMEOUT`]. A row tm did not take is one line in the
//! failure log beside the usage log; no `tm` on `PATH`, or no calling
//! session, records nothing and starts nothing. Rows hold numbers and opaque
//! ids only, never a path, title or text.
//!
//! The read price is not passed: the reader does not know the session's
//! model, so tm has to price the row from the session id.
//!
//! Test: `tests/savings.rs`.

use std::ffi::OsStr;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::cache::content_hash;
use crate::open::{Form, ReadResult};
use crate::record::{CacheStatus, StageStats, SummaryRecord};
use crate::tokens::estimate_tokens;

/// The Claude Code session id; the ledger folds and prices rows by it.
pub const SESSION_ENV: &str = "CLAUDE_CODE_SESSION_ID";

/// How long one `tm savings record` may run before its process group is
/// killed. The recorder runs at most two, one after the other.
pub const TM_TIMEOUT: Duration = Duration::from_secs(5);

/// The hidden subcommand that runs [`Rows::record`].
pub const RECORD_COMMAND: &str = "record-savings";

const POLL: Duration = Duration::from_millis(20);

/// The longest id `tm savings record` accepts.
const MAX_ID_LEN: usize = 128;

/// One read an agent received.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReadRow {
    /// Unique across processes and restarts: tm drops a repeated id.
    pub read_id: String,
    /// The document's content hash.
    pub doc_version: String,
    /// The form returned.
    pub form: Form,
    /// Estimated tokens of the whole document.
    pub full_tokens: u64,
    /// Estimated tokens the reader returned.
    pub returned_tokens: u64,
}

impl ReadRow {
    /// The row for `result`, whose printed JSON is `printed`.
    ///
    /// What: a full read returned the document, so both counts are its
    /// `tokens_est` and it saves zero. Any other form returned `printed`,
    /// counted whole; that can exceed the document, which is a loss. `None`
    /// for a result with no hash or token count (`reader_unavailable`).
    /// Test: `a_full_read_is_a_pass_through_and_other_forms_count_what_was_printed`.
    pub fn new(result: &ReadResult, printed: &str) -> Option<Self> {
        if result.form == Form::ReaderUnavailable {
            return None;
        }
        let full = result.tokens_est? as u64;
        Some(ReadRow {
            read_id: new_read_id(),
            doc_version: result.hash.clone()?,
            form: result.form,
            full_tokens: full,
            returned_tokens: match result.form {
                Form::Full => full,
                _ => estimate_tokens(printed) as u64,
            },
        })
    }
}

/// The model usage of one summary build.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BuildRow {
    /// The document's content hash: tm writes one build per value.
    pub doc_version: String,
    /// Model input tokens, summary and classifier calls together.
    pub input_tokens: u64,
    /// Model output tokens.
    pub output_tokens: u64,
    /// Cost in US dollars; `None` when the tokens or the cost are unknown.
    pub cost_usd: Option<f64>,
}

impl BuildRow {
    /// The row for a summary built in this call; `None` for one served from
    /// the cache (another call built it and recorded it).
    ///
    /// Test: `a_build_with_an_unknown_figure_has_no_cost`,
    /// `a_cache_hit_records_no_second_build_row`.
    pub fn new(record: &SummaryRecord) -> Option<Self> {
        if record.cache == CacheStatus::Hit {
            return None;
        }
        let stages = &record.stages;
        Some(BuildRow {
            doc_version: record.hash.clone(),
            input_tokens: stages.iter().map(|s| s.tokens_in).sum(),
            output_tokens: stages.iter().map(|s| s.tokens_out).sum(),
            cost_usd: stages.iter().map(stage_cost).sum(),
        })
    }
}

/// A stage's cost, `None` when it is unknown.
///
/// What: a billable call that reports no token count reads as zero tokens,
/// and configured prices then give zero dollars; both are unknown here.
fn stage_cost(s: &StageStats) -> Option<f64> {
    let uncounted = s.cost_source != "none" && (s.tokens_in == 0 || s.tokens_out == 0);
    s.cost_usd
        .filter(|c| !uncounted && c.is_finite() && *c >= 0.0)
}

/// The rows of one `open` call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Rows {
    /// The calling session.
    pub session_id: String,
    /// The summary build, when this call made one.
    pub build: Option<BuildRow>,
    /// The read, when a caller received one.
    pub read: Option<ReadRow>,
}

impl Rows {
    /// Hands the rows to a detached recorder; never waits and never fails.
    ///
    /// Why: a caller waits for this process to exit and for its pipes to
    /// close, so tm may not run under either (#13629).
    /// What: nothing to record, or no executable `tm` on `PATH`, starts
    /// nothing. Otherwise the recorder gets its own process group and no
    /// stdin, stdout or stderr. One that does not start is a logged failure.
    /// Test: `with_no_tm_the_read_works_and_records_nothing`,
    /// `a_hanging_tm_does_not_delay_the_read_and_is_killed`.
    pub fn emit(&self) {
        if (self.build.is_none() && self.read.is_none()) || find_tm().is_none() {
            return;
        }
        let started = std::env::current_exe().and_then(|exe| {
            let rows = serde_json::to_string(self).map_err(io::Error::other)?;
            detached(Command::new(exe).arg(RECORD_COMMAND).arg(rows)).spawn()
        });
        if started.is_err() {
            log_failure("rows", "recorder_not_started");
        }
    }

    /// The recorder's body: one bounded `tm savings record` per row.
    ///
    /// What: each failure is one failure-log line, and does not stop the
    /// other row. A build with an unknown cost is logged, not sent: tm needs
    /// a cost and none may be invented.
    /// Test: `a_failing_tm_changes_nothing_and_leaves_one_log_line_per_row`,
    /// `a_build_of_unknown_cost_is_logged_and_not_recorded`.
    pub fn record(&self) {
        let Some(tm) = find_tm() else { return };
        if let Some(b) = &self.build {
            match self.build_args(b) {
                Some(args) => run_logged(&tm, "build", &args),
                None => log_failure("build", "cost_unknown"),
            }
        }
        if let Some(r) = &self.read {
            run_logged(&tm, "read", &self.read_args(r));
        }
    }

    // `--flag=value`: a value starting with `-` is never read as a flag.
    fn read_args(&self, r: &ReadRow) -> Vec<String> {
        vec![
            format!("--session-id={}", self.session_id),
            format!("--read-id={}", r.read_id),
            format!("--doc-version={}", r.doc_version),
            format!("--form={}", form_name(r.form)),
            format!("--full-tokens={}", r.full_tokens),
            format!("--returned-tokens={}", r.returned_tokens),
            "--estimated".into(),
        ]
    }

    fn build_args(&self, b: &BuildRow) -> Option<Vec<String>> {
        Some(vec![
            format!("--session-id={}", self.session_id),
            format!("--doc-version={}", b.doc_version),
            format!("--input-tokens={}", b.input_tokens),
            format!("--output-tokens={}", b.output_tokens),
            format!("--cost-usd={}", b.cost_usd?),
        ])
    }
}

/// Emits the rows of one `open` call, when a session made it.
///
/// What: `received` is the answer and its printed JSON, `None` when no caller
/// got it (a closed stdout, a background build): it saved nothing, but its
/// build still cost.
/// Test: `a_background_build_records_its_build_and_no_read`,
/// `with_no_session_nothing_is_recorded`.
pub fn emit_open(build: Option<BuildRow>, received: Option<(&ReadResult, &str)>) {
    let Some(session_id) = calling_session() else {
        return;
    };
    let read = received.and_then(|(result, printed)| ReadRow::new(result, printed));
    Rows {
        session_id,
        build,
        read,
    }
    .emit();
}

/// The form's name on the ledger, the same as in the read's JSON.
fn form_name(form: Form) -> &'static str {
    match form {
        Form::Full => "full",
        Form::Summary => "summary",
        Form::Outline => "outline",
        Form::NotReady => "not_ready",
        Form::ReaderUnavailable => "reader_unavailable",
    }
}

/// The calling session's id, when there is one tm accepts.
///
/// What: [`SESSION_ENV`]; `None` when unset or not 1-128 of
/// `A-Za-z0-9-_.:`. A call with no session (a person at a terminal, a
/// benchmark, another client) records nothing: no id is made up.
/// Test: `with_no_session_nothing_is_recorded`.
pub fn calling_session() -> Option<String> {
    let id = std::env::var(SESSION_ENV).ok()?;
    let opaque = |b: u8| b.is_ascii_alphanumeric() || b"-_.:".contains(&b);
    (!id.is_empty() && id.len() <= MAX_ID_LEN && id.bytes().all(opaque)).then_some(id)
}

/// An id no other read has, in any process: 128 bits of a digest over the
/// operating system's randomness, the clock and the process id.
///
/// Why: tm writes a read once per id across all sessions, so a per-process
/// counter would drop later reads as repeats.
/// Test: `read_ids_differ_across_processes`.
fn new_read_id() -> String {
    use std::hash::{BuildHasher, RandomState};
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    // Each `RandomState` is keyed from the operating system's randomness.
    let random = [(); 2].map(|()| RandomState::new().hash_one(now));
    let digest = content_hash(format!("{random:?} {now:?} {}", std::process::id()).as_bytes());
    let hex = digest.trim_start_matches("sha256:");
    format!("r-{}", &hex[..32])
}

/// The first executable file named `tm` in an absolute `PATH` directory.
fn find_tm() -> Option<PathBuf> {
    find_in(&std::env::var_os("PATH")?)
}

fn find_in(path: &OsStr) -> Option<PathBuf> {
    std::env::split_paths(path)
        .filter(|d| d.is_absolute())
        .map(|d| d.join("tm"))
        .find(|p| {
            p.metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

/// `cmd` in its own process group, holding none of this process's pipes.
fn detached(cmd: &mut Command) -> &mut Command {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
}

/// Runs `tm savings record <kind> <args>`; a failure is one log line.
fn run_logged(tm: &Path, kind: &str, args: &[String]) {
    let mut cmd = Command::new(tm);
    cmd.args(["savings", "record", kind]).args(args);
    if let Err(why) = run_bounded(&mut cmd, TM_TIMEOUT) {
        log_failure(kind, &why);
    }
}

/// Runs `cmd` to its exit, or kills its process group at `limit`.
///
/// Errors: `not_started`, `timeout`, `exit <code>` or `signal`; never the
/// command's output, which is discarded.
/// Test: `a_hanging_tm_does_not_delay_the_read_and_is_killed`.
fn run_bounded(cmd: &mut Command, limit: Duration) -> Result<(), String> {
    let mut child = detached(cmd).spawn().map_err(|_| "not_started")?;
    let deadline = Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => {
                return Err(match status.code() {
                    Some(code) => format!("exit {code}"),
                    None => "signal".into(),
                });
            }
            Ok(None) if Instant::now() < deadline => std::thread::sleep(POLL),
            // The deadline, or a wait that failed.
            _ => break,
        }
    }
    if let Ok(pgid) = libc::pid_t::try_from(child.id()) {
        // SAFETY: a plain syscall. The child leads the group and is not yet
        // reaped, so the group id cannot have been reused.
        unsafe { libc::kill(-pgid, libc::SIGKILL) };
    }
    let _ = child.wait();
    Err("timeout".into())
}

/// Appends one line to `savings-failures.jsonl` beside the usage log.
///
/// Why: the recorder has no terminal, and a lost row must leave a trace
/// (#13629). A log that cannot be written is dropped: savings never fail a
/// read.
fn log_failure(row: &str, reason: &str) {
    let line = serde_json::json!({
        "ts": crate::trial::utc_now(),
        "row": row,
        "reason": reason,
        "tool_version": env!("CARGO_PKG_VERSION"),
    });
    if let Ok(usage) = crate::usage::usage_log_path() {
        let log = usage.with_file_name("savings-failures.jsonl");
        let _ = crate::logfile::append_line(&log, line.to_string().as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{Cost, Usage};
    use crate::record::{BackendsUsed, ClassResult, Stage};

    fn built(usage: Usage, cache: CacheStatus) -> SummaryRecord {
        SummaryRecord {
            path: "/a.md".into(),
            hash: "sha256:00".into(),
            bytes: 1,
            lines: 1,
            text_chars: 1,
            tokens_est: 1,
            format: "markdown".into(),
            class: ClassResult::NoClassifierConfigured,
            summary: "s".into(),
            outline: Vec::new(),
            backends: BackendsUsed {
                converter: "direct".into(),
                summary: "b".into(),
                classifier: "none".into(),
            },
            cache,
            stages: vec![
                StageStats::timed(Stage::Read, Duration::ZERO),
                StageStats::with_usage(Stage::Summarize, Duration::ZERO, usage),
            ],
        }
    }

    fn usage(tokens_in: u64, tokens_out: u64, cost: Cost) -> Usage {
        Usage {
            tokens_in,
            tokens_out,
            cost,
            ..Usage::default()
        }
    }

    #[test]
    fn a_build_with_an_unknown_figure_has_no_cost() {
        let row = |u| BuildRow::new(&built(u, CacheStatus::Miss)).unwrap();
        let priced = row(usage(900, 100, Cost::Provider(0.01)));
        assert_eq!((priced.input_tokens, priced.output_tokens), (900, 100));
        assert_eq!(priced.cost_usd, Some(0.01));
        // A local backend runs no billable model: zero is its real cost.
        assert_eq!(row(Usage::default()).cost_usd, Some(0.0));
        assert_eq!(row(usage(900, 100, Cost::Unknown)).cost_usd, None);
        // No usage block, priced from the config: zero dollars is not known.
        let uncounted = usage(0, 0, Cost::ConfiguredPrices(0.0));
        assert_eq!(row(uncounted).cost_usd, None);
        let hit = built(usage(1, 1, Cost::None), CacheStatus::Hit);
        assert_eq!(BuildRow::new(&hit), None);
    }

    #[test]
    fn a_full_read_is_a_pass_through_and_other_forms_count_what_was_printed() {
        let mut r = ReadResult::reader_unavailable("/a", "k", "m");
        assert_eq!(ReadRow::new(&r, "{}"), None);
        r.form = Form::Full;
        r.hash = Some("sha256:00".into());
        r.tokens_est = Some(3);
        let printed = "one two three four five six";
        let full = ReadRow::new(&r, printed).unwrap();
        assert_eq!((full.full_tokens, full.returned_tokens), (3, 3));
        r.form = Form::Outline;
        let loss = ReadRow::new(&r, printed).unwrap();
        assert_eq!(loss.returned_tokens, estimate_tokens(printed) as u64);
        assert!(loss.returned_tokens > loss.full_tokens);
    }
}
