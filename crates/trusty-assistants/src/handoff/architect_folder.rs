//! What the Architect's own files say about a sent message (#14492).
//!
//! Why: the Architect's bridge answers "pending" also when its reply file
//! cannot be read, so its reply tool cannot tell "no answer yet" from "not
//! known". The state of a request must never be a guess.
//! What: [`ArchitectFolder`] names three files and only ever reads them:
//! the replies (`mcp-replies.jsonl`), the live tasks (`state.json`) and the
//! finished ones (`archive.jsonl`).
//! - [`ArchitectFolder::replies_after`] reads the replies from a
//!   [`Position`], the byte after the last whole line read before. The reply
//!   file is large and only grows, so a pass reads only what is new. A
//!   position also holds a digest of the bytes before it. When the file is
//!   shorter than the position, or those bytes differ, the file was cut or
//!   replaced: it is read again from its start. The caller drops a reply it
//!   already has, so nothing is shown twice.
//! - [`ArchitectFolder::tasks`] gives the state of a task id. The Architect
//!   uses an id again in a later period, so an archived task counts as closed
//!   only when it was closed after the message was sent.
//!
//! Every error names the file, never its path.
//! Test: `super::tests::architect_folder_tests` — the whole module.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use chrono::{DateTime, NaiveDateTime, Utc};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The environment variable that names the Architect's checkout; the bridge
/// reads the same one.
pub const ENV_ARCHITECT_DIR: &str = "ARCHITECT_PROJECT_DIR";

/// The Architect's reply file, in its inbox.
pub const REPLIES_FILE: &str = "mcp-replies.jsonl";

/// The Architect's live tasks.
pub const STATE_FILE: &str = "state.json";

/// The Architect's finished tasks.
pub const ARCHIVE_FILE: &str = "archive.jsonl";

/// The task files' folder in the checkout.
const TASKS_DIR: &str = "local/il/.trusty-mpm/datg";

/// The `from` of a reply the Architect wrote.
const ARCHITECT: &str = "architect";

/// How many bytes before a [`Position`] its digest covers.
const MARK_BYTES: u64 = 256;

/// Where the Architect's files are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchitectFolder {
    inbox: PathBuf,
    tasks: PathBuf,
}

/// How far a reply file has been read.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Position {
    /// The byte after the last whole line read.
    pub offset: u64,
    /// The digest of the bytes just before `offset`.
    pub mark: String,
    /// The lines before `offset` that did not parse; nobody reads them again.
    #[serde(default)]
    pub skipped: usize,
}

/// One reply of the Architect.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Reply {
    pub ts: String,
    pub id: String,
    pub from: String,
    pub text: String,
}

/// What [`ArchitectFolder::replies_after`] found.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct NewReplies {
    /// The replies to the wanted ids, in file order.
    pub replies: Vec<Reply>,
    /// Where the next read starts.
    pub position: Position,
    /// Lines of this read that do not parse.
    pub bad: usize,
    /// The file was cut or replaced, so it was read from its start.
    pub restarted: bool,
}

/// The states of the Architect's tasks.
#[derive(Debug, Default)]
pub struct TaskStates {
    live: HashMap<String, String>,
    /// The latest close of each archived id.
    archived: HashMap<String, DateTime<Utc>>,
}

#[derive(Deserialize)]
struct StateFile {
    tasks: Vec<TaskRow>,
}

#[derive(Deserialize)]
struct TaskRow {
    id: String,
    status: String,
}

#[derive(Deserialize)]
struct ArchiveRow {
    kind: String,
    #[serde(default)]
    closed_at: Option<String>,
    item: ArchivedItem,
}

#[derive(Deserialize)]
struct ArchivedItem {
    #[serde(default)]
    id: Option<String>,
}

/// `<file> could not be read: <why>`, with no path.
fn unread(file: &str, why: impl std::fmt::Display) -> String {
    format!("{file} could not be read: {why}")
}

