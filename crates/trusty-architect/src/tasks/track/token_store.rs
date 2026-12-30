//! The token ledger's state storage: the v1 JSON format behind a store
//! interface, its single-writer lock, and the import of a Python state.
//!
//! Why: the ledger state is what keeps a restart from rereading (or
//! recounting) every transcript, so it must survive restarts, never replace
//! a state it could not read, and never touch the Python ledger's own file
//! The backend is open (redb or SQLite later), so
//! the ledger talks to a [`TokenStore`], not to a file.
//! What: [`parse_v1`] and [`export_v1`] (the `task_tokens.py` v1 format:
//! `{"v":1,"files":{...},"rows":{...}}`, canonical text); [`TokenStore`] and
//! its one backend [`JsonFileStore`] (temp file, `fsync`, rename; an
//! `flock` on `<state>.lock` makes it the one writer); [`import_python`]
//! (reads a Python state, writes it to a Rust store, never writes the
//! source); [`python_state_path`], [`dashboard_state_path`] and
//! [`refuse_python_path`], which keep every Rust write off the Python path.
//! Test: `import_then_export_matches_python`, `restart_adds_zero_turns`,
//! `open_refuses_a_bad_state_and_leaves_it`, `one_writer_holds_the_state`,
//! `rust_never_writes_the_python_path`, `python_reads_the_rust_export`,
//! `a_damaged_entry_is_never_replaced`, `a_failed_import_writes_nothing_and_retries`
//! (tests/token_state_migration.rs).

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{self, Write as _};
use std::os::fd::AsRawFd as _;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::Value;

use super::ledger_files::{Counts, FileState, ascii};

/// The only state format version this store reads or writes.
pub const STATE_V: i64 = 1;
/// `task_tokens.STATE_PATH`'s file name.
pub const PYTHON_STATE_NAME: &str = "task-tokens-state.json";

/// Why a state could not be loaded or saved. The text of [`Self::Io`] is the
/// script's `OSError` text (`[Errno N] ...: '<path>'`).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TokenStoreError {
    /// The bytes are not a v1 state object.
    #[error("{path}: not a token ledger state: {detail}")]
    Corrupt {
        /// The state file.
        path: String,
        /// What is wrong with it.
        detail: String,
    },
    /// `v` is missing or not 1.
    #[error("{path}: token ledger state version {found} is not 1")]
    Version {
        /// The state file.
        path: String,
        /// The `v` value as JSON, or `missing`.
        found: String,
    },
    /// A read, write, rename or lock call failed.
    #[error("{0}")]
    Io(String),
    /// Another store holds the writer lock.
    #[error("{path}: another writer holds the token ledger state")]
    Locked {
        /// The lock file.
        path: String,
    },
    /// The Rust store would write the Python ledger's state file.
    #[error("{path}: this is the Python ledger's state; the Rust ledger never writes it")]
    PythonPath {
        /// The refused path.
        path: String,
    },
}

/// A loaded state: the per-file entries and the rows.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TokenState {
    /// Per-file state, by transcript path.
    pub files: BTreeMap<String, FileState>,
    /// `{"hour|session|task|effort": counts}`.
    pub rows: BTreeMap<String, Counts>,
}

impl TokenState {
    /// The state as a [`StateView`].
    pub fn view(&self) -> StateView<'_> {
        StateView {
            files: &self.files,
            rows: &self.rows,
        }
    }
}

/// A borrowed state, as the ledger saves it.
#[derive(Debug, Clone, Copy)]
pub struct StateView<'a> {
    /// Per-file state, by transcript path.
    pub files: &'a BTreeMap<String, FileState>,
    /// The rows.
    pub rows: &'a BTreeMap<String, Counts>,
}

