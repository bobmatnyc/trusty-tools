//! The dashboard Instructions section: records, citation checks, ADR links and live intake (#12283).
//!
//! Why: an instruction is the Architect's read-back of a way to behave the
//! owner asked for, merged across his prompts, each prompt cited. The
//! Architect files, amends, supersedes and checks these records every pass
//! (`instructions.py` and its three helpers); during the overlap the scripts
//! and this port write the same store, registry and logs, so the port must
//! write the same bytes and refuse the same requests with the same text.
//! What: [`run`] is `instructions.py`'s command line (`next`, `create`,
//! `amend`, `supersede`, `reclassify`, `show`, `digest`, `verify`, `check`,
//! `apply-action`, `adr-link`, `intake`, `dispose`) over the prototype store
//! ([`crate::dashboard::store::py`]); [`intake_line`] is the pass hook's line.
//! The modules: `cite` (the citation rules of `instructions_verify.py`),
//! `sources` (locating a cited turn), `record` (the writes), `action` (the
//! owner's page clicks), `adr` (`instructions_adr.py`), `read` (show, digest,
//! check) and `intake` (`instructions_intake.py`).
//! Not ported: `migrate --dry-run`, the one-off pilot backfill (no caller);
//! it answers exit 2. The tm project registry is the caller's `projects`
//! list (the prototype reads it through `secrets_bridge.py`, not in this slice).
//! Known gaps: the store lock waits at most
//! [`crate::dashboard::store::LOCK_WAIT`] (the prototype waits forever); an
//! exception the prototype does not catch exits 1 with `instructions: <text>`
//! instead of a traceback.
//! Test: `instructions_steps_match_python_goldens`,
//! `instructions_vectors_match_python` (tests/instructions_parity.rs).

mod action;
mod adr;
mod amend;
pub(crate) mod cite; // See #12290: hydrate reads owner turns
mod cli;
pub(crate) mod intake; // See #12290: hydrate reads RESUME
mod read;
mod record;
mod sources;
#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::clock::Clock;
use crate::dashboard::store::py::{Options as StoreOptions, PyDocOut, PyStore, PyStoreError};
use crate::pyjson_load::{PyInt, PyValue};
use crate::pyval::get;

pub use cli::run;
pub use intake::intake_line;

/// What [`run`] needs from its caller.
pub struct Options<'a> {
    /// The Architect checkout (`scripts/..`): default store root, schemas, inbox.
    pub checkout: PathBuf,
    /// The environment.
    pub env: &'a dyn Fn(&str) -> Option<String>,
    /// Wall time.
    pub clock: Arc<dyn Clock + Send + Sync>,
    /// The owner's name in the sentences the records carry; the first
    /// `owner_handles` entry of the rig table. // See #12277
    pub owner: String,
    /// The tm-registered projects, `(name, path)`, for an ADR target.
    pub projects: Vec<(String, Option<String>)>,
}

/// One run's output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// Standard output.
    pub stdout: String,
    /// Standard error.
    pub stderr: String,
    /// The exit code.
    pub code: i32,
}

