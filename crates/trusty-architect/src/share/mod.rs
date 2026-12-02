//! Ports of the Architect's brief-share scripts (#12279, epic #12025).
//!
//! Why: the dashboard's share buttons queue requests the Architect closes by
//! hand (`share_requests.py`), and the share poller keeps one link record per
//! published master (`share_links.py`). Both run on the live path; the Rust
//! port must read and write the same files byte for byte.
//! What: [`requests`] is the brief share queue and [`requests_cli`] its
//! command line (`trusty-architect-share-requests`); [`links`] is the link
//! record store with the legacy import ([`legacy`]); [`normalise`] is the
//! `doc_sync.py` comparison form that [`links::content_hash`] hashes.
//! Records cross the public API as [`ShareJson`], a JSON value that keeps
//! Python's key order and number spelling.
//! #12296 W3g: [`doc_sync`] is the rest of `doc_sync.py` (registry,
//! publish, 3-way pull, comments) over [`difflib`], and [`dashboard`] is
//! `dashboard_share.py`, the dashboard's `/api/share` route.
//! Not ported: `share_sync.py` and `share_gdoc.py` (they need the
//! `notion_sync.py` merge port and an HTTPS client).
//! Test: `share_requests_cli_matches_python_goldens`,
//! `share_links_store_matches_python_goldens`,
//! `share_normalise_matches_python_goldens`,
//! `share_doc_sync_matches_python_goldens`,
//! `share_dashboard_matches_python_goldens`.

pub mod dashboard;
pub(crate) mod difflib;
pub mod doc_sync;
pub mod legacy;
pub mod links;
pub mod normalise;
pub mod requests;
pub mod requests_cli;

use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::ledger::store::FlockGuard;
use crate::pyjson_load::{PyValue, loads};
use crate::pyval::dumps;

/// A share failure; each variant's text is what the script prints for it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ShareError {
    /// `share_links.LinkError`: a missing or malformed link record.
    #[error("{0}")]
    Link(String),
    /// `KeyError`: the text is `repr()` of the missing key, as `str(KeyError)` prints it.
    #[error("{0}")]
    Key(String),
    /// `ValueError` (also a file that is not UTF-8).
    #[error("{0}")]
    Value(String),
    /// `TypeError`: a stored value of the wrong type where a path is needed.
    #[error("{0}")]
    Type(String),
    /// `OSError`: a file or lock that could not be read or written.
    #[error("{0}")]
    Os(String),
}

impl ShareError {
    /// `KeyError(key)`.
    pub(crate) fn key(key: &str) -> Self {
        Self::Key(crate::pystr::py_repr(key))
    }

    fn os(path: &Path, e: &std::io::Error) -> Self {
        Self::Os(format!("{}: {e}", path.display()))
    }
}

/// A JSON value as the scripts hold it: key order, repeated keys and number
/// spelling as Python's `json.loads` reads them.
#[derive(Debug, Clone, PartialEq)]
pub struct ShareJson(pub(crate) PyValue);

impl ShareJson {
    /// `json.loads(text)`.
    ///
    /// # Errors
    /// [`ShareError::Value`] with `JSONDecodeError`'s text.
    pub fn parse(text: &str) -> Result<Self, ShareError> {
        loads(text)
            .map(Self)
            .map_err(|e| ShareError::Value(e.py_str()))
    }

    /// `json.dumps(value)`.
    pub fn dumps(&self) -> String {
        dumps(&self.0, None, true)
    }

    /// `json.dumps(value, sort_keys=True)`.
    pub fn dumps_sorted(&self) -> String {
        dumps(&sort_keys(&self.0), None, true)
    }

    /// The string value of `key` when this is an object holding a string there.
    pub fn get_str(&self, key: &str) -> Option<&str> {
        match crate::pyval::get(&self.0, key) {
            Some(PyValue::Str(s)) => Some(s),
            _ => None,
        }
    }
}

/// A copy of `v` with every object's keys sorted, as `sort_keys=True` writes them.
pub(crate) fn sort_keys(v: &PyValue) -> PyValue {
    match v {
        PyValue::List(items) => PyValue::List(items.iter().map(sort_keys).collect()),
        PyValue::Dict(pairs) => {
            let mut out: Vec<(String, PyValue)> = pairs
                .iter()
                .map(|(k, x)| (k.clone(), sort_keys(x)))
                .collect();
            out.sort_by(|a, b| a.0.cmp(&b.0));
            PyValue::Dict(out)
        }
        other => other.clone(),
    }
}

/// `d[key] = value`: an existing key keeps its place, a new one goes last.
pub(crate) fn dict_set(v: &mut PyValue, key: &str, value: PyValue) {
    if let PyValue::Dict(pairs) = v {
        match pairs.iter_mut().find(|(k, _)| k == key) {
            Some(slot) => slot.1 = value,
            None => pairs.push((key.to_owned(), value)),
        }
    }
}

/// `d.get(key)` cloned, `None` (JSON null) when absent.
pub(crate) fn get_or_null(v: &PyValue, key: &str) -> PyValue {
    crate::pyval::get(v, key).cloned().unwrap_or(PyValue::Null)
}

/// `a or b`.
pub(crate) fn or(a: PyValue, b: PyValue) -> PyValue {
    if crate::pyval::truthy(&a) { a } else { b }
}

/// A file's text as Python's text mode reads it (UTF-8, `\r\n` and `\r` read
/// as `\n`); `None` when the file does not exist.
pub(crate) fn read_text(path: &Path) -> Result<Option<String>, ShareError> {
    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(ShareError::os(path, &e)),
    };
    let text = String::from_utf8(bytes).map_err(|e| {
        ShareError::Value(format!(
            "'utf-8' codec can't decode {}: {e}",
            path.display()
        ))
    })?;
    Ok(Some(text.replace("\r\n", "\n").replace('\r', "\n")))
}

/// `path` with `suffix` appended to its last component (`path + ".tmp"`).
pub(crate) fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s = OsString::from(path.as_os_str());
    s.push(suffix);
    PathBuf::from(s)
}

/// Writes `text` to `<path>.tmp` and renames it over `path` (`os.replace`).
pub(crate) fn replace_file(path: &Path, text: &str) -> Result<(), ShareError> {
    let tmp = with_suffix(path, ".tmp");
    fs::write(&tmp, text).map_err(|e| ShareError::os(&tmp, &e))?;
    fs::rename(&tmp, path).map_err(|e| ShareError::os(path, &e))
}

/// An exclusive `flock` on `path` (its directory created), held until the guard drops.
pub(crate) fn lock(path: &Path) -> Result<FlockGuard, ShareError> {
    crate::ledger::store::lock(path, None).map_err(|e| ShareError::Os(e.to_string()))
}