/// Why: `TokenLedger._load` swallowed a corrupt or unknown state and the
/// next save replaced it with an empty one (Fail-Open); a
/// damaged entry read as zeros would be saved over the same way.
/// What: the v1 state in `text`, or an error: not JSON or not an object,
/// `v` other than the integer 1, `files` or `rows` not an object, a file
/// entry failing [`check_entry`], or a row that is not a list of at least
/// six integers. As the script does, a file entry that is not an object
/// with a string `kind` is skipped.
/// Test: `open_refuses_a_bad_state_and_leaves_it`,
/// `a_damaged_entry_is_never_replaced`, `import_then_export_matches_python`.
///
/// # Errors
/// [`TokenStoreError::Corrupt`] or [`TokenStoreError::Version`].
pub fn parse_v1(text: &[u8], path: &Path) -> Result<TokenState, TokenStoreError> {
    let at = || path.display().to_string();
    let corrupt = |detail: String| TokenStoreError::Corrupt { path: at(), detail };
    let st: Value = serde_json::from_slice(text).map_err(|e| corrupt(e.to_string()))?;
    let Some(obj) = st.as_object() else {
        return Err(corrupt("not a JSON object".to_owned()));
    };
    let v = obj.get("v");
    if v.and_then(Value::as_i64) != Some(STATE_V) {
        return Err(TokenStoreError::Version {
            path: at(),
            found: v.map_or_else(|| "missing".to_owned(), Value::to_string),
        });
    }
    let section = |key: &str| {
        obj.get(key)
            .and_then(Value::as_object)
            .ok_or_else(|| corrupt(format!("`{key}` is not an object")))
    };
    let (files, rows) = (section("files")?, section("rows")?);
    let mut state = TokenState::default();
    // The script keeps only objects with a string `kind`.
    for (k, v) in files
        .iter()
        .filter(|(_, v)| v.get("kind").is_some_and(Value::is_string))
    {
        check_entry(v).map_err(|e| corrupt(format!("files[{k:?}]: {e}")))?;
        state.files.insert(k.clone(), FileState::from_json(v));
    }
    for (k, v) in rows {
        let r: Option<Counts> = v
            .as_array()
            .filter(|a| a.len() >= 6)
            .and_then(|a| a.iter().map(Value::as_i64).collect());
        let r =
            r.ok_or_else(|| corrupt(format!("rows[{k:?}]: not a list of 6 or more integers")))?;
        state.rows.insert(k.clone(), r);
    }
    Ok(state)
}

/// `[int, string]`, the shape of `cur` and of each `tl` entry.
fn is_stamp_pair(v: &Value) -> bool {
    matches!(v.as_array().map(Vec::as_slice), Some([t, id]) if t.is_i64() && id.is_string())
}

/// A field name and the check its JSON value must pass.
type FieldCheck = (&'static str, fn(&Value) -> bool);

/// Why: a field read as a default would be saved back as that default.
/// What: `Ok` when the entry has the keys the script reads unguarded (`off`
/// a non-negative integer, `ino` an integer or null, `last` a list) and
/// each optional key it has is of the type the script writes: `mtime`,
/// `hi`, `skip` numbers; `cur` and every `tl` entry `[int, string]`;
/// `bind` a string; `bound` a bool. Absent optional keys are fine (the
/// script defaults them).
/// Test: `a_damaged_entry_is_never_replaced`.
fn check_entry(v: &Value) -> Result<(), String> {
    let get = |k: &str| v.get(k);
    if !get("off").is_some_and(Value::is_u64) {
        return Err("`off` is not a non-negative integer".to_owned());
    }
    if !get("ino").is_some_and(|i| i.is_null() || i.is_u64()) {
        return Err("`ino` is not an integer or null".to_owned());
    }
    if !get("last").is_some_and(Value::is_array) {
        return Err("`last` is not a list".to_owned());
    }
    let optional: [FieldCheck; 6] = [
        ("mtime", Value::is_number),
        ("hi", Value::is_number),
        ("skip", Value::is_number),
        ("cur", is_stamp_pair),
        ("bind", Value::is_string),
        ("bound", Value::is_boolean),
    ];
    for (k, ok) in optional {
        if get(k).is_some_and(|x| !ok(x)) {
            return Err(format!("`{k}` has the wrong type"));
        }
    }
    let tl_ok = get("tl").is_none_or(|t| t.as_array().is_some_and(|a| a.iter().all(is_stamp_pair)));
    if !tl_ok {
        return Err("`tl` is not a list of [int, string]".to_owned());
    }
    Ok(())
}

/// `TokenLedger.snapshot()`: the v1 state as canonical JSON (sorted keys,
/// `(",", ":")` separators, ASCII), the bytes the script writes.
pub fn export_v1(state: StateView<'_>) -> String {
    #[derive(Serialize)]
    struct Snap<'a> {
        files: &'a BTreeMap<String, FileState>,
        rows: &'a BTreeMap<String, Counts>,
        v: i64,
    }
    let snap = Snap {
        files: state.files,
        rows: state.rows,
        v: STATE_V,
    };
    serde_json::to_string(&snap).map_or_else(|_| String::new(), |s| ascii(&s))
}

