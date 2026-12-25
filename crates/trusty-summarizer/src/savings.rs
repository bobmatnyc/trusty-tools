//! The savings rows of one call, handed to `tm savings record`.
//!
//! Why: `tm savings status` counts what the reader saves, net of what its
//! summaries cost (#13629). tm is the only ledger writer, and this crate must
//! work the same on a machine with no tm, a broken tm or one that hangs.
//!
//! What: for one session and one document version (content hash), the rows
//! add up to one full read minus every answer the session got. `open` sends a
//! [`ReadRow`] with the full read as its baseline, and a [`BuildRow`] when it
//! built a summary. `read`, `find` and `summarize` send a row with no
//! baseline. The baseline row's id is made from the session and the document
//! version, so tm's once-per-id guard keeps the first and answers a later one
//! "already recorded"; the recorder then sends that answer as a cost alone.
//! tm's locked ledger is the only state: this crate keeps none, and two
//! concurrent reads cannot both take the baseline. Any reply but
//! [`TM_RECORDED`] also sends the cost alone, so doubt lowers the net.
//!
//! After the answer is printed, [`Rows::emit`] starts this
//! executable again as a detached recorder (`record-savings`, hidden) and
//! does not wait. The recorder ([`Rows::record`]) runs `tm savings record`
//! with no shell and none of the reader's pipes, and kills tm's process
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
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::cache::content_hash;
use crate::open::{Form, ReadResult};
use crate::record::{CacheStatus, FileRecord, StageStats, SummaryRecord};
use crate::tokens::estimate_tokens;

/// The Claude Code session id; the ledger folds and prices rows by it.
pub const SESSION_ENV: &str = "CLAUDE_CODE_SESSION_ID";

/// How long one `tm savings record` may run before its process group is
/// killed. The recorder runs at most three, one after the other.
pub const TM_TIMEOUT: Duration = Duration::from_secs(5);

/// The hidden subcommand that runs [`Rows::record`].
pub const RECORD_COMMAND: &str = "record-savings";

/// What `tm savings record` prints when it wrote the row.
const TM_RECORDED: &str = "recorded";

const POLL: Duration = Duration::from_millis(20);

/// The longest id `tm savings record` accepts.
const MAX_ID_LEN: usize = 128;

/// One answer an agent received.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReadRow {
    /// The document's content hash.
    pub doc_version: String,
    /// The form returned, as tm names it.
    pub form: String,
    /// The baseline: estimated tokens of the whole document, or 0 for an
    /// answer that only costs.
    pub full_tokens: u64,
    /// Estimated tokens the caller received.
    pub returned_tokens: u64,
}

impl ReadRow {
    /// The row for the `open` answer `result`, whose printed JSON is `printed`.
    ///
    /// What: a full read returned the document, so both counts are its
    /// `tokens_est` and it saves zero. Any other form returned `printed`,
    /// counted whole; that can exceed the document, which is a loss. An
    /// answer not `delivered` whole costs its tokens and takes no baseline:
    /// how much the caller got is not known. `None` for a result with no hash
    /// or token count (`reader_unavailable`).
    /// Test: `a_full_read_is_a_pass_through_and_other_forms_count_what_was_printed`.
    pub fn open(result: &ReadResult, printed: &str, delivered: bool) -> Option<Self> {
        let form = form_name(result.form)?;
        let full = result.tokens_est? as u64;
        Some(ReadRow {
            doc_version: result.hash.clone()?,
            form: form.into(),
            full_tokens: if delivered { full } else { 0 },
            returned_tokens: match result.form {
                Form::Full => full,
                _ => estimate_tokens(printed) as u64,
            },
        })
    }

    /// The row for `read` or `find` output `printed`: a cost, no baseline.
    ///
    /// Test: `summary_then_passages_net_one_baseline_minus_every_answer`,
    /// `a_passage_with_no_open_only_costs`.
    pub fn passage(doc_version: String, printed: &str) -> Self {
        ReadRow {
            doc_version,
            form: "passage".into(),
            full_tokens: 0,
            returned_tokens: estimate_tokens(printed) as u64,
        }
    }
}

