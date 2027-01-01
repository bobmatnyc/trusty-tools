//! The transcript fold behind the per-turn ledger (#12897, #14808).
//!
//! Why: a turn row's tokens come from the transcript, counted once per
//! assistant `message.id`; #14808 also needs them split per model request
//! (`requestId`) so the ledger can write one row per request.
//! What: [`fold_turn`] reads a transcript byte range and returns a
//! [`TurnFold`]: the turn's token sums, plus one [`RequestFold`] per request in
//! first-seen order. Re-exported from [`crate::core::turn_ledger`].
//! Test: the fold tests in `turn_ledger_tests.rs`.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead as _, Seek as _};
use std::path::Path;

use serde::Deserialize;

use crate::core::transcript_usage::MessageUsage;
use crate::core::turn_ledger::{TURN_FOLD_CAP_BYTES, TurnTokens};

/// One model request's share of a fold.
///
/// Why: #14808 — the ledger writes one row per model request.
/// What: `request_id` is the transcript line's `requestId`; `None` when the
/// line had none, and such a line always gets its own entry, never merged into
/// another request's. `message_id`, `model` and `request_ts` (the line's
/// `timestamp`) come from the request's first counted line. `tokens` sums the
/// request's distinct `message.id`s, so a request whose lines carry two
/// message ids gets one entry holding both, with the first id.
/// Test: `a_two_request_turn_writes_one_row_per_request`,
/// `a_line_without_a_request_id_gets_its_own_row_marked_missing`,
/// `a_request_with_two_message_ids_is_one_row_summing_both`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RequestFold {
    /// The transcript `requestId`, or `None` when the line carried none.
    pub request_id: Option<String>,
    /// The first counted line's `message.id`.
    pub message_id: Option<String>,
    /// The first counted line's `message.model`.
    pub model: Option<String>,
    /// The first counted line's `timestamp`.
    pub request_ts: Option<String>,
    /// Sums over the request's distinct assistant messages.
    pub tokens: TurnTokens,
}

/// One transcript fold over a byte range.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TurnFold {
    /// Sums over distinct assistant `message.id`s.
    pub tokens: TurnTokens,
    /// Distinct assistant messages counted.
    pub messages: usize,
    /// Byte offset after the last whole line read.
    pub end_offset: u64,
    /// The fold did not start at `offset`.
    pub truncated: bool,
    /// The last assistant line's `stop_reason` was not `end_turn`, or none was seen.
    pub incomplete: bool,
    /// #14808: one entry per model request, first seen first; their `tokens`
    /// sum to [`TurnFold::tokens`].
    pub requests: Vec<RequestFold>,
}

impl TurnFold {
    /// Count one deduplicated message into the turn and its request.
    fn count(&mut self, line: &CountedLine<'_>, by_request: &mut HashMap<String, usize>) {
        self.tokens.add(line.usage);
        self.messages += 1;
        // #14808: a line without requestId is its own request, never merged.
        let known = line
            .request_id
            .as_ref()
            .and_then(|id| by_request.get(id).copied());
        let index = match known {
            Some(index) => index,
            None => {
                if let Some(id) = &line.request_id {
                    by_request.insert(id.clone(), self.requests.len());
                }
                self.requests.push(RequestFold {
                    request_id: line.request_id.clone(),
                    message_id: line.message_id.clone(),
                    model: line.model.clone(),
                    request_ts: line.timestamp.clone(),
                    tokens: TurnTokens::default(),
                });
                self.requests.len() - 1
            }
        };
        if let Some(request) = self.requests.get_mut(index) {
            request.tokens.add(line.usage);
        }
    }
}

/// The parts of a counted transcript line [`TurnFold::count`] reads.
struct CountedLine<'a> {
    request_id: Option<String>,
    timestamp: Option<String>,
    message_id: Option<String>,
    model: Option<String>,
    usage: &'a MessageUsage,
}