/// Why: the ledger must not depend on one storage format; the owner picks
/// the database backend later.
/// What: where a state lives, its load (`Ok(None)`: no state yet) and its
/// save. A save that fails leaves the stored state as it was.
/// Test: `restart_adds_zero_turns`, `one_writer_holds_the_state`.
pub trait TokenStore: Send + Sync {
    /// The state's location, for messages and the Python-path check.
    fn location(&self) -> &Path;
    /// The stored state; `Ok(None)` when none was saved yet.
    ///
    /// # Errors
    /// The state is unreadable, corrupt or of another version.
    fn load(&self) -> Result<Option<TokenState>, TokenStoreError>;
    /// Replaces the stored state with `state`.
    ///
    /// # Errors
    /// The write failed (the stored state is unchanged) or another writer
    /// holds the lock.
    fn save(&mut self, state: StateView<'_>) -> Result<(), TokenStoreError>;
}

/// Why: the v1 JSON file, the format both ledgers read, with one writer.
/// What: an exclusive store ([`Self::exclusive`]) holds `flock(LOCK_EX)` on
/// `<state>.lock` for its life; a shared store ([`Self::shared`]) takes it
/// for each save only, so it cannot save while an exclusive store is open.
/// Saves write `<state>.<pid>.tmp`, `fsync` it and rename it over the state.
/// Test: `one_writer_holds_the_state`, `restart_adds_zero_turns`.
#[derive(Debug)]
pub struct JsonFileStore {
    path: PathBuf,
    lock: PathBuf,
    held: Option<File>,
}

/// `<path><suffix>`.
fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s: OsString = path.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// The script's `OSError` text for `e` on `p`.
fn os(e: &io::Error, p: &Path) -> TokenStoreError {
    TokenStoreError::Io(crate::writers::errno_text(e, &p.to_string_lossy()))
}

/// Creates `p`'s directory.
fn make_parent(p: &Path) -> Result<(), TokenStoreError> {
    match p.parent().filter(|d| !d.as_os_str().is_empty()) {
        Some(dir) => std::fs::create_dir_all(dir).map_err(|e| os(&e, dir)),
        None => Ok(()),
    }
}

/// `flock(LOCK_EX | LOCK_NB)` on `lock` (created): the open file holds it.
fn take_lock(lock: &Path) -> Result<File, TokenStoreError> {
    make_parent(lock)?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock)
        .map_err(|e| os(&e, lock))?;
    // SAFETY: the fd is open for the life of `file`; flock has no other
    // precondition.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(file);
    }
    let err = io::Error::last_os_error();
    if err.kind() == io::ErrorKind::WouldBlock {
        return Err(TokenStoreError::Locked {
            path: lock.display().to_string(),
        });
    }
    Err(os(&err, lock))
}

impl JsonFileStore {
    /// The store at `path`, holding the writer lock until it drops.
    ///
    /// # Errors
    /// [`TokenStoreError::Locked`] when another store holds it;
    /// [`TokenStoreError::Io`] when the lock file cannot be made.
    pub fn exclusive(path: PathBuf) -> Result<Self, TokenStoreError> {
        let lock = with_suffix(&path, ".lock");
        let held = Some(take_lock(&lock)?);
        Ok(Self { path, lock, held })
    }

