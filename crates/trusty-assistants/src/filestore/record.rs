//! The file store's record: one SQLite file per assistant, outside the store.
//!
//! Why: the record says what changed in the store, when and by whom, so a
//! restore from backup can be checked by sha256. It lives in the assistant's
//! ta home, so Finder, SMB and the scan never see it.
//! What: [`Record::open`] creates `<home>/filestore/` (0700) and
//! `filestore.sqlite3` (0600, never through a link) and the schema: `files`
//! (current state), `changes` (append-only log) and `meta` (the baseline
//! mark). Every write goes through one `BEGIN IMMEDIATE` transaction
//! ([`Tx`]); a busy or locked database is [`FileStoreError::Locked`], and a
//! transaction that is dropped uncommitted rolls back.
//! Test: `super::tests::the_record_is_private_and_outside_the_store`,
//! `super::tests::a_locked_record_is_an_error_and_state_does_not_advance`,
//! `super::tests::pruning_drops_rows_past_the_age_or_count_bound`.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, ErrorCode, Transaction, TransactionBehavior, params};

use super::{FileStoreError, PruneBounds, RECORD_FILE};

/// The schema; every statement is idempotent.
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS files (
    path TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    size INTEGER NOT NULL,
    mtime_ns INTEGER NOT NULL,
    sha256 TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS changes (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    at INTEGER NOT NULL,
    kind TEXT NOT NULL,
    path TEXT NOT NULL,
    old_path TEXT,
    size INTEGER,
    sha256 TEXT,
    prev_sha256 TEXT,
    mtime_ns INTEGER,
    who TEXT NOT NULL,
    scan_id TEXT
);
CREATE INDEX IF NOT EXISTS changes_at ON changes(at);
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
";

/// The `meta` key set once the first scan wrote its baseline.
const BASELINE_KEY: &str = "baselined_at";

/// What a tracked path is: a regular file or a symbolic link (never followed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Link,
}

impl EntryKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Link => "link",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "file" => Some(Self::File),
            "link" => Some(Self::Link),
            _ => None,
        }
    }
}

/// One `files` row: the current state of one path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRow {
    pub kind: EntryKind,
    /// Bytes; for a link, the length of its target.
    pub size: u64,
    pub mtime_ns: i64,
    /// Hex sha256 of the content; for a link, of its target path.
    pub sha256: String,
}

/// The kind of one `changes` row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    /// The first scan; `size` holds the number of tracked paths.
    Baseline,
    Add,
    Modify,
    Delete,
    /// A delete and an add with the same sha256 in one scan.
    Rename,
}

impl ChangeKind {
    /// The stored and printed name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Baseline => "baseline",
            Self::Add => "add",
            Self::Modify => "modify",
            Self::Delete => "delete",
            Self::Rename => "rename",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        [
            Self::Baseline,
            Self::Add,
            Self::Modify,
            Self::Delete,
            Self::Rename,
        ]
        .into_iter()
        .find(|k| k.as_str() == raw)
    }
}

/// Who made a change: ta's writer, or anything else the scan found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Who {
    Assistant,
    Outside,
}

impl Who {
    /// The stored and printed name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Assistant => "assistant",
            Self::Outside => "outside",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "assistant" => Some(Self::Assistant),
            "outside" => Some(Self::Outside),
            _ => None,
        }
    }
}

/// One `changes` row as read back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub seq: i64,
    /// Unix milliseconds, UTC.
    pub at_ms: i64,
    pub kind: ChangeKind,
    pub path: String,
    pub old_path: Option<String>,
    pub size: Option<u64>,
    pub sha256: Option<String>,
    pub prev_sha256: Option<String>,
    pub mtime_ns: Option<i64>,
    pub who: Who,
    pub scan_id: Option<String>,
}

