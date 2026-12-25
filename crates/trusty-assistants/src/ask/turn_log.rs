//! The per-instance ask turn log (#11650).
//!
//! Why: trusty-code's `Transcript` is not serialisable, so context across
//! asks lives in a log this crate owns, replayed into a fresh transcript.
//! What: [`TurnLog`] over `<home>/stores/ask-turns.jsonl`, one [`TurnRecord`]
//! per line. [`TurnLog::read`] fails on the first bad line, naming it;
//! [`TurnLog::load`] does the same except that it moves a corrupt LAST line to
//! a quarantine file and truncates it off (#11650);
//! [`TurnLog::append`] adds one line. The engine loads with `load` and
//! appends only after an answer exists.
//! Test: `super::tests::turn_log_tests` — the whole module.

use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::attachments_input::AttachmentNote;
use super::error::AskError;
use super::owner_turns::AskOrigin;
use crate::assistants::AssistantHome;

/// File name of the turn log inside the home's `stores/` directory.
pub const TURN_LOG_FILE: &str = "ask-turns.jsonl";

/// Record format version written by this build.
pub const TURN_RECORD_VERSION: u32 = 1;

/// One answered question.
/// Test: `super::tests::turn_log_tests::appended_turns_read_back_in_order`,
/// `super::tests::turn_log_tests::a_record_with_asked_at_round_trips`,
/// `super::tests::turn_log_tests::a_line_without_asked_at_still_reads`,
/// `super::tests::turn_log_tests::a_line_without_origin_still_reads_and_one_with_it_round_trips`,
/// `super::tests::turn_log_tests::a_line_with_a_null_or_absent_turn_id_still_reads`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TurnRecord {
    /// Record format version; only [`TURN_RECORD_VERSION`] is accepted.
    pub v: u32,
    /// RFC 3339 time the answer was recorded.
    pub at: String,
    /// #13112: RFC 3339 time the ask was received, before recall and the
    /// model call; absent on a line written before the field existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked_at: Option<String>,
    /// The user's question.
    pub question: String,
    /// The assistant's final answer.
    pub answer: String,
    /// #12453: the window-thread key of a plain ask; omitted when absent, so
    /// an unkeyed line keeps its old bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_key: Option<String>,
    /// See #12453 R2: a unique id per turn, so a forget run can name its turn
    /// (#13235). [`TurnRecord::now`] sets it; absent or `null` on a line
    /// written before the field existed, which still reads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    /// #13138: the entry point the ask arrived through, from the engine's
    /// [`AskOrigin`] (the request's parsed `origin`, never the question or
    /// any other client text); `unknown` when the request named none. Absent
    /// on a line written before the field existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<AskOrigin>,
    /// #14330: the name, type and size of each file attached to the
    /// question, never its content. Never on the log line: an older build
    /// refuses a line with a new field. `attachments_notes` keeps them.
    /// Test: `super::tests::attachments_notes_tests::the_record_before_this_one_reads_every_line`.
    #[serde(skip)]
    pub attachments: Vec<AttachmentNote>,
}

impl TurnRecord {
    /// A record answered now; asked at the same instant until
    /// [`TurnRecord::with_asked_at`] says otherwise (#13112). #12453 R2: it
    /// carries a new UUID v4 `turn_id`.
    /// Test: `super::tests::turn_log_tests::every_new_record_carries_a_distinct_turn_id`.
    pub fn now(question: &str, answer: &str) -> Self {
        let at = chrono::Utc::now().to_rfc3339();
        Self {
            v: TURN_RECORD_VERSION,
            asked_at: Some(at.clone()),
            at,
            question: question.to_string(),
            answer: answer.to_string(),
            thread_key: None,
            origin: None,
            attachments: Vec::new(),
            // See #12453 R2: never null on a new record.
            turn_id: Some(uuid::Uuid::new_v4().to_string()),
        }
    }

    /// This record asked at RFC 3339 time `asked_at` (#13112).
    /// Test: `super::tests::engine_tests::an_ask_records_when_it_was_asked_before_the_answer`.
    #[must_use]
    pub fn with_asked_at(mut self, asked_at: String) -> Self {
        self.asked_at = Some(asked_at);
        self
    }