    /// The store at `path`, taking the writer lock for each save only.
    pub fn shared(path: PathBuf) -> Self {
        Self {
            lock: with_suffix(&path, ".lock"),
            path,
            held: None,
        }
    }
}

impl TokenStore for JsonFileStore {
    fn location(&self) -> &Path {
        &self.path
    }

    fn load(&self) -> Result<Option<TokenState>, TokenStoreError> {
        match std::fs::read(&self.path) {
            Ok(text) => parse_v1(&text, &self.path).map(Some),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(os(&e, &self.path)),
        }
    }

    fn save(&mut self, state: StateView<'_>) -> Result<(), TokenStoreError> {
        // A shared store locks for this save; the guard drops at return.
        let _guard = match self.held {
            Some(_) => None,
            None => Some(take_lock(&self.lock)?),
        };
        make_parent(&self.path)?;
        let tmp = with_suffix(&self.path, &format!(".{}.tmp", std::process::id()));
        let wrote = File::create(&tmp).and_then(|mut f| {
            f.write_all(export_v1(state).as_bytes())?;
            f.sync_all()
        });
        let renamed = wrote.and_then(|()| std::fs::rename(&tmp, &self.path));
        renamed.map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            os(&e, &tmp)
        })
    }
}

/// `task_tokens.STATE_PATH`: `$SUPERVISOR_INBOX_DIR` (when non-empty), else
/// `<checkout>/inbox`, joined with [`PYTHON_STATE_NAME`].
pub fn python_state_path(checkout: &Path, env: &dyn Fn(&str) -> Option<String>) -> PathBuf {
    env("SUPERVISOR_INBOX_DIR")
        .filter(|d| !d.is_empty())
        .map_or_else(|| checkout.join("inbox"), PathBuf::from)
        .join(PYTHON_STATE_NAME)
}

/// The dashboard ledger's own state, in the checkout's trial store:
/// `<checkout>/local/cache/shadow/dashboard-task-tokens-state.json`.
pub fn dashboard_state_path(checkout: &Path) -> PathBuf {
    super::cli::shadow_of(checkout).dashboard_token_state()
}

/// True when `a` and `b` name one file: equal paths, or equal names in
/// directories that resolve to the same place.
fn same_file(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    let dir = |p: &Path| p.parent().and_then(|d| std::fs::canonicalize(d).ok());
    a.file_name() == b.file_name() && dir(a).is_some() && dir(a) == dir(b)
}

/// Why: the Rust ledger must never write the Python ledger's state, which
/// a `SUPERVISOR_INBOX_DIR` pointing at the trial store would make it do.
/// What: `Err` when `store` names the same file as `python`.
/// Test: `rust_never_writes_the_python_path`.
///
/// # Errors
/// [`TokenStoreError::PythonPath`].
pub fn refuse_python_path(store: &Path, python: &Path) -> Result<(), TokenStoreError> {
    if same_file(store, python) {
        return Err(TokenStoreError::PythonPath {
            path: store.display().to_string(),
        });
    }
    Ok(())
}

/// Why: a Rust ledger can start from the Python ledger's offsets instead of
/// rereading every transcript, and a rollback needs the Python state as it
/// was.
/// What: reads `source` (never opened for writing), parses it with
/// [`parse_v1`] and saves it to `store`; answers the imported state.
/// Test: `import_then_export_matches_python`,
/// `open_refuses_a_bad_state_and_leaves_it`.
///
/// # Errors
/// `store` is at `source`, `source` is unreadable or not a v1 state, or the
/// save fails; `store` is then unchanged.
pub fn import_python(
    source: &Path,
    store: &mut dyn TokenStore,
) -> Result<TokenState, TokenStoreError> {
    refuse_python_path(store.location(), source)?;
    let text = std::fs::read(source).map_err(|e| os(&e, source))?;
    let state = parse_v1(&text, source)?;
    store.save(state.view())?;
    Ok(state)
}