/// One `changes` row to append.
#[derive(Debug, Clone)]
pub(crate) struct NewChange<'a> {
    pub kind: ChangeKind,
    pub path: &'a str,
    pub old_path: Option<&'a str>,
    pub size: Option<u64>,
    pub sha256: Option<&'a str>,
    pub prev_sha256: Option<&'a str>,
    pub mtime_ns: Option<i64>,
    pub who: Who,
    pub scan_id: Option<&'a str>,
}

/// An open record.
#[derive(Debug)]
pub struct Record {
    conn: Connection,
    path: PathBuf,
}

/// A busy or locked database is [`FileStoreError::Locked`]; anything else is
/// [`FileStoreError::Sql`].
pub(crate) fn sql_error(path: &Path, e: rusqlite::Error) -> FileStoreError {
    if let rusqlite::Error::SqliteFailure(failure, _) = &e
        && matches!(
            failure.code,
            ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked
        )
    {
        return FileStoreError::Locked {
            path: path.to_path_buf(),
        };
    }
    FileStoreError::Sql {
        path: path.to_path_buf(),
        source: e,
    }
}

impl Record {
    /// Open or create the record in `dir`.
    ///
    /// What: `dir` is created 0700 (an existing one is set to 0700 and must
    /// be a real directory, not a link); the file is created 0600 with
    /// `O_NOFOLLOW` and must be a regular file; then the schema. A lock held
    /// longer than `busy` is [`FileStoreError::Locked`].
    /// Test: `super::tests::the_record_is_private_and_outside_the_store`.
    pub fn open(dir: &Path, busy: Duration) -> Result<Self, FileStoreError> {
        private_dir(dir)?;
        let path = dir.join(RECORD_FILE);
        private_file(&path)?;
        let conn = Connection::open(&path).map_err(|e| sql_error(&path, e))?;
        conn.busy_timeout(busy).map_err(|e| sql_error(&path, e))?;
        conn.execute_batch(SCHEMA)
            .map_err(|e| sql_error(&path, e))?;
        Ok(Self { conn, path })
    }

    /// [`Self::open`], or `None` when no record file exists in `dir`; never
    /// creates one. For readers such as `ta files log`.
    pub fn open_existing(dir: &Path, busy: Duration) -> Result<Option<Self>, FileStoreError> {
        match fs::symlink_metadata(dir.join(RECORD_FILE)) {
            Ok(_) => Self::open(dir, busy).map(Some),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(FileStoreError::Io {
                what: "read the record",
                path: dir.join(RECORD_FILE),
                source: e,
            }),
        }
    }

    /// The record file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Begin the one write transaction (`BEGIN IMMEDIATE`).
    pub(crate) fn begin(&mut self) -> Result<Tx<'_>, FileStoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| sql_error(&self.path, e))?;
        Ok(Tx {
            tx,
            path: &self.path,
        })
    }

    /// Every tracked path and its state.
    pub fn tracked(&self) -> Result<BTreeMap<String, FileRow>, FileStoreError> {
        load_files(&self.conn, &self.path)
    }

    /// The newest `limit` changes, newest first.
    /// Test: `super::tests::log_lines_show_no_content`.
    pub fn recent(&self, limit: usize) -> Result<Vec<Change>, FileStoreError> {
        let fail = |e| sql_error(&self.path, e);
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut stmt = self
            .conn
            .prepare(
                "SELECT seq, at, kind, path, old_path, size, sha256, prev_sha256, \
                 mtime_ns, who, scan_id FROM changes ORDER BY seq DESC LIMIT ?1",
            )
            .map_err(fail)?;
        let rows = stmt
            .query_map([limit], |r| {
                Ok(RawChange {
                    seq: r.get(0)?,
                    at_ms: r.get(1)?,
                    kind: r.get(2)?,
                    path: r.get(3)?,
                    old_path: r.get(4)?,
                    size: r.get(5)?,
                    sha256: r.get(6)?,
                    prev_sha256: r.get(7)?,
                    mtime_ns: r.get(8)?,
                    who: r.get(9)?,
                    scan_id: r.get(10)?,
                })
            })
            .map_err(fail)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(fail)?.into_change(&self.path)?);
        }
        Ok(out)
    }
}

