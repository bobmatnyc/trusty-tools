//! The record of one separate run, `<users>/runs/<request id>/run.json` (#13886).
//!
//! Why: the record is the only thing that lets a run read anything, so it is
//! made once per request, for one known sender, and every field is checked
//! again each time a hook reads it.
//! What: [`create`] makes the record's folder, the files the run may read and
//! the run folder; [`advance`] is the only change of state. Folders are 0700
//! and files 0600. Both work under the users directory's lock.
//! Test: `tests/secondary_run_record.rs`.

use std::fmt;
use std::fs::{DirBuilder, OpenOptions, Permissions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::locked;
use crate::secondary::audit::audit;
use crate::secondary::decide::{Decision, burst_denies};
use crate::secondary::pyerr::PyErr;
use crate::secondary::registry::match_sender;
use crate::secondary::sender::is_handle;
use crate::secondary::text::sensitive_path;
use crate::secondary::time::{Stamp, parse_ts};
use crate::sha256::sha256_hex;

const VERSION: u32 = 1;
/// How long a change of a record waits for a hook.
const LOCK_WAIT: Duration = Duration::from_secs(2);
/// The longest life of a record, in seconds.
const MAX_SECONDS: i64 = 600;
/// The largest file a run may read, in bytes.
pub const MAX_FILE: u64 = 1024 * 1024;

/// Where a request stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// Recorded; nothing has started.
    Received,
    /// The program tests its own guard; every call is denied and none counts.
    Checking,
    /// The only state in which a call can be allowed.
    Running,
    /// Closed: the answer went out.
    Sent,
    /// Closed: the answer was kept back.
    Held,
    /// Closed: over the time limit.
    Timeout,
    /// Closed: stopped by the owner.
    Cancelled,
    /// Closed: never started.
    Refused,
}

impl State {
    /// Whether a record in `self` may change to `to`; never from a closed state.
    pub fn can_become(self, to: Self) -> bool {
        matches!(
            (self, to),
            (Self::Received, Self::Checking | Self::Refused)
                | (Self::Checking, Self::Running | Self::Held)
                | (
                    Self::Running,
                    Self::Sent | Self::Held | Self::Timeout | Self::Cancelled
                )
        )
    }
}

impl fmt::Display for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Received => "received",
            Self::Checking => "checking",
            Self::Running => "running",
            Self::Sent => "sent",
            Self::Held => "held",
            Self::Timeout => "timeout",
            Self::Cancelled => "cancelled",
            Self::Refused => "refused",
        })
    }
}

/// Why a record was not made, read or changed.
#[derive(Debug, thiserror::Error)]
pub enum RunError {
    /// A field that breaks its rule, by name.
    #[error("bad {0}")]
    Field(&'static str),
    /// The sender gets no run: `registry`, `sender` or `suspended`.
    #[error("refused: {0}")]
    Refused(&'static str),
    /// The request id has a folder already: a request runs once.
    #[error("this request id was used before")]
    Repeated,
    /// A change of state that [`State::can_become`] does not allow.
    #[error("a record in state {from} cannot become {to}")]
    Transition {
        /// The state it has.
        from: State,
        /// The state asked for.
        to: State,
    },
    /// The file system, the lock or the audit log.
    #[error(transparent)]
    Fault(#[from] PyErr),
}

/// One file the run may read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileRef {
    /// Its name in the source folder and in the run folder.
    pub name: String,
    /// The SHA-256 of its content, lowercase hex.
    pub sha256: String,
}

/// `run.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    /// The format, 1.
    pub version: u32,
    /// The request, and the name of the record's folder.
    pub request_id: String,
    /// The registered name of the sender.
    pub user: String,
    /// The sender, `users/<id>`.
    pub sender_id: String,
    /// The channel's kind.
    pub channel: String,
    /// The channel's id.
    pub space: String,
    /// When the record was made.
    pub received: String,
    /// When it stops allowing anything.
    pub expires: String,
    /// Where the request stands.
    pub state: State,
    /// The one Claude Code session it belongs to.
    pub session_id: String,
    /// The run's working directory.
    pub run_dir: String,
    /// Where `run-start` copies the files from.
    pub source_dir: String,
    /// The files the run may read.
    pub files: Vec<FileRef>,
    /// When the state last changed.
    pub changed: String,
    /// One internal reason per change that gave one.
    pub why: Vec<String>,
}

/// What [`create`] needs.
#[derive(Debug, Clone, Copy)]
pub struct NewRun<'a> {
    /// `[A-Za-z0-9][A-Za-z0-9_-]{0,63}`, used once.
    pub request_id: &'a str,
    /// The channel's sender, if the message has one.
    pub sender_id: Option<&'a str>,
    /// The channel's kind.
    pub channel: &'a str,
    /// The channel's id.
    pub space: &'a str,
    /// The session id Claude Code will get.
    pub session_id: &'a str,
    /// The life of the record, 1 to 600 seconds.
    pub seconds: i64,
    /// A folder that does not exist yet, in resolved form; [`create`] makes it.
    pub run_dir: &'a Path,
    /// Name and content of each file, at most [`MAX_FILE`] bytes each.
    pub files: &'a [(&'a str, &'a [u8])],
}