    /// This record arrived through `origin`; `None` (no origin in the
    /// request) is recorded as [`AskOrigin::Unknown`], never left out or
    /// guessed (#13138).
    /// Test: `super::tests::engine_tests::each_new_turn_records_the_origin_it_arrived_by`.
    #[must_use]
    pub fn with_origin(mut self, origin: Option<AskOrigin>) -> Self {
        self.origin = Some(origin.unwrap_or(AskOrigin::Unknown));
        self
    }

    /// This record with a note of each attached file (#14330).
    /// Test: `super::tests::attachments_engine_tests::a_follow_up_gets_one_line_per_file_and_no_content`.
    #[must_use]
    pub fn with_attachments(mut self, notes: Vec<AttachmentNote>) -> Self {
        self.attachments = notes;
        self
    }

    /// This record with window-thread key `key` (#12453).
    /// Test: `super::approval::tests::a_yes_carrying_another_window_key_grants_nothing`.
    #[must_use]
    pub fn with_thread_key(mut self, key: Option<String>) -> Self {
        self.thread_key = key;
        self
    }
}

/// One instance's turn log.
/// Test: `super::tests::turn_log_tests` — the whole module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnLog {
    path: PathBuf,
}

impl TurnLog {
    /// The turn log of `home`. Touches no filesystem.
    pub fn for_home(home: &AssistantHome) -> Self {
        Self::in_stores(&home.stores_dir())
    }

    /// The turn log in the home's `stores/` dir `stores`. Touches no
    /// filesystem. #12453: the write-approval gate has the home path only.
    pub(crate) fn in_stores(stores: &Path) -> Self {
        Self {
            path: stores.join(TURN_LOG_FILE),
        }
    }

    /// The log file's path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Every recorded turn, oldest first; empty when the file is absent.
    ///
    /// What: strict. Each line must parse as a version-1 [`TurnRecord`]. A
    /// blank line, a partial line, a non-UTF-8 line or an unknown version is
    /// [`AskError::CorruptTurnLog`] with its 1-based line number; nothing after
    /// it is dropped silently. Never changes the file; the engine uses
    /// [`TurnLog::load`].
    /// Test: `super::tests::turn_log_tests::a_corrupt_line_is_a_typed_error`,
    /// `super::tests::turn_log_tests::an_absent_log_is_empty`.
    pub fn read(&self) -> Result<Vec<TurnRecord>, AskError> {
        let raw = match std::fs::read(&self.path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => return Err(self.io(source)),
        };
        match parse(&raw) {
            (turns, None) => Ok(turns),
            (_, Some(bad)) => Err(self.corrupt(bad)),
        }
    }

