//! The finished scheduled-task turns of an instance, read from `ta`'s thread
//! files (#13112).
//!
//! Why: a `ta plan` run asks the assistant in its own thread file, never in
//! `ask-turns.jsonl`, so the chat page showed no scheduled result. The owner
//! asked to see finished results in the chat; the console reads the thread
//! files itself (option A: no `ta` change).
//! What: [`read_scheduled`] lists `<home>/stores/threads/thr_*.json`, keeps a
//! thread whose origin is `task` and whose key starts `plan_` (#12800: or an
//! `event` thread of a routine check, by [`CheckRuns`]), and serves
//! each `done` turn as a [`Turn`] with `origin: "scheduled"` and `plan`, the
//! id parsed from the thread key ([`plan_id_of`]). Every path is
//! canonicalized and must stay under the instance home and its `stores/`; the
//! file count, each file's size, the bytes read per request and the turns
//! kept are bounded. A skipped file is logged and counted, never fatal.
//! [`merge`] folds the turns into the ask-log tail in time order.
//! Test: `tests::the_thread_fields_match_the_source`,
//! `tests::the_thread_byte_budget_sets_truncated`,
//! `turns_serves_finished_scheduled_turns_with_origin`,
//! `turns_keeps_only_the_newest_limit_scheduled_turns`,
//! `turns_skips_and_counts_a_malformed_thread_file`,
//! `turns_refuses_a_thread_symlink_outside_the_stores` (`tests/assistants_routes.rs`).

use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::VecDeque;
use std::fmt;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::Deserialize;
use tracing::warn;

use super::check_runs::{CheckRuns, turn_of};
use super::plans_cli::valid_plan_id;
use super::turns::{STORES_DIR, Turn, TurnTail, open_nonblocking};

/// The thread directory under `stores/` (`ask/threads.rs` `THREADS_DIR`).
/// Test: `tests::the_thread_fields_match_the_source`.
pub const THREADS_DIR: &str = "threads";

/// The prefix of a plan slot's thread key (`plan/tick.rs` `slot_key`).
/// Test: `tests::the_thread_fields_match_the_source`.
pub const PLAN_KEY_PREFIX: &str = "plan_";

/// The `origin` value a scheduled turn is served with.
pub const SCHEDULED_ORIGIN: &str = "scheduled";

/// The thread origin of a check's turn (`plan/check_tick.rs` `thread_ref`).
/// Test: `tests::the_check_records_match_the_source`.
const CHECK_ORIGIN: &str = "event";

// See #13112: the cap applies before the origin filter, so other threads count against it.
/// Most thread files read per request; the newest by modification time win.
pub const MAX_THREAD_FILES: usize = 500;

/// Most directory entries listed per request.
pub const MAX_THREAD_ENTRIES: usize = 10_000;

/// Largest thread file read: 1 MiB. A larger one is skipped and counted.
pub const MAX_THREAD_BYTES: u64 = 1024 * 1024;

/// Most thread-file bytes read per request: 16 MiB. Reaching it stops the
/// read and sets `truncated`.
pub const MAX_TOTAL_THREAD_BYTES: u64 = 16 * 1024 * 1024;

/// The fields that say whether a thread file is a plan run (`ask/threads.rs`
/// `Thread`). Unknown fields are allowed, so a later `ta` field never hides
/// a turn.
/// Test: `tests::the_thread_fields_match_the_source`.
#[derive(Debug, Deserialize)]
struct ThreadHead {
    origin: String,
    key: String,
}

impl ThreadHead {
    /// A `task` thread keyed `plan_…`, or a check's `event` thread.
    fn is_plan(&self, checks: &CheckRuns) -> bool {
        match self.origin.as_str() {
            "task" => self.key.starts_with(PLAN_KEY_PREFIX),
            // #12800: other events have threads too; the plan store decides.
            CHECK_ORIGIN => checks.title_of(&self.key).is_some(),
            _ => false,
        }
    }
}

/// The rest of a plan thread file the console reads (`ask/threads.rs` `Thread`).
#[derive(Debug, Deserialize)]
struct ThreadFile {
    origin: String,
    key: String,
    created: String,
    turns: Vec<ThreadTurnFile>,
}

/// One turn of a thread file (`ask/threads.rs` `ThreadTurn`).
#[derive(Debug, Deserialize)]
struct ThreadTurnFile {
    text: String,
    at: String,
    reply: Option<String>,
    state: String,
}