/// Why a command failed, by the prototype's exception class.
#[derive(Debug, thiserror::Error)]
pub enum InstructionsError {
    /// `Refused` and `IntakeError`: exit 2.
    #[error("{0}")]
    Refused(String),
    /// `instructions_intake.Refused`: exit 1.
    #[error("refused: {0}")]
    IntakeRefused(String),
    /// A store exception.
    #[error("{0}")]
    Store(#[from] PyStoreError),
    /// An exception the prototype does not catch (a traceback, exit 1).
    #[error("{0}")]
    Uncaught(String),
}

impl InstructionsError {
    /// The exit code `main` returns for this failure.
    pub fn code(&self) -> i32 {
        match self {
            Self::Refused(_) => 2,
            Self::IntakeRefused(_) | Self::Uncaught(_) | Self::Store(PyStoreError::NotFound(_)) => {
                1
            }
            Self::Store(PyStoreError::Conflict(_)) => 3,
            Self::Store(PyStoreError::Store(_) | PyStoreError::SchemaInvalid(_)) => 2,
            Self::Store(_) => 1,
        }
    }
}

pub(crate) type R<T> = Result<T, InstructionsError>;

pub(crate) fn refuse<T>(msg: impl Into<String>) -> R<T> {
    Err(InstructionsError::Refused(msg.into()))
}

/// Most sources one record keeps, most tags.
pub(crate) const MAX_SOURCES: usize = 24;
pub(crate) const MAX_TAGS: usize = 5;

/// `CODE_RE`: `IN` and four lower-case hex digits.
pub(crate) fn is_code(s: &str) -> bool {
    s.len() == 6
        && s.starts_with("IN")
        && s[2..]
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `PyValue::Str`.
pub(crate) fn s(v: &str) -> PyValue {
    PyValue::Str(v.to_owned())
}

/// `PyValue::Int`.
pub(crate) fn int(n: i64) -> PyValue {
    PyValue::Int(PyInt::Small(n))
}

/// A dict from pairs.
pub(crate) fn dict(pairs: Vec<(&str, PyValue)>) -> PyValue {
    PyValue::Dict(pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

/// `d[key]` as `&str`, `""` when absent or not a string.
pub(crate) fn text<'a>(d: &'a PyValue, key: &str) -> &'a str {
    match get(d, key) {
        Some(PyValue::Str(x)) => x,
        _ => "",
    }
}

/// `d[key]` as a list, empty when absent or not a list.
pub(crate) fn list<'a>(d: &'a PyValue, key: &str) -> &'a [PyValue] {
    match get(d, key) {
        Some(PyValue::List(l)) => l,
        _ => &[],
    }
}

/// `d[key]` as an integer, 0 when absent.
pub(crate) fn num(d: &PyValue, key: &str) -> i64 {
    match get(d, key) {
        Some(PyValue::Int(PyInt::Small(n))) => *n,
        _ => 0,
    }
}

/// `dict(base, **patch)`: keys replaced in place, new keys appended.
pub(crate) fn merged(base: &PyValue, patch: Vec<(&str, PyValue)>) -> PyValue {
    let mut out = match base {
        PyValue::Dict(p) => p.clone(),
        _ => Vec::new(),
    };
    for (k, v) in patch {
        match out.iter_mut().find(|(key, _)| key == k) {
            Some(slot) => slot.1 = v,
            None => out.push((k.to_owned(), v)),
        }
    }
    PyValue::Dict(out)
}

/// Where the citations live: transcripts, the MCP inbox, the instruction log.
pub(crate) struct Paths {
    pub(crate) transcripts: String,
    pub(crate) inbox: String,
    pub(crate) log: String,
}

/// `Ctx`: the store, the registry and log folder, and the citation sources.
pub(crate) struct Ctx {
    pub(crate) store: PyStore,
    pub(crate) dir: String,
    pub(crate) registry: String,
    pub(crate) paths: Paths,
    pub(crate) actor: String,
    /// Where an ADR for project `architect` lands (`ARCHITECT_REPO` or the checkout).
    pub(crate) repo: String,
    /// The checkout, whose transcript folder intake reads (`iv.REPO`).
    pub(crate) checkout: String,
    pub(crate) owner: String,
    pub(crate) projects: Vec<(String, Option<String>)>,
    pub(crate) home: String,
    pub(crate) schema_dir: PathBuf,
}

impl Ctx {
    /// `Ctx(root, folder)` with the prototype's environment and defaults.
    pub(crate) fn new(o: &Options<'_>, root: Option<&str>, folder: Option<&str>) -> R<Self> {
        let env = |k: &str| (o.env)(k).filter(|v| !v.is_empty());
        let checkout = o.checkout.to_string_lossy().into_owned();
        let join = crate::dashboard::pyjsonl::join;
        let root = root
            .map(str::to_owned)
            .or_else(|| env("DASHBOARD_ROOT"))
            .unwrap_or_else(|| join(&join(&checkout, "local"), "owner-queue"));
        let opts = StoreOptions {
            actor: Some("instructions.py".into()),
            ..StoreOptions::default()
        };
        let schemas = o.checkout.join("schemas").join("dashboard");
        let store = PyStore::new(
            &root,
            opts,
            o.env,
            &o.checkout,
            schemas.clone(),
            o.clock.clone(),
        )?;
        let up = crate::dashboard::store::py::dirname(&store.root).to_owned();
        let dir = folder
            .map(str::to_owned)
            .or_else(|| env("INSTRUCTIONS_DIR"))
            .unwrap_or_else(|| join(&up, "instructions"));
        let home = env("HOME").unwrap_or_default();
        let transcripts = env("INSTRUCTIONS_TRANSCRIPTS").unwrap_or_else(|| {
            crate::self_ctx::projects_dir(Path::new(&home))
                .to_string_lossy()
                .into_owned()
        });
        let inbox = env("INSTRUCTIONS_INBOX")
            .unwrap_or_else(|| join(&join(&checkout, "inbox"), "mcp-messages.jsonl"));
        Ok(Self {
            registry: join(&dir, "registry.jsonl"),
            paths: Paths {
                transcripts,
                inbox,
                log: join(&dir, "log.jsonl"),
            },
            dir,
            store,
            actor: "architect".into(),
            repo: env("ARCHITECT_REPO").unwrap_or_else(|| checkout.clone()),
            checkout,
            owner: o.owner.clone(),
            projects: o.projects.clone(),
            home,
            schema_dir: schemas,
        })
    }

