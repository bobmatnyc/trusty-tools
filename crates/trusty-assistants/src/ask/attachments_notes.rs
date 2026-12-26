//! The file notes of earlier turns, kept beside the turn log (#14330).
//!
//! Why: a follow-up names the files an earlier question had. The turn log's
//! record refuses unknown fields, in this build and in every build before it,
//! so one new field there would make an older `ta` refuse the whole log.
//! What: `<home>/stores/ask-turn-files.jsonl`, one [`TurnFiles`] a turn that
//! had files, keyed by the turn's `turn_id`. [`append`] writes one line and
//! [`fill`] puts the notes back on the loaded turns. The notes are a
//! convenience: neither function can fail an ask. A file that is absent,
//! unreadable or corrupt costs only the replayed file lines.
//! Test: `super::tests::attachments_notes_tests` — the whole module.

use std::collections::HashMap;
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::attachments_input::{AttachmentNote, MAX_ATTACHMENTS_PER_ASK};
use super::{TurnLog, TurnRecord};

/// File name of the notes inside the home's `stores/` directory.
pub const TURN_FILES_LOG: &str = "ask-turn-files.jsonl";

/// The most of the file's end one ask reads: well over a thousand turns.
const MAX_READ: u64 = 1024 * 1024;

/// The files of one turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct TurnFiles {
    /// [`TurnRecord::turn_id`] of the turn.
    turn_id: String,
    /// One note a file, in request order.
    files: Vec<AttachmentNote>,
}

/// The notes file beside `log`.
fn path_beside(log: &TurnLog) -> PathBuf {
    log.path().with_file_name(TURN_FILES_LOG)
}

/// Open `path` as a regular file. A symlink, FIFO or device is an error, so
/// no ask waits on one.
fn open(path: &Path, options: &mut std::fs::OpenOptions) -> std::io::Result<std::fs::File> {
    let file = options
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if file.metadata()?.is_file() {
        Ok(file)
    } else {
        Err(std::io::Error::other("not a regular file"))
    }
}

/// Add `files` for turn `turn_id`; nothing for a turn without files.
///
/// What: one `write_all` on an append-only handle. A failure is one warning:
/// the turn is already logged and its answer stands.
/// Test: `super::tests::attachments_notes_tests::lost_notes_never_block_an_ask`.
pub(super) fn append(log: &TurnLog, turn_id: Option<&str>, files: &[AttachmentNote]) {
    let Some(turn_id) = turn_id.filter(|_| !files.is_empty()) else {
        return;
    };
    let path = path_beside(log);
    let line = TurnFiles {
        turn_id: turn_id.to_string(),
        files: files.to_vec(),
    };
    let written = serde_json::to_string(&line)
        .map_err(std::io::Error::from)
        .and_then(|line| {
            let mut file = open(&path, std::fs::OpenOptions::new().create(true).append(true))?;
            file.write_all(format!("{line}\n").as_bytes())
        });
    if let Err(e) = written {
        tracing::warn!(path = %path.display(), error = %e, "ask: the turn's file notes were not kept");
    }
}

/// Put the kept notes on `turns` by `turn_id`; the turns stay as they are
/// where there is none or it cannot be read.
/// Test: `super::tests::attachments_notes_tests::lost_notes_never_block_an_ask`,
/// `super::tests::attachments_notes_tests::a_bad_line_costs_only_its_own_turn`.
pub(super) fn fill(log: &TurnLog, turns: &mut [TurnRecord]) {
    let path = path_beside(log);
    let raw = match read_tail(&path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "ask: the file notes of earlier turns could not be read");
            return;
        }
    };
    let mut notes = parse(&raw);
    for turn in turns {
        if let Some(files) = turn.turn_id.as_deref().and_then(|id| notes.remove(id)) {
            turn.attachments = files;
        }
    }
}

/// The last [`MAX_READ`] bytes of `path`.
fn read_tail(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut file = open(path, std::fs::OpenOptions::new().read(true))?;
    let len = file.metadata()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(MAX_READ)))?;
    let mut raw = Vec::new();
    file.take(MAX_READ).read_to_end(&mut raw)?;
    Ok(raw)
}

/// The notes by turn id. A line that is not one [`TurnFiles`], a cut first
/// line included, is skipped; at most [`MAX_ATTACHMENTS_PER_ASK`] a turn.
fn parse(raw: &[u8]) -> HashMap<String, Vec<AttachmentNote>> {
    let mut notes = HashMap::new();
    let mut skipped = 0_usize;
    for line in raw.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
        match serde_json::from_slice::<TurnFiles>(line) {
            Ok(mut turn) => {
                turn.files.truncate(MAX_ATTACHMENTS_PER_ASK);
                notes.insert(turn.turn_id, turn.files);
            }
            Err(_) => skipped += 1,
        }
    }
    if skipped > 0 {
        tracing::warn!(skipped, "ask: unreadable file notes were skipped");
    }
    notes
}
