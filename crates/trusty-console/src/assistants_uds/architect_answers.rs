//! The Architect's answers to an instance's messages, read from `ta`'s
//! request file (#14492).
//!
//! Why: the owner asked for the message in a chat and should see its answer
//! there. No model runs over an answer, so it is in no turn log and in no
//! thread file; its one record is an `answer` row of the request file.
//! What: [`read_answers`] serves each `answer` row of
//! `<home>/stores/architect-requests.jsonl` as a [`Turn`] with `origin:
//! "architect"` and the key of the chat that asked. The answer is the
//! Architect's text as recorded. The path must stay under the instance home;
//! at most [`MAX_REQUEST_BYTES`] are read, from the end.
//! Test: `tests::the_architect_answer_records_match_the_source`,
//! `turns_serves_an_answer_of_the_architect_with_its_chat`
//! (`tests/assistants_routes.rs`).

use std::collections::VecDeque;
use std::path::Path;

use serde::Deserialize;
use tracing::warn;

use super::scheduled::{Scheduled, canonical};
use super::turns::{STORES_DIR, Turn, read_window};

/// The request file's name (`handoff/architect_requests.rs` `REQUESTS_FILE`).
/// Test: `tests::the_architect_answer_records_match_the_source`.
pub const REQUESTS_FILE: &str = "architect-requests.jsonl";

/// The `origin` value an answer is served with.
pub const ARCHITECT_ORIGIN: &str = "architect";

/// Most bytes read per request, from the end: 4 MiB. An answer has at most
/// about 4 KiB; a longer file sets `truncated`.
pub const MAX_REQUEST_BYTES: u64 = 4 * 1024 * 1024;

/// The fields of a request line this module reads (`RequestRecord`); every
/// field but `kind` is set on an `answer` line.
/// Test: `tests::the_architect_answer_records_match_the_source`.
#[derive(Debug, Deserialize)]
struct Line {
    kind: String,
    #[serde(default)]
    at: String,
    #[serde(default)]
    thread: String,
    #[serde(default)]
    id: String,
    #[serde(default)]
    text: String,
}

/// The newest `limit` answers under `home`, oldest first.
///
/// What: a missing file is empty. A file that cannot be read, and each line
/// that does not parse, adds one to `skipped`.
/// Test: `turns_serves_an_answer_of_the_architect_with_its_chat`
/// (`tests/assistants_routes.rs`).
pub fn read_answers(home: &Path, limit: usize) -> Scheduled {
    let mut out = Scheduled::default();
    let Some(real_home) = canonical(home, "home", &mut out) else {
        return out;
    };
    let path = real_home.join(STORES_DIR).join(REQUESTS_FILE);
    let Some(path) = canonical(&path, "architect requests", &mut out) else {
        return out;
    };
    let read = match path.starts_with(&real_home) {
        true => read_window(&path, MAX_REQUEST_BYTES, "the request file"),
        false => Err(std::io::Error::other("path outside the home")),
    };
    let body = match read {
        Ok(Some(window)) => {
            out.truncated = window.truncated;
            window.body
        }
        Ok(None) => return out,
        Err(e) => {
            warn!(error = %e, "assistants: cannot read the architect requests");
            out.skipped += 1;
            return out;
        }
    };
    let mut kept = VecDeque::new();
    for line in body.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
        match serde_json::from_slice::<Line>(line) {
            Ok(line) if line.kind == "answer" => {
                out.total += 1;
                kept.push_back(turn_of(line));
                if kept.len() > limit {
                    kept.pop_front();
                }
            }
            Ok(_) => {}
            Err(_) => out.skipped += 1,
        }
    }
    out.turns = kept.into();
    out
}

/// The served turn of one `answer` line.
fn turn_of(line: Line) -> Turn {
    Turn {
        at: line.at,
        asked_at: None,
        question: format!("Message {} to the Architect", line.id),
        answer: line.text,
        thread_key: chat_key(&line.thread),
        origin: Some(ARCHITECT_ORIGIN.to_string()),
        plan: None,
        check: None,
    }
}

/// The chat's key in a thread id `ta-ask:<instance>:<key>`
/// (`ask/owner_turns.rs` `plain_thread_id`); `None` for a turn of no chat.
fn chat_key(thread: &str) -> Option<String> {
    let (_, key) = thread.strip_prefix("ta-ask:")?.split_once(':')?;
    Some(key.to_string())
}