/// A `changes` row with its kind and author still as text.
struct RawChange {
    seq: i64,
    at_ms: i64,
    kind: String,
    path: String,
    old_path: Option<String>,
    size: Option<i64>,
    sha256: Option<String>,
    prev_sha256: Option<String>,
    mtime_ns: Option<i64>,
    who: String,
    scan_id: Option<String>,
}

impl RawChange {
    fn into_change(self, record: &Path) -> Result<Change, FileStoreError> {
        let corrupt = |what: &str, value: &str| FileStoreError::Corrupt {
            path: record.to_path_buf(),
            reason: format!("change {} has an unknown {what} `{value}`", self.seq),
        };
        let kind = ChangeKind::parse(&self.kind).ok_or_else(|| corrupt("kind", &self.kind))?;
        let who = Who::parse(&self.who).ok_or_else(|| corrupt("author", &self.who))?;
        Ok(Change {
            seq: self.seq,
            at_ms: self.at_ms,
            kind,
            path: self.path,
            old_path: self.old_path,
            size: self.size.map(|s| u64::try_from(s).unwrap_or(0)),
            sha256: self.sha256,
            prev_sha256: self.prev_sha256,
            mtime_ns: self.mtime_ns,
            who,
            scan_id: self.scan_id,
        })
    }
}

/// The one write transaction; dropped without [`Tx::commit`], it rolls back.
pub(crate) struct Tx<'c> {
    tx: Transaction<'c>,
    path: &'c Path,
}

impl Tx<'_> {
    fn fail(&self) -> impl Fn(rusqlite::Error) -> FileStoreError + '_ {
        move |e| sql_error(self.path, e)
    }

    /// Every tracked path, read inside the transaction.
    pub(crate) fn files(&self) -> Result<BTreeMap<String, FileRow>, FileStoreError> {
        load_files(&self.tx, self.path)
    }

    /// Insert or replace one path's state.
    pub(crate) fn upsert(&self, path: &str, row: &FileRow) -> Result<(), FileStoreError> {
        self.tx
            .execute(
                "INSERT OR REPLACE INTO files (path, kind, size, mtime_ns, sha256) \
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    path,
                    row.kind.as_str(),
                    to_i64(row.size),
                    row.mtime_ns,
                    row.sha256
                ],
            )
            .map_err(self.fail())?;
        Ok(())
    }

    /// Drop one path's state.
    pub(crate) fn remove(&self, path: &str) -> Result<(), FileStoreError> {
        self.tx
            .execute("DELETE FROM files WHERE path = ?1", [path])
            .map_err(self.fail())?;
        Ok(())
    }

    /// Append one change at `at_ms`.
    pub(crate) fn append(&self, c: &NewChange<'_>, at_ms: i64) -> Result<(), FileStoreError> {
        self.tx
            .execute(
                "INSERT INTO changes (at, kind, path, old_path, size, sha256, prev_sha256, \
                 mtime_ns, who, scan_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    at_ms,
                    c.kind.as_str(),
                    c.path,
                    c.old_path,
                    c.size.map(to_i64),
                    c.sha256,
                    c.prev_sha256,
                    c.mtime_ns,
                    c.who.as_str(),
                    c.scan_id
                ],
            )
            .map_err(self.fail())?;
        Ok(())
    }

    /// Whether a first scan already wrote its baseline.
    pub(crate) fn baselined(&self) -> Result<bool, FileStoreError> {
        let n: i64 = self
            .tx
            .query_row(
                "SELECT COUNT(*) FROM meta WHERE key = ?1",
                [BASELINE_KEY],
                |r| r.get(0),
            )
            .map_err(self.fail())?;
        Ok(n > 0)
    }

    /// Mark the baseline as written.
    pub(crate) fn set_baselined(&self, at_ms: i64) -> Result<(), FileStoreError> {
        self.tx
            .execute(
                "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)",
                params![BASELINE_KEY, at_ms.to_string()],
            )
            .map_err(self.fail())?;
        Ok(())
    }

    /// Drop change rows older than the age bound, then all but the newest
    /// `max_rows`; the number of rows dropped.
    /// Test: `super::tests::pruning_drops_rows_past_the_age_or_count_bound`.
    pub(crate) fn prune(&self, now_ms: i64, bounds: PruneBounds) -> Result<usize, FileStoreError> {
        let age_ms = i64::try_from(bounds.max_age.as_millis()).unwrap_or(i64::MAX);
        let cutoff = now_ms.saturating_sub(age_ms);
        let by_age = self
            .tx
            .execute("DELETE FROM changes WHERE at < ?1", [cutoff])
            .map_err(self.fail())?;
        let by_count = self
            .tx
            .execute(
                "DELETE FROM changes WHERE seq <= \
                 (SELECT seq FROM changes ORDER BY seq DESC LIMIT 1 OFFSET ?1)",
                [to_i64(bounds.max_rows)],
            )
            .map_err(self.fail())?;
        Ok(by_age + by_count)
    }

    /// Commit everything this transaction wrote.
    pub(crate) fn commit(self) -> Result<(), FileStoreError> {
        let path = self.path;
        self.tx.commit().map_err(|e| sql_error(path, e))
    }
}