/// What one `summarize` call printed: one cost row for the whole batch.
///
/// Why: a session that opened a document and then summarized it received
/// both, so the net must fall by both. One row keeps a large batch to one tm
/// call.
/// Test: `summarize_output_is_a_cost`.
#[derive(Debug, Default)]
pub struct Printed {
    tokens: u64,
    versions: Vec<String>,
}

impl Printed {
    /// Counts the printed text of `record`; an error record has no version
    /// and is not counted.
    pub fn add(&mut self, record: &FileRecord, printed: &str) {
        if let FileRecord::Ok(r) = record {
            self.tokens += estimate_tokens(printed) as u64;
            self.versions.push(r.hash.clone());
        }
    }

    /// The row, `None` when nothing was printed. One document gives its own
    /// version, several the digest of theirs.
    pub fn row(mut self) -> Option<ReadRow> {
        let doc_version = match self.versions.len() {
            0 => return None,
            1 => self.versions.remove(0),
            _ => content_hash(self.versions.join(" ").as_bytes()),
        };
        Some(ReadRow {
            doc_version,
            form: "summary".into(),
            full_tokens: 0,
            returned_tokens: self.tokens,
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

/// The rows of one call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Rows {
    /// The calling session.
    pub session_id: String,
    /// The summary build, when this call made one.
    pub build: Option<BuildRow>,
    /// The answer, when a caller received one.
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

    /// The recorder's body: bounded `tm savings record` calls.
    ///
    /// What: each failure is one failure-log line, and does not stop the
    /// other row. A build with an unknown cost is logged, not sent: tm needs
    /// a cost and none may be invented. A read tm did not confirm as newly
    /// written (another answer holds the baseline, or tm failed) is sent
    /// again as a cost alone, under a new id.
    /// Test: `a_failing_tm_changes_nothing_and_leaves_one_log_line_per_call`,
    /// `not_ready_then_summary_is_one_baseline`,
    /// `an_unknown_reply_from_tm_only_lowers_the_net`,
    /// `a_build_of_unknown_cost_is_logged_and_not_recorded`.
    pub fn record(&self) {
        let Some(tm) = find_tm() else { return };
        if let Some(b) = &self.build {
            match self.build_args(b) {
                Some(args) => {
                    run_logged(&tm, "build", &args);
                }
                None => log_failure("build", "cost_unknown"),
            }
        }
        if let Some(r) = &self.read {
            let baseline = r.full_tokens > 0
                && run_logged(&tm, "read", &self.read_args(r, &self.baseline_id(r)));
            if !baseline {
                let cost = ReadRow {
                    full_tokens: 0,
                    ..r.clone()
                };
                run_logged(&tm, "read", &self.read_args(&cost, &new_read_id()));
            }
        }
    }

    /// The one read id of this session and document version's baseline.
    fn baseline_id(&self, r: &ReadRow) -> String {
        // Neither id holds a space, so the pair is unambiguous.
        let pair = format!("{} {}", self.session_id, r.doc_version);
        short_id("b", pair.as_bytes())
    }

    // `--flag=value`: a value starting with `-` is never read as a flag.
    fn read_args(&self, r: &ReadRow, read_id: &str) -> Vec<String> {
        vec![
            format!("--session-id={}", self.session_id),
            format!("--read-id={read_id}"),
            format!("--doc-version={}", r.doc_version),
            format!("--form={}", r.form),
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

/// Emits the rows of one call, when a session made it.
///
/// What: `read` is `None` when no caller got the answer (a background
/// build): it saved nothing, but its build still cost.
/// Test: `a_background_build_records_its_build_and_no_read`,
/// `with_no_session_nothing_is_recorded`.
pub fn emit(build: Option<BuildRow>, read: Option<ReadRow>) {
    let Some(session_id) = calling_session() else {
        return;
    };
    Rows {
        session_id,
        build,
        read,
    }
    .emit();
}

/// The form's name on the ledger, the same as in the read's JSON; `None` for
/// a read that reached no document.
fn form_name(form: Form) -> Option<&'static str> {
    match form {
        Form::Full => Some("full"),
        Form::Summary => Some("summary"),
        Form::Outline => Some("outline"),
        Form::NotReady => Some("not_ready"),
        Form::ReaderUnavailable => None,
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
/// Test: `concurrent_reads_take_one_baseline_and_keep_every_cost`.
fn new_read_id() -> String {
    use std::hash::{BuildHasher, RandomState};
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    // Each `RandomState` is keyed from the operating system's randomness.
    let random = [(); 2].map(|()| RandomState::new().hash_one(now));
    let seed = format!("{random:?} {now:?} {}", std::process::id());
    short_id("r", seed.as_bytes())
}

/// `<prefix>-` and 128 bits of the digest of `seed`.
fn short_id(prefix: &str, seed: &[u8]) -> String {
    let digest = content_hash(seed);
    let hex = digest.trim_start_matches("sha256:");
    format!("{prefix}-{}", &hex[..32])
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

/// Runs `tm savings record <kind> <args>`; whether tm says it wrote the row.
/// A failure is one log line; a row tm already had is neither.
fn run_logged(tm: &Path, kind: &str, args: &[String]) -> bool {
    let mut cmd = Command::new(tm);
    cmd.args(["savings", "record", kind]).args(args);
    match run_bounded(&mut cmd, TM_TIMEOUT) {
        Ok(reply) => reply.lines().any(|l| l.trim() == TM_RECORDED),
        Err(why) => {
            log_failure(kind, &why);
            false
        }
    }
}

/// Runs `cmd` to its exit and returns the start of its stdout, or kills its
/// process group at `limit`.
///
/// Errors: `not_started`, `timeout`, `exit <code>` or `signal`; never the
/// command's output.
/// Test: `a_hanging_tm_does_not_delay_the_read_and_is_killed`.
fn run_bounded(cmd: &mut Command, limit: Duration) -> Result<String, String> {
    let mut child = detached(cmd)
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|_| "not_started")?;
    let deadline = Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => {
                return Ok(child.stdout.take().map(reply).unwrap_or_default());
            }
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

/// What an exited command left in its stdout pipe, at most 1 KiB.
///
/// Why: a process it started may still hold the pipe open, so waiting for the
/// end of the stream could hang (#13629).
/// Test: `a_child_of_tm_that_holds_its_stdout_does_not_block_the_recorder`.
fn reply(mut out: ChildStdout) -> String {
    // SAFETY: plain syscall on a descriptor `out` owns; O_NONBLOCK is the
    // only status flag this read-only pipe needs.
    if unsafe { libc::fcntl(out.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } == -1 {
        return String::new();
    }
    let mut buf = [0; 1024];
    let n = out.read(&mut buf).unwrap_or(0);
    String::from_utf8_lossy(&buf[..n]).into_owned()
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
        assert_eq!(ReadRow::open(&r, "{}", true), None);
        r.form = Form::Full;
        r.hash = Some("sha256:00".into());
        r.tokens_est = Some(3);
        let printed = "one two three four five six";
        let full = ReadRow::open(&r, printed, true).unwrap();
        assert_eq!((full.full_tokens, full.returned_tokens), (3, 3));
        r.form = Form::Outline;
        let loss = ReadRow::open(&r, printed, true).unwrap();
        assert_eq!(loss.returned_tokens, estimate_tokens(printed) as u64);
        assert!(loss.returned_tokens > loss.full_tokens);
        // Cut short: what the caller got is unknown, so no baseline.
        let cut = ReadRow::open(&r, printed, false).unwrap();
        assert_eq!((cut.full_tokens, cut.returned_tokens), (0, 6));
    }
}