fn bad(field: &'static str) -> RunError {
    RunError::Field(field)
}

pub(super) fn os(path: &Path, e: &std::io::Error) -> PyErr {
    PyErr::os(e, &path.to_string_lossy())
}

/// Whether `s` is `[A-Za-z0-9][A-Za-z0-9_-]{0,63}`.
pub(super) fn is_id(s: &str) -> bool {
    is_handle(s) && !s.contains('.')
}

/// The users directory in resolved form; it must be absolute.
pub(super) fn resolved(users: &Path) -> Result<PathBuf, RunError> {
    if !users.is_absolute() {
        return Err(bad("users directory"));
    }
    Ok(users.canonicalize().map_err(|e| os(users, &e))?)
}

/// `<users>/runs/<id>`.
pub(super) fn state_dir(users: &Path, id: &str) -> PathBuf {
    users.join("runs").join(id)
}

/// Whether `path` is a real folder that only its owner can use.
pub(super) fn is_private_dir(path: &Path) -> bool {
    path.symlink_metadata()
        .is_ok_and(|m| m.is_dir() && m.mode() & 0o077 == 0)
}

fn make_dir(path: &Path) -> std::io::Result<()> {
    DirBuilder::new().mode(0o700).create(path)
}

/// Why: a link or a special file could show other content than the one that was
/// checked, or block the reader.
/// What: the content of a regular file with one link and at most [`MAX_FILE`]
/// bytes, opened without following a symlink and without waiting.
/// Test: `only_a_plain_small_file_is_read`.
///
/// # Errors
/// `Field("file")` for any other kind of file; the error of the open or the read.
pub(super) fn read_plain(path: &Path) -> Result<Vec<u8>, RunError> {
    let mut opts = OpenOptions::new();
    let file = opts
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| os(path, &e))?;
    let meta = file.metadata().map_err(|e| os(path, &e))?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err(bad("file"));
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| os(path, &e))?;
    if bytes.len() as u64 > MAX_FILE {
        return Err(bad("file"));
    }
    Ok(bytes)
}

/// Writes a new file with exactly `mode`; a file it cannot finish is removed,
/// one that was there stays and is an error.
pub(super) fn put(path: &Path, bytes: &[u8], mode: u32) -> Result<(), RunError> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)
        .map_err(|e| os(path, &e))?;
    let done = file
        .write_all(bytes)
        .and_then(|()| file.set_permissions(Permissions::from_mode(mode)))
        .and_then(|()| file.sync_all());
    done.map_err(|e| {
        // The write's error is the one to report.
        let _ = std::fs::remove_file(path);
        os(path, &e).into()
    })
}

/// Writes `run.json` as a whole file or not at all.
fn save(dir: &Path, rec: &Record) -> Result<(), RunError> {
    let (path, tmp) = (dir.join("run.json"), dir.join("run.json.new"));
    let text = serde_json::to_string_pretty(rec).map_err(|_| bad("record"))?;
    // One that a crash left behind; the caller holds the lock.
    crate::secondary::fsio::unlink(&tmp, true)?;
    put(&tmp, text.as_bytes(), 0o600)?;
    Ok(std::fs::rename(&tmp, &path).map_err(|e| os(&path, &e))?)
}