/// Read the `files` table through any connection or transaction.
fn load_files(
    conn: &Connection,
    record: &Path,
) -> Result<BTreeMap<String, FileRow>, FileStoreError> {
    let fail = |e| sql_error(record, e);
    let mut stmt = conn
        .prepare("SELECT path, kind, size, mtime_ns, sha256 FROM files")
        .map_err(fail)?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, String>(4)?,
            ))
        })
        .map_err(fail)?;
    let mut out = BTreeMap::new();
    for row in rows {
        let (path, kind, size, mtime_ns, sha256) = row.map_err(fail)?;
        let kind = EntryKind::parse(&kind).ok_or_else(|| FileStoreError::Corrupt {
            path: record.to_path_buf(),
            reason: format!("tracked path has an unknown kind `{kind}`"),
        })?;
        let size = u64::try_from(size).unwrap_or(0);
        out.insert(
            path,
            FileRow {
                kind,
                size,
                mtime_ns,
                sha256,
            },
        );
    }
    Ok(out)
}

fn to_i64(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// Create `dir` 0700, or check an existing one is a real directory and set it 0700.
fn private_dir(dir: &Path) -> Result<(), FileStoreError> {
    let fail = |what: &'static str, source: io::Error| FileStoreError::Io {
        what,
        path: dir.to_path_buf(),
        source,
    };
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(fail("create the record directory", e)),
    }
    let meta = fs::symlink_metadata(dir).map_err(|e| fail("read the record directory", e))?;
    if !meta.is_dir() {
        return Err(fail(
            "use the record directory",
            io::Error::other("it is not a directory (a link is not followed)"),
        ));
    }
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
        .map_err(|e| fail("set the record directory to 0700", e))
}

/// Create `path` 0600 without following a link, or check and set an existing one.
fn private_file(path: &Path) -> Result<(), FileStoreError> {
    let fail = |what: &'static str, source: io::Error| FileStoreError::Io {
        what,
        path: path.to_path_buf(),
        source,
    };
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|e| fail("open the record", e))?;
    let meta = file.metadata().map_err(|e| fail("read the record", e))?;
    if !meta.is_file() {
        return Err(fail(
            "use the record",
            io::Error::other("it is not a regular file"),
        ));
    }
    file.set_permissions(fs::Permissions::from_mode(0o600))
        .map_err(|e| fail("set the record to 0600", e))
}