/// `path` opened for reading, only when it is a regular file.
fn open_regular(path: &Path, file: &str) -> Result<File, String> {
    // Checked before the open: opening a FIFO would wait for a writer.
    let meta = std::fs::metadata(path).map_err(|e| unread(file, e.kind()))?;
    if !meta.is_file() {
        return Err(unread(file, "not a regular file"));
    }
    File::open(path).map_err(|e| unread(file, e.kind()))
}

/// Call `each` with every whole line of `reader`, without its newline; the
/// bytes those lines take. A last line without a newline is still being
/// written and is left for the next read.
fn whole_lines(
    reader: &mut impl BufRead,
    file: &str,
    mut each: impl FnMut(&[u8]),
) -> Result<u64, String> {
    let (mut taken, mut line) = (0, Vec::new());
    loop {
        line.clear();
        let n = reader
            .read_until(b'\n', &mut line)
            .map_err(|e| unread(file, e.kind()))?;
        if line.pop() != Some(b'\n') {
            return Ok(taken);
        }
        taken += n as u64;
        if !line.iter().all(u8::is_ascii_whitespace) {
            each(&line);
        }
    }
}

/// The digest of the [`MARK_BYTES`] before `offset`.
fn mark_at(file: &mut File, offset: u64) -> std::io::Result<String> {
    let from = offset.saturating_sub(MARK_BYTES);
    file.seek(SeekFrom::Start(from))?;
    let mut bytes = Vec::new();
    file.take(offset - from).read_to_end(&mut bytes)?;
    Ok(format!("{:x}", Sha256::digest(&bytes)))
}

/// A close time as the Architect writes it, to the minute, or RFC 3339.
fn close_time(at: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(at)
        .map(|t| t.with_timezone(&Utc))
        .ok()
        .or_else(|| {
            NaiveDateTime::parse_from_str(at, "%Y-%m-%dT%H:%MZ")
                .ok()
                .map(|t| t.and_utc())
        })
}

impl ArchitectFolder {
    /// The files of the checkout `root`.
    pub fn at(root: &Path) -> Self {
        Self {
            inbox: root.join("inbox"),
            tasks: root.join(TASKS_DIR),
        }
    }

    /// The files the bridge uses, by the same variables.
    ///
    /// What: [`ENV_ARCHITECT_DIR`] names the checkout; `ARCHITECT_INBOX_DIR`,
    /// else `SUPERVISOR_INBOX_DIR`, moves the inbox. With no checkout named
    /// this is an error and nothing is sent: the bridge would take its working
    /// directory, queue the message there and answer with an id, and nobody
    /// would read it.
    ///
    /// # Errors
    ///
    /// [`ENV_ARCHITECT_DIR`] is unset or empty.
    /// Test: `super::tests::architect_folder_tests::with_no_folder_named_there_is_no_folder`.
    pub fn from_env(env: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let set = |name: &str| env(name).filter(|v| !v.trim().is_empty());
        let root = set(ENV_ARCHITECT_DIR).ok_or_else(|| {
            format!(
                "{ENV_ARCHITECT_DIR} is not set for this assistant, so the Architect is not known"
            )
        })?;
        let mut folder = Self::at(Path::new(&root));
        if let Some(inbox) = set("ARCHITECT_INBOX_DIR").or_else(|| set("SUPERVISOR_INBOX_DIR")) {
            folder.inbox = PathBuf::from(inbox);
        }
        Ok(folder)
    }

