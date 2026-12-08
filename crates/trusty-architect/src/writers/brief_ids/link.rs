//! `link(a, b)` of `brief_ids.py` at the 2b2096bf06 freeze (#12294).
//!
//! Why: a request (`MR`) and the brief written for it never share an id, so
//! the registry records the pair on both rows: `brief` on the request,
//! `request` on the brief.
//! What: [`link`] checks the pair, reads every row, sets the two fields and
//! rewrites the registry. Departure: Python truncates the registry and writes
//! it in place, so a failed write can leave it short; the port writes a
//! sibling temporary file, syncs it and renames it over the registry, so a
//! failure leaves the old registry whole and returns the error.
//! Test: `brief_ids_grammar_matches_the_freeze_goldens` (its `link` cases),
//! `a_failed_registry_write_leaves_the_registry_whole`.

use std::io::Write;
use std::path::Path;

use super::grammar::{is_brief_id, is_request_id};
use super::{field, read_registry};
use crate::pyjson_load::PyValue;
use crate::pyval::{dumps, type_name};
use crate::writers::os_error;

/// Why: the CLI prints a refused link as its message and a broken registry as a traceback line.
/// What: the two `ValueError`s `link` raises, a registry read failure (already a last line) and a
/// failed rewrite.
/// Test: `a_failed_registry_write_leaves_the_registry_whole`.
#[derive(Debug, thiserror::Error)]
pub enum LinkError {
    /// The pair is not one request id and one brief id.
    #[error("link needs one request id and one brief id: {0} {1}")]
    NotAPair(String, String),
    /// One or both ids are absent from the registry (the absent ones, `, `-joined).
    #[error("not in registry: {0}")]
    NotInRegistry(String),
    /// Reading the registry failed; the traceback's last line.
    #[error("{0}")]
    Registry(String),
    /// Writing the new registry failed; the registry is unchanged.
    #[error("{path}: {source}")]
    Write {
        /// The file being written.
        path: String,
        /// The I/O failure.
        source: std::io::Error,
    },
}

impl LinkError {
    /// The traceback's last line, as the other `brief_ids` errors carry it.
    pub fn last_line(&self) -> String {
        match self {
            Self::NotAPair(..) | Self::NotInRegistry(_) => format!("ValueError: {self}"),
            Self::Registry(line) => line.clone(),
            Self::Write { path, source } => os_error(source, path),
        }
    }
}

/// `r[key] = value` on a dict row: replaced in place, else appended (dict order).
fn set(row: &mut PyValue, key: &str, value: &str) {
    if let PyValue::Dict(pairs) = row {
        match pairs.iter_mut().find(|(k, _)| k == key) {
            Some((_, v)) => *v = PyValue::Str(value.to_owned()),
            None => pairs.push((key.to_owned(), PyValue::Str(value.to_owned()))),
        }
    }
}

/// The row's id as a set member: `None` for a non-string, an error for an unhashable one.
fn id_of(row: &PyValue) -> Result<Option<&str>, LinkError> {
    match field(row, "id").map_err(LinkError::Registry)? {
        PyValue::Str(s) => Ok(Some(s)),
        v @ (PyValue::List(_) | PyValue::Dict(_)) => Err(LinkError::Registry(format!(
            "TypeError: unhashable type: '{}'",
            type_name(v)
        ))),
        _ => Ok(None),
    }
}

/// `link(a, b, registry)`: record the request/brief pair on both registry rows.
///
/// Why: both sides must name each other, or a reader following one side finds nothing.
/// What: the request is whichever of `a`, `b` matches `REQ_ID_RE` (else `b`); the pair must be
/// one request id and one brief id, both present as registry ids; every row whose id is the
/// request gets `brief`, every row whose id is the brief gets `request`, and the rows are written
/// back one `json.dumps(ensure_ascii=False)` line each, through a temporary file and a rename.
/// Test: `brief_ids_grammar_matches_the_freeze_goldens`,
/// `a_failed_registry_write_leaves_the_registry_whole`.
// #12294: new at the 2b2096bf06 freeze.
pub fn link(a: &str, b: &str, registry: &Path) -> Result<(), LinkError> {
    let (req, brf) = if is_request_id(a) { (a, b) } else { (b, a) };
    if !(is_request_id(req) && is_brief_id(brf)) {
        return Err(LinkError::NotAPair(a.to_owned(), b.to_owned()));
    }
    let mut rows = read_registry(registry).map_err(LinkError::Registry)?;
    let mut ids = std::collections::HashSet::new();
    for r in &rows {
        if let Some(id) = id_of(r)? {
            ids.insert(id.to_owned());
        }
    }
    let missing: Vec<&str> = [req, brf]
        .into_iter()
        .filter(|i| !ids.contains(*i))
        .collect();
    if !missing.is_empty() {
        return Err(LinkError::NotInRegistry(missing.join(", ")));
    }
    for r in &mut rows {
        let id = match field(r, "id") {
            Ok(PyValue::Str(s)) => s.clone(),
            _ => continue,
        };
        if id == req {
            set(r, "brief", brf);
        } else if id == brf {
            set(r, "request", req);
        }
    }
    let text: String = rows
        .iter()
        .map(|r| format!("{}\n", dumps(r, None, false)))
        .collect();
    write_whole(registry, &text)
}

/// Write `text` to `path` through `<path>.tmp-<pid>`: write, sync, rename; the temporary file is
/// removed on any failure, so `path` holds either the old bytes or `text`.
fn write_whole(path: &Path, text: &str) -> Result<(), LinkError> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".tmp-{}", std::process::id()));
    let tmp = std::path::PathBuf::from(tmp);
    let fail = |source: std::io::Error, at: &Path| LinkError::Write {
        path: at.to_string_lossy().into_owned(),
        source,
    };
    let written = std::fs::File::create(&tmp)
        .and_then(|mut f| f.write_all(text.as_bytes()).and_then(|()| f.sync_all()));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(fail(e, &tmp));
    }
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        fail(e, path)
    })
}
