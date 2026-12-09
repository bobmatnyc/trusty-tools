//! The finished scheduled-task turns of an instance, read from `ta`'s thread
//! files (#13112).
//!
//! Why: a `ta plan` run asks the assistant in its own thread file, never in
//! `ask-turns.jsonl`, so the chat page showed no scheduled result. The owner
//! asked to see finished results in the chat; the console reads the thread
//! files itself (option A: no `ta` change).
//! What: [`read_scheduled`] lists `<home>/stores/threads/thr_*.json`, keeps a
//! thread whose origin is `task` and whose key starts `plan_`, and serves
//! each `done` turn as a [`Turn`] with `origin: "scheduled"`. Every path is
//! canonicalized and must stay under the instance's `stores/`; file count and
//! size are bounded. An unreadable file is counted, never fatal.
//! [`merge`] folds them into the ask-log tail in time order.
//! Test: `tests::the_thread_fields_match_the_source`,
//! `turns_serves_finished_scheduled_turns_with_origin`,
//! `turns_skips_and_counts_a_malformed_thread_file`,
//! `turns_refuses_a_thread_symlink_outside_the_stores` (`tests/assistants_routes.rs`).

use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::VecDeque;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::Deserialize;

use super::turns::{STORES_DIR, Turn, TurnTail, open_nonblocking};

/// The thread directory under `stores/` (`ask/threads.rs` `THREADS_DIR`).
/// Test: `tests::the_thread_fields_match_the_source`.
pub const THREADS_DIR: &str = "threads";

/// The prefix of a plan slot's thread key (`plan/tick.rs` `slot_key`).
/// Test: `tests::the_thread_fields_match_the_source`.
pub const PLAN_KEY_PREFIX: &str = "plan_";

/// The `origin` value a scheduled turn is served with.
pub const SCHEDULED_ORIGIN: &str = "scheduled";

/// Most thread files read per request; the newest by modification time win.
pub const MAX_THREAD_FILES: usize = 500;

/// Most directory entries listed per request.
pub const MAX_THREAD_ENTRIES: usize = 10_000;

/// Largest thread file read: 1 MiB. A larger one is skipped and counted.
pub const MAX_THREAD_BYTES: u64 = 1024 * 1024;

/// The fields of a `ta` thread file the console reads (`ask/threads.rs`
/// `Thread`). Unknown fields are allowed, so a later `ta` field never hides
/// a turn.
/// Test: `tests::the_thread_fields_match_the_source`.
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
    /// Oldest first, by `at`.
    pub turns: Vec<Turn>,
    /// Thread files that could not be read or parsed.
    pub skipped: usize,
    /// More thread files existed than were read.
    pub truncated: bool,
}

/// The finished scheduled turns under `<home>/stores/threads/`.
///
/// What: a missing stores or threads directory is empty. The threads
/// directory must canonicalize under the canonical stores directory, and each
/// `thr_*.json` file under the canonical threads directory; a file that
/// escapes, is not a regular file, exceeds [`MAX_THREAD_BYTES`] or does not
/// parse adds one to `skipped`. Only a `task` thread keyed `plan_…` counts;
/// of it, only a `done` turn with a reply is served. `asked_at` is the
/// thread's `created` for its first turn.
///
/// # Errors
///
/// None: every failure is counted in `skipped`, so the ask log still serves.
/// Test: `turns_serves_finished_scheduled_turns_with_origin`,
/// `turns_skips_and_counts_a_malformed_thread_file`,
/// `turns_refuses_a_thread_symlink_outside_the_stores` (`tests/assistants_routes.rs`).
pub fn read_scheduled(home: &Path) -> Scheduled {
    let mut out = Scheduled::default();
    let Some((threads, files)) = list_thread_files(home, &mut out) else {
        return out;
    };
    for path in files {
        match read_thread(&threads, &path) {
            Some(thread) => collect(thread, &mut out.turns),
            None => out.skipped += 1,
        }
    }
    out.turns.sort_by(|a, b| time_order(&a.at, &b.at));
    out
}

/// The canonical threads directory and its newest `thr_*.json` paths.
fn list_thread_files(home: &Path, out: &mut Scheduled) -> Option<(PathBuf, Vec<PathBuf>)> {
    let stores = canonical(&home.join(STORES_DIR), out)?;
    let threads = canonical(&stores.join(THREADS_DIR), out)?;
    if !threads.starts_with(&stores) || !threads.is_dir() {
        out.skipped += 1;
        return None;
    }
    let entries = match std::fs::read_dir(&threads) {
        Ok(entries) => entries,
        Err(_) => {
            out.skipped += 1;
            return None;
        }
    };
    let mut found: Vec<(SystemTime, PathBuf)> = Vec::new();
    for (n, entry) in entries.enumerate() {
        if n == MAX_THREAD_ENTRIES {
            out.truncated = true;
            break;
        }
        let Ok(entry) = entry else {
            out.skipped += 1;
            continue;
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
    if found.len() > MAX_THREAD_FILES {
        found.sort_by(|a, b| b.0.cmp(&a.0));
        found.truncate(MAX_THREAD_FILES);
        out.truncated = true;
    }
    Some((threads, found.into_iter().map(|(_, p)| p).collect()))
}

/// `path` canonicalized; absence is `None`, any other failure is counted.
fn canonical(path: &Path, out: &mut Scheduled) -> Option<PathBuf> {
    match std::fs::canonicalize(path) {
        Ok(path) => Some(path),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(_) => {
            out.skipped += 1;
            None
        }
    }
}

/// One thread file, when it stays under `threads`, is a bounded regular file
/// and parses.
fn read_thread(threads: &Path, path: &Path) -> Option<ThreadFile> {
    // #13112: canonicalize and check the prefix, so no symlink escapes.
    let real = std::fs::canonicalize(path).ok()?;
    if !real.starts_with(threads) {
        return None;
    }
    // A FIFO must not hang the open; it then fails the regular-file check.
    let file = open_nonblocking(&real).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_THREAD_BYTES {
        return None;
    }
    let mut body = Vec::new();
    file.take(MAX_THREAD_BYTES + 1)
        .read_to_end(&mut body)
        .ok()?;
    if body.len() as u64 > MAX_THREAD_BYTES {
        return None;
    }
    serde_json::from_slice(&body).ok()
}

/// Push the served turns of `thread`: a `task` thread keyed `plan_…`, `done`.
fn collect(thread: ThreadFile, into: &mut Vec<Turn>) {
    if thread.origin != "task" || !thread.key.starts_with(PLAN_KEY_PREFIX) {
        return;
    }
    for (i, turn) in thread.turns.into_iter().enumerate() {
        // #13112: only a finished turn — `done` with a reply — is served.
        let (true, Some(answer)) = (turn.state == "done", turn.reply) else {
            continue;
        };
        into.push(Turn {
            at: turn.at,
            asked_at: (i == 0).then(|| thread.created.clone()),
            question: turn.text,
            answer,
            thread_key: None,
            origin: Some(SCHEDULED_ORIGIN.to_string()),
        });
    }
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
/// the scheduled count, `skipped` the unreadable thread files, and
/// `truncated` is set when either read was cut.
/// Test: `turns_serves_finished_scheduled_turns_with_origin` (`tests/assistants_routes.rs`).
pub fn merge(tail: TurnTail, scheduled: Scheduled, limit: usize) -> TurnTail {
    let total = tail.total + scheduled.turns.len();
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