    /// The Architect's replies to `ids` after `from`, read from the file's
    /// start when `from` is `None` or no longer fits the file.
    ///
    /// # Errors
    ///
    /// The file is missing, is not a regular file, or a read failed.
    /// Test: `super::tests::architect_folder_tests::only_what_is_new_is_read`,
    /// `super::tests::architect_folder_tests::a_cut_or_replaced_file_is_read_from_its_start`,
    /// `super::tests::architect_folder_tests::a_line_still_being_written_waits`.
    pub fn replies_after(
        &self,
        from: Option<&Position>,
        ids: &HashSet<&str>,
    ) -> Result<NewReplies, String> {
        let io = |e: std::io::Error| unread(REPLIES_FILE, e.kind());
        let mut file = open_regular(&self.inbox.join(REPLIES_FILE), REPLIES_FILE)?;
        let len = file.metadata().map_err(io)?.len();
        let fits = match from {
            Some(p) => p.offset <= len && mark_at(&mut file, p.offset).map_err(io)? == p.mark,
            None => false,
        };
        let start = from.filter(|_| fits).map_or(0, |p| p.offset);
        file.seek(SeekFrom::Start(start)).map_err(io)?;
        let mut found = NewReplies {
            restarted: from.is_some() && !fits,
            ..NewReplies::default()
        };
        let mut reader = BufReader::new(file);
        let taken = whole_lines(
            &mut reader,
            REPLIES_FILE,
            |line| match serde_json::from_slice::<Reply>(line) {
                Ok(r) if r.from == ARCHITECT && ids.contains(r.id.as_str()) => {
                    found.replies.push(r);
                }
                Ok(_) => {}
                Err(_) => found.bad += 1,
            },
        )?;
        let offset = start + taken;
        let mark = mark_at(&mut reader.into_inner(), offset).map_err(io)?;
        let earlier = from.filter(|_| fits).map_or(0, |p| p.skipped);
        let skipped = earlier + found.bad;
        found.position = Position {
            offset,
            mark,
            skipped,
        };
        Ok(found)
    }

    /// The states of the Architect's tasks, or why they are not known.
    ///
    /// # Errors
    ///
    /// Either file is missing or holds a line that does not parse; a partial
    /// answer would show a closed task as open.
    /// Test: `super::tests::architect_folder_tests::a_task_is_closed_only_when_it_closed_after_the_message`,
    /// `super::tests::architect_folder_tests::a_task_file_that_cannot_be_read_is_an_error`.
    pub fn tasks(&self) -> Result<TaskStates, String> {
        let state: StateFile = parse(&self.tasks.join(STATE_FILE), STATE_FILE)?;
        let live = state.tasks.into_iter().map(|t| (t.id, t.status)).collect();
        let file = open_regular(&self.tasks.join(ARCHIVE_FILE), ARCHIVE_FILE)?;
        let (mut archived, mut bad) = (HashMap::new(), 0);
        whole_lines(&mut BufReader::new(file), ARCHIVE_FILE, |line| {
            let Ok(row) = serde_json::from_slice::<ArchiveRow>(line) else {
                bad += 1;
                return;
            };
            if row.kind != "task" {
                return;
            }
            let at = row.closed_at.as_deref().and_then(close_time);
            let (Some(id), Some(at)) = (row.item.id, at) else {
                bad += 1;
                return;
            };
            let latest = archived.entry(id).or_insert(at);
            *latest = at.max(*latest);
        })?;
        if bad > 0 {
            return Err(unread(ARCHIVE_FILE, format!("{bad} bad lines")));
        }
        Ok(TaskStates { live, archived })
    }
}

/// The JSON file at `path`.
fn parse<T: DeserializeOwned>(path: &Path, file: &str) -> Result<T, String> {
    let reader = BufReader::new(open_regular(path, file)?);
    serde_json::from_reader(reader).map_err(|_| unread(file, "not the expected JSON"))
}

impl TaskStates {
    /// Whether task `id` was closed after `sent`.
    ///
    /// What: a date part after `@` is dropped, since the task files hold ids
    /// without one. A live task is closed only by a status other than `open`
    /// and `parked`. Close times are to the minute, so a close in the minute
    /// of the message counts.
    /// Test: `super::tests::architect_folder_tests::a_task_is_closed_only_when_it_closed_after_the_message`.
    pub fn closed_since(&self, id: &str, sent: DateTime<Utc>) -> bool {
        let id = id.split('@').next().unwrap_or(id);
        if let Some(status) = self.live.get(id) {
            return !matches!(status.as_str(), "open" | "parked");
        }
        self.archived
            .get(id)
            .is_some_and(|at| at.timestamp() + 59 >= sent.timestamp())
    }
}