/// Why: a record is only as good as its last check, so every reader checks all.
/// What: the record of `id` in the resolved `users`, from private folders and a
/// plain file, with every field valid.
/// Test: `a_changed_record_does_not_load`.
///
/// # Errors
/// `Field` for a broken rule; the error of the read.
pub(super) fn load(users: &Path, id: &str) -> Result<Record, RunError> {
    if !is_id(id) {
        return Err(bad("request_id"));
    }
    let dir = state_dir(users, id);
    if !is_private_dir(&users.join("runs")) || !is_private_dir(&dir) {
        return Err(bad("record folder"));
    }
    let bytes = read_plain(&dir.join("run.json"))?;
    let rec: Record = serde_json::from_slice(&bytes).map_err(|_| bad("record"))?;
    rec.check(users, id)?;
    Ok(rec)
}

impl Record {
    /// Every rule a field has by itself. The sender and the user are checked
    /// against the registry, the run folder each time it is used.
    fn check(&self, users: &Path, id: &str) -> Result<(), RunError> {
        let need = |ok: bool, field| if ok { Ok(()) } else { Err(bad(field)) };
        need(self.version == VERSION, "version")?;
        need(is_id(id) && self.request_id == id, "request_id")?;
        need(is_id(&self.session_id), "session_id")?;
        need(is_handle(&self.channel), "channel")?;
        let plain = |t: &str| !t.is_empty() && t.len() <= 255 && !t.chars().any(char::is_control);
        need(plain(&self.space), "space")?;
        let at = |t: &str, field| parse_ts(t).map(Stamp::instant).map_err(|_| bad(field));
        let life = at(&self.expires, "expires")?.saturating_sub(at(&self.received, "received")?);
        need(life > 0 && life <= MAX_SECONDS * 1_000_000, "expires")?;
        at(&self.changed, "changed")?;
        let run_dir = Path::new(&self.run_dir);
        let apart = !run_dir.starts_with(users) && !users.starts_with(run_dir);
        need(run_dir.is_absolute() && apart, "run_dir")?;
        let source = state_dir(users, id).join("files");
        need(Path::new(&self.source_dir) == source, "source_dir")?;
        for (i, f) in self.files.iter().enumerate() {
            let low = f.name.to_lowercase();
            // One comparison for every disk: macOS sees `A` and `a` as one file.
            let twice = self.files[..i].iter().any(|o| o.name.to_lowercase() == low);
            let name = plain(&f.name) && !f.name.contains('/') && f.name != "." && f.name != "..";
            need(name && !twice && !sensitive_path(&low), "files")?;
            let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
            need(f.sha256.len() == 64 && f.sha256.bytes().all(hex), "files")?;
        }
        Ok(())
    }
}

/// Why: SU-22 wants a trace of every request, also of a sender who gets no run,
/// and it must not count toward anyone's suspension.
/// What: one row in the shared `audit.jsonl`, without text and, for a refusal,
/// without a user.
/// Test: `a_request_and_a_refused_sender_leave_a_row_without_text`.
fn request_row(users: &Path, m: &NewRun<'_>, dec: Decision, now: Stamp) -> Result<(), PyErr> {
    let dec = Decision {
        request_id: m.request_id.to_owned(),
        channel: m.channel.to_owned(),
        ..dec
    };
    audit(users, &dec, "", now)
}

/// Why: a run may only start for one known, active sender in that sender's own
/// channel, and once per request id.
/// What: checks every field, then the sender (`match_sender`) and
/// `burst.json`. It makes `<users>/runs/<id>` with the files, the run folder,
/// an empty `guard.jsonl` and `run.json` in state `received`, and writes the
/// request's audit row. A refused sender gets a row and no record. On any
/// error nothing it made stays.
/// Test: `a_new_record_has_private_folders_and_files`,
/// `every_invalid_field_is_refused_and_leaves_nothing`,
/// `a_request_id_is_used_once`, `a_suspended_user_gets_no_record`.
///
/// # Errors
/// Each [`RunError`] but `Transition`.
pub fn create(users: &Path, m: &NewRun<'_>) -> Result<Record, RunError> {
    let users = &resolved(users)?;
    locked(users, LOCK_WAIT, || create_locked(users, m))?
}