    /// `now()`: the store clock as `%Y-%m-%dT%H:%M:%SZ`.
    pub(crate) fn now(&self) -> String {
        self.store.now_iso()
    }

    /// `lock()`: `<dir>/.lock`, exclusive, until the guard drops.
    pub(crate) fn lock(&self) -> R<crate::ledger::store::FlockGuard> {
        let path = Path::new(&self.dir).join(".lock");
        crate::ledger::store::lock(&path, Some(crate::dashboard::store::LOCK_WAIT))
            .map_err(|e| PyStoreError::Unavailable(e.to_string()).into())
    }

    /// `get(code)`: refuses a malformed code, then reads the record.
    pub(crate) fn get(&self, code: &str) -> R<PyDocOut> {
        if !is_code(code) {
            return refuse(format!(
                "{} is not an instruction code (IN + 4 hex digits)",
                crate::pystr::py_repr(code)
            ));
        }
        Ok(self.store.get(&s("instructions"), &s(code))?)
    }

    /// `list_docs(coll)`.
    pub(crate) fn docs(&self, coll: &str) -> R<Vec<PyDocOut>> {
        Ok(self.store.list_docs(&s(coll), None, None, false, None)?)
    }
}

/// Appends `line` and a newline to `path`, creating its folder; fsynced when `sync`.
pub(crate) fn append(path: &str, line: &str, sync: bool) -> R<()> {
    let os = |e: std::io::Error| InstructionsError::Store(PyStoreError::os(path, &e));
    if let Some(dir) = Path::new(path).parent() {
        std::fs::create_dir_all(dir).map_err(os)?;
    }
    append_repaired(Path::new(path), &format!("{line}\n"), sync).map_err(os)
}

/// Appends `body` to `path`, first ending a torn last line.
///
/// Why: a crash or a full disk mid-append leaves a last line with no `\n`,
/// and the next append glues its row onto it, losing both to a line reader.
/// `instructions.py` has the same flaw; repairing it is a deliberate
/// departure from the prototype. // #12283: W1c critic, HIGH (data loss).
/// What: when the file is non-empty and its last byte is not `\n`, writes
/// `\n` and `body` in one call; a clean file gets `body` alone, the
/// prototype's bytes. Callers that hold `Ctx::lock` repair under it.
/// Fsynced when `sync`.
/// Test: `instructions_append_repairs_a_torn_tail`,
/// `instructions_registry_row_survives_a_torn_tail`,
/// `instructions_adr_row_survives_a_torn_index`.
pub(crate) fn append_repaired(path: &Path, body: &str, sync: bool) -> std::io::Result<()> {
    use std::io::{Read, Seek, SeekFrom, Write};
    let mut f = std::fs::OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .open(path)?;
    let mut buf = Vec::with_capacity(body.len() + 1);
    if f.metadata()?.len() > 0 {
        let mut last = [0u8; 1];
        f.seek(SeekFrom::End(-1))?;
        f.read_exact(&mut last)?;
        if last[0] != b'\n' {
            buf.push(b'\n');
        }
    }
    buf.extend_from_slice(body.as_bytes());
    f.write_all(&buf)?;
    if sync {
        f.sync_all()?;
    }
    Ok(())
}