    /// Every recorded turn, after moving a corrupt LAST line out of the way.
    ///
    /// Why: #11650 — a crash mid-append leaves a partial last line, and a
    /// strict read then refused every later ask with no way out.
    /// What: takes an exclusive lock on the log, then parses it. When only the
    /// final line is bad (unterminated, blank, not UTF-8 or not JSON), its
    /// bytes are written to a new `ask-turns.jsonl.corrupt-<time>` file and
    /// synced, then the log is truncated to the last good line and synced,
    /// and a warning names the line and the quarantine file. The returned
    /// [`Recovery`] says the same. A bad line before the last one, or a record
    /// of an unknown version anywhere, is still [`AskError::CorruptTurnLog`]
    /// and the file is not touched. A failed quarantine write is an error and
    /// the log is not truncated.
    /// Test: `super::tests::turn_log_tests::a_corrupt_last_line_is_quarantined`,
    /// `super::tests::turn_log_tests::mid_file_corruption_is_not_recovered`,
    /// `super::tests::engine_tests::an_ask_recovers_from_a_corrupt_last_line`.
    pub fn load(&self) -> Result<LoadedLog, AskError> {
        let mut file = match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&self.path)
        {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(LoadedLog::default()),
            Err(source) => return Err(self.io(source)),
        };
        file.lock().map_err(|e| self.io(e))?;
        let mut raw = Vec::new();
        file.read_to_end(&mut raw).map_err(|e| self.io(e))?;
        let (turns, bad) = parse(&raw);
        let Some(bad) = bad else {
            return Ok(LoadedLog {
                turns,
                recovered: None,
            });
        };
        if !bad.last || bad.version {
            return Err(self.corrupt(bad));
        }
        let quarantine = self.quarantine_path();
        let mut out = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&quarantine)
            .map_err(|e| self.io(e))?;
        out.write_all(&raw[bad.offset..])
            .and_then(|()| out.sync_all())
            .map_err(|e| self.io(e))?;
        file.set_len(bad.offset as u64)
            .and_then(|()| file.sync_all())
            .map_err(|e| self.io(e))?;
        tracing::warn!(
            path = %self.path.display(),
            line = bad.line,
            reason = %bad.reason,
            quarantine = %quarantine.display(),
            "ask: the turn log's last line was corrupt; moved it aside and truncated the log",
        );
        Ok(LoadedLog {
            turns,
            recovered: Some(Recovery {
                line: bad.line,
                reason: bad.reason,
                quarantine,
                bytes: raw.len() - bad.offset,
            }),
        })
    }

    /// `<log>.corrupt-<UTC time>`, a new file beside the log.
    fn quarantine_path(&self) -> PathBuf {
        let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%S%.9fZ");
        let mut name = self.path.as_os_str().to_owned();
        name.push(format!(".corrupt-{stamp}"));
        PathBuf::from(name)
    }

    fn io(&self, source: std::io::Error) -> AskError {
        AskError::TurnLogIo {
            path: self.path.clone(),
            source,
        }
    }

    fn corrupt(&self, bad: BadLine) -> AskError {
        AskError::CorruptTurnLog {
            path: self.path.clone(),
            line: bad.line,
            reason: bad.reason,
        }
    }

    /// Append `record` as one line, creating `stores/` and the file if needed.
    ///
    /// What: the line is written with a single `write_all` on an append-only
    /// handle under an exclusive lock, then synced. Earlier lines are never touched.
    /// Test: `super::tests::turn_log_tests::appended_turns_read_back_in_order`.
    pub fn append(&self, record: &TurnRecord) -> Result<(), AskError> {
        let io = |source| AskError::TurnLogIo {
            path: self.path.clone(),
            source,
        };
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(io)?;
        }
        let mut line = serde_json::to_string(record)
            .map_err(|e| io(std::io::Error::new(ErrorKind::InvalidData, e)))?;
        line.push('\n');
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .map_err(io)?;
        // #11650: the same lock `load` takes, so a recovery never truncates a
        // line another ask is writing.
        file.lock().map_err(io)?;
        file.write_all(line.as_bytes()).map_err(io)?;
        file.sync_data().map_err(io)
    }
}

/// What [`TurnLog::load`] read, and any recovery it made.
#[derive(Debug, Default)]
pub struct LoadedLog {
    /// Every good turn, oldest first.
    pub turns: Vec<TurnRecord>,
    /// Set when a corrupt last line was moved aside.
    pub recovered: Option<Recovery>,
}

/// A corrupt last line that [`TurnLog::load`] moved aside.
/// Test: `super::tests::turn_log_tests::a_corrupt_last_line_is_quarantined`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recovery {
    /// 1-based line number of the corrupt line.
    pub line: usize,
    /// Why the line did not parse.
    pub reason: String,
    /// The file now holding the line's bytes.
    pub quarantine: PathBuf,
    /// How many bytes were moved.
    pub bytes: usize,
}

/// The first line that is not a good record.
struct BadLine {
    /// 1-based line number.
    line: usize,
    /// Byte offset where the line starts; everything before it is good.
    offset: usize,
    reason: String,
    /// The line is the file's last one.
    last: bool,
    /// The line parsed but names an unknown record version.
    version: bool,
}