fn create_locked(users: &Path, m: &NewRun<'_>) -> Result<Record, RunError> {
    let now = Stamp::now_utc();
    if !(1..=MAX_SECONDS).contains(&m.seconds) {
        return Err(bad("expires"));
    }
    if m.files.iter().any(|(_, b)| b.len() as u64 > MAX_FILE) {
        return Err(bad("files"));
    }
    let dir = state_dir(users, m.request_id);
    let source = dir.join("files");
    let text = |p: &Path, field| p.to_str().map(str::to_owned).ok_or_else(|| bad(field));
    let mut rec = Record {
        version: VERSION,
        request_id: m.request_id.to_owned(),
        user: String::new(),
        sender_id: m.sender_id.unwrap_or_default().to_owned(),
        channel: m.channel.to_owned(),
        space: m.space.to_owned(),
        received: now.iso(),
        expires: now.plus_seconds(m.seconds).iso(),
        state: State::Received,
        session_id: m.session_id.to_owned(),
        run_dir: text(m.run_dir, "run_dir")?,
        source_dir: text(&source, "source_dir")?,
        files: m
            .files
            .iter()
            .map(|(name, bytes)| FileRef {
                name: (*name).to_owned(),
                sha256: sha256_hex(bytes),
            })
            .collect(),
        changed: now.iso(),
        why: Vec::new(),
    };
    rec.check(users, m.request_id)?;
    free_run_dir(m.run_dir)?;

    let refuse = |rule: &str, code: &'static str| match request_row(
        users,
        m,
        Decision::new("deny", rule, code),
        now,
    ) {
        Ok(()) => RunError::Refused(code),
        Err(e) => e.into(),
    };
    let user = match_sender(users, m.sender_id, m.channel, m.space)
        .map_err(|_| refuse("SU-20", "registry"))?
        .ok_or_else(|| refuse("SU-18", "sender"))?;
    if burst_denies(users, &user, "").is_some() {
        return Err(refuse("SU-22", "suspended"));
    }
    rec.user = user;

    let runs = users.join("runs");
    if !runs.exists() {
        make_dir(&runs).map_err(|e| os(&runs, &e))?;
    }
    if !is_private_dir(&runs) {
        return Err(bad("record folder"));
    }
    match make_dir(&dir) {
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Err(RunError::Repeated),
        made => made.map_err(|e| os(&dir, &e))?,
    }
    let mut made = Made(vec![dir.clone()]);
    make_dir(&source).map_err(|e| os(&source, &e))?;
    for (name, bytes) in m.files {
        put(&source.join(name), bytes, 0o600)?;
    }
    put(&dir.join("guard.jsonl"), b"", 0o600)?;
    make_dir(m.run_dir).map_err(|e| os(m.run_dir, &e))?;
    made.0.push(m.run_dir.to_owned());
    let mut row = Decision::new("allow", "SU-18", "request");
    row.user.clone_from(&rec.user);
    request_row(users, m, row, now)?;
    save(&dir, &rec)?;
    made.0.clear();
    Ok(rec)
}

/// The folders one [`create`] made; dropped, it removes them.
struct Made(Vec<PathBuf>);