/// The finished scheduled turns of one instance.
#[derive(Debug, Default)]
pub struct Scheduled {
    /// The newest `limit` turns, oldest first, by `at` then file name.
    pub turns: Vec<Turn>,
    /// Finished scheduled turns found in the files read.
    pub total: usize,
    /// Plan thread files, or files that do not parse, that could not be used.
    pub skipped: usize,
    /// A file cap or the byte budget stopped the read early.
    pub truncated: bool,
}

/// Why a thread file or directory was skipped; logged as the reason kind.
#[derive(Debug, Clone, Copy)]
enum Skip {
    Outside,
    NotRegular,
    NotDirectory,
    Oversize,
    Parse,
    Io(ErrorKind),
}

impl fmt::Display for Skip {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Outside => f.write_str("path outside the stores"),
            Self::NotRegular => f.write_str("not a regular file"),
            Self::NotDirectory => f.write_str("not a directory"),
            Self::Oversize => f.write_str("oversize"),
            Self::Parse => f.write_str("parse error"),
            Self::Io(kind) => write!(f, "io error: {kind}"),
        }
    }
}

/// What reading one thread file gave.
enum Outcome {
    /// A plan thread.
    Plan(ThreadFile),
    /// A well-formed thread of another origin or key; not served, not counted.
    NotPlan,
    /// The byte budget cannot hold this file; the read stops here.
    Budget,
}

/// The newest `limit` finished scheduled turns under `<home>/stores/threads/`.
///
/// What: [`read_scheduled_within`] with [`MAX_TOTAL_THREAD_BYTES`].
/// Test: `turns_serves_finished_scheduled_turns_with_origin`,
/// `turns_keeps_only_the_newest_limit_scheduled_turns` (`tests/assistants_routes.rs`).
pub fn read_scheduled(home: &Path, limit: usize) -> Scheduled {
    read_scheduled_within(home, limit, MAX_TOTAL_THREAD_BYTES)
}

/// The newest `limit` finished scheduled turns, reading at most `max_bytes`.
///
/// What: a missing home, stores or threads directory is empty. The stores
/// directory must canonicalize under the canonical home, the threads
/// directory under the canonical stores, and each `thr_*.json` file under the
/// canonical threads directory. Files are read newest first by modification
/// time. A file that escapes, is not a regular file, exceeds
/// [`MAX_THREAD_BYTES`], fails to read or does not parse is logged by file
/// name and reason and adds one to `skipped`; a well-formed thread that is
/// no plan's or check's thread is ignored. Of a plan thread, only a
/// `done` turn with a reply is served; `asked_at` is the thread's `created`
/// for its first turn. At most `limit` turns are held at any time. A file the
/// remaining budget cannot hold stops the read and sets `truncated`. #12800:
/// the failures of routine checks come from [`CheckRuns`].
///
/// # Errors
///
/// None: every failure is counted in `skipped`, so the ask log still serves.
/// Test: `tests::the_thread_byte_budget_sets_truncated`,
/// `turns_skips_and_counts_a_malformed_thread_file`,
/// `turns_refuses_a_thread_symlink_outside_the_stores` (`tests/assistants_routes.rs`).
pub(super) fn read_scheduled_within(home: &Path, limit: usize, max_bytes: u64) -> Scheduled {
    let mut out = Scheduled::default();
    // #12800: a check that could not look has no thread, only a store line.
    let mut checks = CheckRuns::read(home, limit, &mut out);
    let failures = std::mem::take(&mut checks.failures);
    let mut kept: Vec<(Turn, String)> = failures.into_iter().map(|t| (t, String::new())).collect();
    let (threads, files) = list_thread_files(home, &mut out).unwrap_or_default();
    let mut budget = max_bytes;
    for path in files {
        let name = file_name(&path);
        match read_thread(&threads, &path, &checks, &mut budget) {
            Ok(Outcome::Plan(thread)) => {
                for turn in finished(thread, &checks) {
                    out.total += 1;
                    kept.push((turn, name.clone()));
                }
                // #13112: hold no more than `limit` turns while reading.
                if kept.len() > limit {
                    kept.sort_by(by_time_then_name);
                    let drop = kept.len() - limit;
                    kept.drain(..drop);
                }
            }
            Ok(Outcome::NotPlan) => {}
            Ok(Outcome::Budget) => {
                warn!(
                    file = %name,
                    max_bytes,
                    "assistants: thread-file byte budget reached; older files not read"
                );
                out.truncated = true;
                break;
            }
            Err(skip) => {
                warn!(file = %name, reason = %skip, "assistants: skipped a thread file");
                out.skipped += 1;
            }
        }
    }
    kept.sort_by(by_time_then_name);
    out.turns = kept.into_iter().map(|(turn, _)| turn).collect();
    out
}