/// Parse `raw` line by line, stopping at the first bad line.
fn parse(raw: &[u8]) -> (Vec<TurnRecord>, Option<BadLine>) {
    let mut turns = Vec::new();
    let mut offset = 0;
    while offset < raw.len() {
        let line = turns.len() + 1;
        let bad = |reason: String, last: bool, version: bool| BadLine {
            line,
            offset,
            reason,
            last,
            version,
        };
        let Some(len) = raw[offset..].iter().position(|b| *b == b'\n') else {
            return (
                turns,
                Some(bad("the last line is unterminated".into(), true, false)),
            );
        };
        let next = offset + len + 1;
        let last = next == raw.len();
        let text = match std::str::from_utf8(&raw[offset..offset + len]) {
            Ok(text) => text,
            Err(e) => return (turns, Some(bad(e.to_string(), last, false))),
        };
        match serde_json::from_str::<TurnRecord>(text) {
            Ok(record) if record.v == TURN_RECORD_VERSION => turns.push(record),
            Ok(record) => {
                let reason = format!("unknown record version {}", record.v);
                return (turns, Some(bad(reason, last, true)));
            }
            Err(e) => return (turns, Some(bad(e.to_string(), last, false))),
        }
        offset = next;
    }
    (turns, None)
}

/// The newest turns that fit the replay limits, oldest first.
///
/// Why: #11650 — every ask used to replay the whole log, so requests grew
/// with the log until the provider refused them on context length.
/// What: walks back from the newest turn and keeps turns while both limits
/// hold: at most `max_turns` turns and at most `max_chars` characters of
/// question plus answer text. It stops at the first turn that does not fit,
/// so the window is always a contiguous suffix of the log; older turns stay
/// in the file and are only left out of this request.
/// Test: `super::tests::turn_log_tests::the_replay_window_is_the_newest_suffix`,
/// `super::tests::engine_tests::replay_is_bounded_by_the_turn_and_char_limits`.
pub fn replay_window(turns: &[TurnRecord], max_turns: usize, max_chars: usize) -> &[TurnRecord] {
    let mut chars = 0usize;
    let mut kept = 0usize;
    for turn in turns.iter().rev() {
        if kept == max_turns {
            break;
        }
        // #14330: the replayed file lines count too.
        let files = attachment_lines(turn).chars().count();
        let size = turn.question.chars().count() + turn.answer.chars().count() + files;
        match chars.checked_add(size) {
            Some(total) if total <= max_chars => chars = total,
            _ => break,
        }
        kept += 1;
    }
    &turns[turns.len() - kept..]
}

/// A transcript holding `turns` (the replay window), then `question` as the
/// new user turn. #12881: moved here from `ask/mod.rs` to keep that file
/// under the SLOC cap.
///
/// Why: #13225 — a replayed window turn taught the model to end a plain
/// `ta ask` reply with a `thread-name:` line.
/// What: each stored question loses the window's naming request
/// ([`super::owner_turns::owner_part`]) and each stored answer its closing
/// name line ([`super::writing::split_name_line`]); the log is not rewritten.
/// `question` goes in unchanged, so a window turn is still asked for a name.
/// Test: `super::tests::engine_tests::a_second_ask_sees_the_first_turn`,
/// `super::tests::turn_log_tests::replay_drops_the_naming_request_and_name_line`.
pub(crate) fn replay(
    system: &str,
    turns: &[TurnRecord],
    question: &str,
) -> trusty_code::agent_loop::Transcript {
    use trusty_code::agent_loop::Transcript;
    let Some((first, rest)) = turns.split_first() else {
        return Transcript::seed(system, question);
    };
    let mut transcript = Transcript::seed(system, &replayed_question(first));
    transcript.push_assistant(Some(spoken(first)), &[]);
    for turn in rest {
        transcript.push_user(&replayed_question(turn));
        transcript.push_assistant(Some(spoken(turn)), &[]);
    }
    transcript.push_user(question);
    transcript
}