#[derive(Debug, Deserialize)]
struct FoldLine {
    #[serde(default, rename = "isSidechain")]
    is_sidechain: Option<bool>,
    // #14808: the request and its time, for the per-request rows.
    #[serde(default, rename = "requestId")]
    request_id: Option<String>,
    #[serde(default)]
    timestamp: Option<String>,
    #[serde(default)]
    message: Option<FoldMessage>,
}

#[derive(Debug, Deserialize)]
struct FoldMessage {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    stop_reason: Option<String>,
    #[serde(default)]
    usage: Option<MessageUsage>,
}

/// Fold `transcript` from `offset` to EOF, within [`TURN_FOLD_CAP_BYTES`].
///
/// Test: `a_pm_turn_with_three_tool_calls_writes_one_row_per_message_summing_to_the_turn`.
pub fn fold_turn(
    transcript: &Path,
    offset: u64,
    skip_sidechain: bool,
) -> std::io::Result<TurnFold> {
    fold_turn_capped(transcript, offset, TURN_FOLD_CAP_BYTES, skip_sidechain)
}

/// [`fold_turn`] with the cap as a parameter.
///
/// What: an `offset` past EOF (the file was rewritten) folds from 0 and marks
/// `truncated`; a range over `cap` starts `cap` bytes before EOF, drops the
/// partial line there and marks `truncated`. A last line with no newline is
/// still being written: it is neither parsed nor counted in `end_offset`. Lines
/// that do not parse, and `isSidechain` lines when `skip_sidechain`, are
/// skipped. A repeated `message.id` is counted once, by its first line, and
/// that line also picks the message's request. Only an open, stat, seek or
/// read error is an `Err`.
/// Test: `a_turn_larger_than_the_cap_is_marked_truncated`,
/// `tool_result_meta_and_shell_lines_do_not_split_a_turn`,
/// `a_two_request_turn_writes_one_row_per_request`.
pub(crate) fn fold_turn_capped(
    transcript: &Path,
    offset: u64,
    cap: u64,
    skip_sidechain: bool,
) -> std::io::Result<TurnFold> {
    let file = std::fs::File::open(transcript)?;
    let len = file.metadata()?.len();
    let mut fold = TurnFold::default();
    let mut start = offset;
    if start > len {
        fold.truncated = true;
        start = 0;
    }
    let mut reader = std::io::BufReader::new(file);
    let mut pos = start;
    let mut buf = Vec::new();
    if len - start > cap {
        fold.truncated = true;
        pos = len - cap;
        reader.seek(std::io::SeekFrom::Start(pos))?;
        pos += reader.read_until(b'\n', &mut buf)? as u64;
    } else {
        reader.seek(std::io::SeekFrom::Start(pos))?;
    }
    let mut seen: HashSet<String> = HashSet::new();
    let mut by_request: HashMap<String, usize> = HashMap::new();
    let mut finished = false;
    loop {
        buf.clear();
        let n = reader.read_until(b'\n', &mut buf)?;
        if n == 0 || buf.last() != Some(&b'\n') {
            break;
        }
        pos += n as u64;
        let Ok(text) = std::str::from_utf8(&buf) else {
            continue;
        };
        if !text.contains("\"usage\"") {
            continue;
        }
        let Ok(line) = serde_json::from_str::<FoldLine>(text.trim_end()) else {
            continue;
        };
        if skip_sidechain && line.is_sidechain == Some(true) {
            continue;
        }
        let Some(message) = line.message else {
            continue;
        };
        let Some(usage) = message.usage else {
            continue;
        };
        finished = message.stop_reason.as_deref() == Some("end_turn");
        if let Some(id) = &message.id
            && !seen.insert(id.clone())
        {
            continue;
        }
        let counted = CountedLine {
            request_id: line.request_id,
            timestamp: line.timestamp,
            message_id: message.id,
            model: message.model,
            usage: &usage,
        };
        fold.count(&counted, &mut by_request);
    }
    fold.end_offset = pos;
    fold.incomplete = fold.messages == 0 || !finished;
    Ok(fold)
}