/// The file name of `path`, never the full path.
fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Time order, then file name for ties.
fn by_time_then_name(a: &(Turn, String), b: &(Turn, String)) -> Ordering {
    time_order(&a.0.at, &b.0.at).then_with(|| a.1.cmp(&b.1))
}

/// Log and count a directory that cannot be used.
fn skip_dir(dir: &str, skip: Skip, out: &mut Scheduled) {
    warn!(dir, reason = %skip, "assistants: cannot read the thread directory");
    out.skipped += 1;
}

/// The canonical threads directory and its `thr_*.json` paths, newest first.
fn list_thread_files(home: &Path, out: &mut Scheduled) -> Option<(PathBuf, Vec<PathBuf>)> {
    let home = canonical(home, "home", out)?;
    let stores = canonical(&home.join(STORES_DIR), "stores", out)?;
    // #13112: the stores directory must stay inside the instance home.
    if !stores.starts_with(&home) {
        skip_dir("stores", Skip::Outside, out);
        return None;
    }
    let threads = canonical(&stores.join(THREADS_DIR), "threads", out)?;
    if !threads.starts_with(&stores) {
        skip_dir("threads", Skip::Outside, out);
        return None;
    }
    if !threads.is_dir() {
        skip_dir("threads", Skip::NotDirectory, out);
        return None;
    }
    let entries = match std::fs::read_dir(&threads) {
        Ok(entries) => entries,
        Err(e) => {
            skip_dir("threads", Skip::Io(e.kind()), out);
            return None;
        }
    };
    let mut found: Vec<(SystemTime, PathBuf)> = Vec::new();
    for (n, entry) in entries.enumerate() {
        if n == MAX_THREAD_ENTRIES {
            out.truncated = true;
            break;
        }
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                skip_dir("threads", Skip::Io(e.kind()), out);
                continue;
            }
        };
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !(name.starts_with("thr_") && name.ends_with(".json")) {
            continue;
        }
        let modified = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        found.push((modified, entry.path()));
    }
    // Newest first, so the file cap and the byte budget drop the oldest.
    found.sort_by_key(|a| std::cmp::Reverse(a.0));
    if found.len() > MAX_THREAD_FILES {
        found.truncate(MAX_THREAD_FILES);
        out.truncated = true;
    }
    Some((threads, found.into_iter().map(|(_, p)| p).collect()))
}

/// `path` canonicalized; absence is `None`, any other failure is logged and
/// counted under `label`.
pub(super) fn canonical(path: &Path, label: &str, out: &mut Scheduled) -> Option<PathBuf> {
    match std::fs::canonicalize(path) {
        Ok(path) => Some(path),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => {
            skip_dir(label, Skip::Io(e.kind()), out);
            None
        }
    }
}

/// One thread file, when it stays under `threads`, is a bounded regular file
/// that fits `budget`, and parses.
fn read_thread(
    threads: &Path,
    path: &Path,
    checks: &CheckRuns,
    budget: &mut u64,
) -> Result<Outcome, Skip> {
    // #13112: canonicalize and check the prefix, so no symlink escapes.
    let real = std::fs::canonicalize(path).map_err(|e| Skip::Io(e.kind()))?;
    if !real.starts_with(threads) {
        return Err(Skip::Outside);
    }
    // A FIFO must not hang the open; it then fails the regular-file check.
    let file = open_nonblocking(&real).map_err(|e| Skip::Io(e.kind()))?;
    let meta = file.metadata().map_err(|e| Skip::Io(e.kind()))?;
    if !meta.is_file() {
        return Err(Skip::NotRegular);
    }
    if meta.len() > MAX_THREAD_BYTES {
        return Err(Skip::Oversize);
    }
    if meta.len() > *budget {
        return Ok(Outcome::Budget);
    }
    let mut body = Vec::new();
    file.take(MAX_THREAD_BYTES + 1)
        .read_to_end(&mut body)
        .map_err(|e| Skip::Io(e.kind()))?;
    let len = body.len() as u64;
    if len > MAX_THREAD_BYTES {
        return Err(Skip::Oversize);
    }
    *budget = budget.saturating_sub(len);
    let head: ThreadHead = serde_json::from_slice(&body).map_err(|_| Skip::Parse)?;
    if !head.is_plan(checks) {
        return Ok(Outcome::NotPlan);
    }
    serde_json::from_slice(&body)
        .map(Outcome::Plan)
        .map_err(|_| Skip::Parse)
}