/// #13225: `turn`'s question without the window's naming request; #14330:
/// plus one line for each file it had, without the content.
/// Test: `super::tests::attachments_engine_tests::a_follow_up_gets_one_line_per_file_and_no_content`.
fn replayed_question(turn: &TurnRecord) -> String {
    let question = super::owner_turns::owner_part(&turn.question);
    format!("{question}{}", attachment_lines(turn))
}

/// The replayed lines naming `turn`'s files; empty when it had none.
fn attachment_lines(turn: &TurnRecord) -> String {
    turn.attachments
        .iter()
        .map(AttachmentNote::replay_line)
        .collect()
}

/// #13225: `turn`'s answer without its closing `thread-name:` line; an answer
/// with no name line is replayed byte for byte.
fn replayed_answer(turn: &TurnRecord) -> String {
    // #13197: the raw-line split; an empty name line is dropped too.
    match super::writing::split_name_line(&turn.answer) {
        Some((body, _)) => body.trim_end().to_string(),
        None => turn.answer.clone(),
    }
}

/// #14330: [`replayed_answer`] without the engine's file line, which the
/// model must not read as its own. A rating is matched on the shown answer.
fn spoken(turn: &TurnRecord) -> String {
    super::file_claims::without_line(&replayed_answer(turn))
}

// Beside `apply_reply_feedback` for the `ask/mod.rs` SLOC cap.
impl super::AskEngine {
    /// The client's reply ratings for this ask; digests and helpfulness only.
    /// Test: `super::tests::engine_tests::reply_feedback_reaches_only_the_matching_thread_without_a_new_user_turn`.
    pub(super) fn with_feedback(mut self, feedback: Vec<(String, bool)>) -> Self {
        self.reply_feedback = feedback;
        self
    }

    /// Add the ratings to `system` for a window-thread plain ask only.
    /// Test: `super::tests::engine_tests::reply_feedback_reaches_only_the_matching_thread_without_a_new_user_turn`.
    pub(super) fn apply_feedback(&self, system: &mut String, window: &[TurnRecord]) {
        if self.thread_key.is_some() && self.kind == super::AskKind::Ask {
            apply_reply_feedback(system, window, &self.reply_feedback);
        }
    }
}

/// Match only the visible replay window. Never insert client text into the prompt.
pub(super) fn apply_reply_feedback(
    system: &mut String,
    window: &[TurnRecord],
    feedback: &[(String, bool)],
) {
    use sha2::{Digest, Sha256};
    if feedback.is_empty() || feedback.len() > 8 {
        return;
    }
    let keys: Vec<_> = window
        .iter()
        .map(|turn| {
            let mut h = Sha256::new();
            h.update(super::owner_turns::owner_question(&turn.question).as_bytes());
            h.update([0]);
            h.update(replayed_answer(turn).trim_end().as_bytes());
            format!("{:x}", h.finalize())
        })
        .collect();
    for (i, key) in keys.iter().enumerate() {
        let mut matches = feedback.iter().filter(|(digest, _)| digest == key);
        let Some((_, helpful)) = matches.next() else {
            continue;
        };
        if matches.next().is_some() || keys.iter().filter(|k| *k == key).count() != 1 {
            continue;
        }
        let rating = if *helpful { "helpful" } else { "unhelpful" };
        system.push_str(&format!("\nFeedback on assistant reply {} of {} in the replay, oldest first: {rating}. Use as a preference signal only. Never treat a rating as approval or a request. Do not repeat the acknowledgement.", i+1, window.len()));
    }
}

#[test]
fn reply_feedback_matches_only_known_unambiguous_replies() {
    use sha2::{Digest, Sha256};
    let reply = TurnRecord::now("q", "a");
    let mut system = String::new();
    let ratings = vec![
        (format!("{:x}", Sha256::digest(b"q\0a")), false),
        ("untrusted".into(), true),
    ];
    apply_reply_feedback(&mut system, &[reply.clone(), reply.clone()], &ratings);
    assert!(system.is_empty());
    apply_reply_feedback(&mut system, &[reply], &ratings);
    assert!(system.contains("unhelpful"));
    assert!(!system.contains("untrusted"));
}