impl Drop for Made {
    fn drop(&mut self) {
        for dir in &self.0 {
            // What stays has no `run.json`, so it allows nothing.
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// `dir` can be made: nothing is there, and its parent is in resolved form.
fn free_run_dir(dir: &Path) -> Result<(), RunError> {
    let real = dir
        .parent()
        .and_then(|p| p.canonicalize().ok())
        .zip(dir.file_name())
        .map(|(p, name)| p.join(name));
    // Text, not `Path`: `Path` reads `a//b` and `a/./b` as `a/b`.
    let same = real.is_some_and(|r| r.as_os_str() == dir.as_os_str());
    if same && dir.symlink_metadata().is_err() {
        Ok(())
    } else {
        Err(bad("run_dir"))
    }
}

/// Why: a closed request must stay closed, and no state may be skipped.
/// What: the record of `id` in state `to`, with `why`, an internal reason that
/// must hold no text of the request, unless it is empty.
/// Test: `only_the_planned_changes_of_state_are_possible`.
///
/// # Errors
/// `Transition` for a change that [`State::can_become`] does not allow; else as
/// for reading and writing the record.
pub fn advance(users: &Path, id: &str, to: State, why: &str) -> Result<Record, RunError> {
    let users = &resolved(users)?;
    locked(users, LOCK_WAIT, || {
        let mut rec = load(users, id)?;
        if !rec.state.can_become(to) {
            return Err(RunError::Transition {
                from: rec.state,
                to,
            });
        }
        rec.state = to;
        rec.changed = Stamp::now_utc().iso();
        if !why.is_empty() {
            rec.why.push(why.to_owned());
        }
        save(&state_dir(users, id), &rec)?;
        Ok(rec)
    })?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_plain_small_file_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        put(&at("good"), b"text", 0o400).unwrap();
        assert_eq!(read_plain(&at("good")).unwrap(), b"text");
        // An existing file is never written over.
        assert!(put(&at("good"), b"other", 0o400).is_err());
        assert_eq!(read_plain(&at("good")).unwrap(), b"text");

        std::os::unix::fs::symlink(at("good"), at("symlink")).unwrap();
        let largest = usize::try_from(MAX_FILE).unwrap();
        put(&at("largest"), &vec![b'a'; largest], 0o600).unwrap();
        put(&at("large"), &vec![b'a'; largest + 1], 0o600).unwrap();
        put(&at("one"), b"text", 0o600).unwrap();
        std::fs::hard_link(at("one"), at("two")).unwrap();
        assert!(read_plain(&at("largest")).is_ok());
        for bad in ["symlink", "large", "one", "two", "none", "."] {
            assert!(read_plain(&at(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_changed_record_does_not_load() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let users = root.join("users");
        make_dir(&users).unwrap();
        let registry = r#"{"version": 1, "enabled": true, "users": [{"name": "zz",
            "status": "active", "sessions": [], "classes": [], "sender_id": "users/zz-1",
            "channels": [{"kind": "g", "id": "sp"}]}]}"#;
        std::fs::write(users.join("registry.json"), registry).unwrap();
        let run_dir = root.join("run");
        let new = NewRun {
            request_id: "r1",
            sender_id: Some("users/zz-1"),
            channel: "g",
            space: "sp",
            session_id: "s1",
            seconds: 60,
            run_dir: &run_dir,
            files: &[("a.txt", b"text")],
        };
        let rec = create(&users, &new).unwrap();
        assert_eq!(load(&users, "r1").unwrap(), rec);
        let file = state_dir(&users, "r1").join("run.json");
        let text = std::fs::read_to_string(&file).unwrap();
        for (from, to) in [
            ("\"version\": 1", "\"version\": 2"),
            ("\"version\": 1", "\"version\": 1, \"tools\": []"),
            ("\"r1\"", "\"r2\""),
            ("\"received\"", "\"open\""),
            ("\"a.txt\"", "\"../a.txt\""),
            ("\"a.txt\"", "\"secret.txt\""),
            ("users/runs/r1/files", "users/runs/r2/files"),
            ("{", ""),
        ] {
            let changed = text.replacen(from, to, 1);
            assert_ne!(changed, text, "{from}");
            std::fs::write(&file, changed).unwrap();
            assert!(load(&users, "r1").is_err(), "{from} to {to}");
        }
        std::fs::write(&file, &text).unwrap();
        assert_eq!(load(&users, "r1").unwrap(), rec);
        std::fs::set_permissions(users.join("runs"), Permissions::from_mode(0o755)).unwrap();
        assert!(load(&users, "r1").is_err());
    }
}