/// The plan id in a slot key `plan_<id>@<slot>` (`plan/tick.rs` `slot_key`),
/// when it is a valid plan id; never inferred from a time.
/// Test: `tests::the_plan_id_comes_from_the_slot_key`.
pub(super) fn plan_id_of(key: &str) -> Option<String> {
    let (id, _slot) = key.strip_prefix(PLAN_KEY_PREFIX)?.split_once('@')?;
    valid_plan_id(id).then(|| id.to_owned())
}

/// The served turns of a plan thread: each `done` turn with a reply, carrying
/// the plan id from the thread key (#13112). #12800: a check's turn is
/// [`turn_of`] the check, so no message text of its question is served.
fn finished(thread: ThreadFile, checks: &CheckRuns) -> Vec<Turn> {
    let ThreadFile {
        origin,
        key,
        created,
        turns,
    } = thread;
    let plan = plan_id_of(&key);
    let check = checks.title_of(&key).filter(|_| origin == CHECK_ORIGIN);
    turns
        .into_iter()
        .enumerate()
        .filter_map(|(i, turn)| {
            // #13112: only a finished turn — `done` with a reply — is served.
            if turn.state != "done" {
                return None;
            }
            let answer = turn.reply?;
            let asked_at = (i == 0).then(|| created.clone());
            if let (Some(title), Some(plan)) = (check, plan.clone()) {
                return Some(turn_of(plan, title, turn.at, asked_at, answer, false));
            }
            Some(Turn {
                at: turn.at,
                asked_at,
                question: turn.text,
                answer,
                thread_key: None,
                origin: Some(SCHEDULED_ORIGIN.to_string()),
                plan: plan.clone(),
                check: None,
            })
        })
        .collect()
}

/// Order two `ta` RFC 3339 times. `ta` writes UTC as `+00:00`; a `Z` is read
/// as the same offset, so the two spellings sort together.
fn time_order(a: &str, b: &str) -> Ordering {
    fn key(s: &str) -> Cow<'_, str> {
        match s.strip_suffix('Z') {
            Some(t) => Cow::Owned(format!("{t}+00:00")),
            None => Cow::Borrowed(s),
        }
    }
    key(a).cmp(&key(b))
}

/// The ask-log tail with the scheduled turns folded in, newest `limit` kept.
///
/// What: a merge by time that keeps the log's own file order; `total` adds
/// the finished scheduled turns found, `skipped` the skipped thread files,
/// and `truncated` is set when either read was cut.
/// Test: `turns_serves_finished_scheduled_turns_with_origin`,
/// `turns_keeps_only_the_newest_limit_scheduled_turns` (`tests/assistants_routes.rs`).
pub fn merge(tail: TurnTail, scheduled: Scheduled, limit: usize) -> TurnTail {
    let total = tail.total + scheduled.total;
    let mut log: VecDeque<Turn> = tail.turns.into();
    let mut plan: VecDeque<Turn> = scheduled.turns.into();
    let mut merged = Vec::with_capacity(log.len() + plan.len());
    loop {
        let next = match (log.front(), plan.front()) {
            (Some(l), Some(p)) if time_order(&p.at, &l.at) == Ordering::Less => plan.pop_front(),
            (Some(_), _) => log.pop_front(),
            (None, _) => plan.pop_front(),
        };
        match next {
            Some(turn) => merged.push(turn),
            None => break,
        }
    }
    let keep = merged.len().saturating_sub(limit);
    merged.drain(..keep);
    TurnTail {
        turns: merged,
        total,
        skipped: tail.skipped + scheduled.skipped,
        truncated: tail.truncated || scheduled.truncated,
    }
}
