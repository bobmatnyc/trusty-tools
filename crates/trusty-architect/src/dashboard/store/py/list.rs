//! `PyStore`'s list reads: the plain `list_docs` and, for `GET /api/<coll>`,
//! the shared `list_docs(shared=True)` over [`super::memo::ListMemo`].
// #13585: moved out of `mod.rs` (SLOC cap) when the shared read was added.

use std::borrow::Borrow;
use std::path::Path;
use std::sync::Arc;

use super::memo::SharedDoc;
use super::value::{cmp_keys, sort_key};
use super::{Fmt, Found, PyDocOut, PyStore, PyStoreError, join, listdir};
use crate::pyjson_file::{LoadError, read_text};
use crate::pyjson_load::{PyInt, PyValue, loads};
use crate::pyval::get;

#[cfg(test)]
thread_local! {
    /// #13585: document files this thread parsed.
    pub(crate) static LOADS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// `_load(path)`: `(version, data)`, `None` when absent.
pub(super) fn load_doc(path: &str) -> Result<Option<Found>, PyStoreError> {
    load_doc_with(path, &|text| loads(text).map_err(|e| e.py_str()))
}

/// [`load_doc`] with the caller's `json.loads`, whose error is `str(e)`.
fn load_doc_with(
    path: &str,
    loads: &dyn Fn(&str) -> Result<PyValue, String>,
) -> Result<Option<Found>, PyStoreError> {
    #[cfg(test)]
    LOADS.with(|c| c.set(c.get() + 1));
    let unreadable = |e: String| PyStoreError::Store(format!("unreadable document {path}: {e}"));
    let text = match read_text(Path::new(path)) {
        Ok(t) => t,
        Err(LoadError::NotFound(_)) => return Ok(None),
        Err(LoadError::Other(e)) => return Err(unreadable(e)),
    };
    let raw = loads(&text).map_err(unreadable)?;
    let PyValue::Dict(mut pairs) = raw else {
        return Err(PyStoreError::Store(format!(
            "document {path} is not a JSON object"
        )));
    };
    let version = match pairs.iter().position(|(k, _)| k == "version") {
        Some(i) => pairs.remove(i).1,
        None => PyValue::Int(PyInt::Small(1)),
    };
    let version = match version {
        PyValue::Int(v) if crate::pyval::cmp_int(&v, &PyInt::Small(1)).is_ge() => v,
        _ => PyInt::Small(1),
    };
    Ok(Some((version, pairs)))
}

/// The tail of `_list_docs`: the status filter, `order_by` (absent keys
/// last), then `limit`.
fn select<T: Borrow<PyDocOut>>(
    mut docs: Vec<T>,
    status: Option<&PyValue>,
    order_by: Option<&str>,
    desc: bool,
    limit: Option<i64>,
) -> Vec<T> {
    if let Some(status) = status {
        docs.retain(|d| {
            crate::dashboard::pyderive::py_eq(get(&d.borrow().data, "status"), Some(status))
        });
    }
    if let Some(key) = order_by.filter(|k| !k.is_empty()) {
        let (mut present, absent): (Vec<T>, Vec<T>) = docs
            .into_iter()
            .partition(|d| get(&d.borrow().data, key).is_some());
        let key_of = |d: &T| sort_key(get(&d.borrow().data, key).unwrap_or(&PyValue::Null));
        present.sort_by(|a, b| {
            let ord = cmp_keys(&key_of(a), &key_of(b));
            if desc { ord.reverse() } else { ord }
        });
        docs = present.into_iter().chain(absent).collect();
    }
    if let Some(limit) = limit {
        docs.truncate(usize::try_from(limit.max(0)).unwrap_or(0));
    }
    docs
}

impl PyStore {
    /// `_load(path)`.
    pub(super) fn load(&self, path: &str) -> Result<Option<Found>, PyStoreError> {
        load_doc_with(path, &|text| self.loads(text))
    }

    /// `plain_docs(coll)`: every file read and parsed now.
    fn dir_docs(&self, coll: &str) -> Result<Vec<PyDocOut>, PyStoreError> {
        let cdir = join(&self.root, coll);
        let mut names: Vec<String> = match std::fs::read_dir(&cdir) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            _ => listdir(&cdir)?,
        };
        names.retain(|n| n.ends_with(".json") && !n.starts_with('.'));
        names.sort();
        let mut out = Vec::new();
        for n in names {
            if let Some((version, data)) = self.load(&join(&cdir, &n))? {
                let id = n.strip_suffix(".json").unwrap_or(&n).to_owned();
                out.push(PyDocOut {
                    id,
                    version,
                    data: PyValue::Dict(data),
                });
            }
        }
        Ok(out)
    }

    /// `list_docs(coll, status, order_by, desc, limit)`.
    ///
    /// # Errors
    /// A bad name, the other format, an unreadable file.
    pub(crate) fn list_docs(
        &self,
        coll: &PyValue,
        status: Option<&PyValue>,
        order_by: Option<&str>,
        desc: bool,
        limit: Option<i64>,
    ) -> Result<Vec<PyDocOut>, PyStoreError> {
        let name = self.guard(coll)?;
        let docs = match self.fmt {
            Fmt::Jsonl => {
                let mut lines = self.jcoll(coll)?;
                lines.sort_by(|a, b| a.0.cmp(&b.0));
                lines
                    .into_iter()
                    .map(|(id, version, data)| PyDocOut { id, version, data })
                    .collect()
            }
            Fmt::Dir => self.dir_docs(name)?,
        };
        Ok(select(docs, status, order_by, desc, limit))
    }

    /// Why: `GET /api/<coll>` re-parsed every file per poll (#13585); the
    /// prototype's handler reads `list_docs(..., shared=True)`.
    /// What: [`Self::list_docs`] with the dir read through the store's
    /// `ListMemo`: the same docs in the same order, shared and read-only, up
    /// to one background scan old for a write this store did not make, plus
    /// the memo generation they came from (the list route memoises its
    /// response per generation). The jsonl format reads plainly, generation
    /// `None` (out of scope for #13585).
    /// Test: `repeated_decisions_poll_parses_no_item_file`,
    /// `a_settled_memo_answers_without_a_load`, `a_generation_moves_with_the_memo`.
    ///
    /// # Errors
    /// As [`Self::list_docs`].
    pub(crate) fn list_docs_shared_gen(
        &self,
        coll: &PyValue,
        status: Option<&PyValue>,
        order_by: Option<&str>,
        desc: bool,
        limit: Option<i64>,
    ) -> Result<(Vec<SharedDoc>, Option<u64>), PyStoreError> {
        let (docs, generation) = match self.fmt {
            Fmt::Jsonl => {
                let plain = self.list_docs(coll, None, None, false, None)?;
                (plain.into_iter().map(Arc::new).collect(), None)
            }
            Fmt::Dir => {
                let name = self.guard(coll)?;
                self.lists.docs_gen(&self.root, name, self.lock_wait)?
            }
        };
        Ok((select(docs, status, order_by, desc, limit), generation))
    }

    /// Why: the early ETag check of `GET /api/<coll>` (#13585).
    /// What: the generation of `coll`'s memoised list without reading a
    /// document ([`super::memo::ListMemo::generation`]); `None` when no list
    /// is memoised, and always for jsonl.
    /// Test: `a_generation_moves_with_the_memo`.
    ///
    /// # Errors
    /// A bad name; the directory cannot be stat'ed.
    pub(crate) fn list_generation(&self, coll: &PyValue) -> Result<Option<u64>, PyStoreError> {
        match self.fmt {
            Fmt::Jsonl => Ok(None),
            Fmt::Dir => {
                let name = self.guard(coll)?;
                self.lists.generation(&self.root, name, self.lock_wait)
            }
        }
    }

    /// The list memo's clock, in nanoseconds since the epoch.
    pub(crate) fn memo_now_ns(&self) -> i128 {
        self.lists.now_ns()
    }

    /// Why: a write this process made outside this store must not meet an
    /// old memoised list (`Store.invalidate()`, #13585).
    /// What: drops every memoised list; every batch of this store calls it.
    /// Test: `a_store_write_invalidates_the_memo`.
    pub(crate) fn invalidate(&self) {
        self.lists.invalidate();
    }

    /// [`Self::invalidate`] for `coll` alone (#13508).
    /// Test: `a_change_in_one_collection_keeps_the_others_memo`.
    pub(crate) fn invalidate_coll(&self, coll: &str) {
        self.lists.invalidate_coll(coll);
    }
}
