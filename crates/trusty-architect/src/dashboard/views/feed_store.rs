//! `dashboard_feed.py`, the write side: the feed file, the `usage` fields
//! and the `accounts` documents.
//!
//! Why: the feed reaches the dashboard three ways: the `--out` file, the
//! `usage` field of each `sessions/<S>` document plus `meta/state`'s
//! `fleet_usage` (written by the poller in process), and one
//! `accounts/<slug>` document per usage-ledger account.
//! What: [`FeedStore`] (the prototype store port under the script's actor);
//! [`write_feed`] (`json.dump(indent=1, sort_keys=True)` through a temp file
//! and a rename); [`latest_accounts`] (the newest ledger line per account,
//! labels without `@` skipped); [`write_accounts`] (only changed documents,
//! stale ones deleted when the ledger has any); [`apply_feed`] (changed
//! rows only, ignoring `measured_at` and `idle_min`, each pinned with
//! `if_version`; a conflict skips the row).
//! Test: `feed_store_matches_python_goldens` (tests/views_parity.rs).
// #12299: W4b slice 5, dashboard_feed.py.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::{ViewsError, dict, text};
use crate::Clock;
use crate::dashboard::store::py::{Options, PyDocOut, PyStore, PyStoreError, makedirs, sorted};
use crate::hooks::py::eq as py_eq;
use crate::pyjson_load::{PyInt, PyValue};
use crate::pyval::{get, py_str, truthy};

/// `ACCOUNT_FIELDS`: the keys of an `accounts/<slug>` document.
pub const ACCOUNT_FIELDS: [&str; 7] = [
    "account", "pct5h", "reset5h", "pctwk", "resetwk", "ts", "source",
];
/// `VOLATILE`: keys that change every cycle and never make a row "changed".
const VOLATILE: [&str; 2] = ["measured_at", "idle_min"];

/// A store exception as Python raises it: class and `str(e)`.
pub(crate) fn store_err(e: &PyStoreError) -> ViewsError {
    ViewsError::new(e.class(), e.to_string())
}

/// The dashboard store a feed writes to.
pub struct FeedStore {
    inner: PyStore,
    /// What the store and the script wrote to stderr.
    pub(crate) stderr: String,
}

impl FeedStore {
    /// Why: `ds.Store(root, actor=...)` as the scripts open it.
    /// What: the prototype store port; the format comes from `env`
    /// (`DASHBOARD_FORMAT`), `root` is made absolute against `cwd`.
    /// Test: `feed_store_matches_python_goldens`.
    ///
    /// # Errors
    /// `StoreError` for a bad format or schema mode.
    pub fn open(
        root: &str,
        actor: Option<&str>,
        env: &dyn Fn(&str) -> Option<String>,
        cwd: &Path,
        schema_dir: PathBuf,
        clock: Arc<dyn Clock + Send + Sync>,
    ) -> Result<Self, ViewsError> {
        let opts = Options {
            actor: actor.map(str::to_owned),
            ..Options::default()
        };
        PyStore::new(root, opts, env, cwd, schema_dir, clock)
            .map(|inner| Self {
                inner,
                stderr: String::new(),
            })
            .map_err(|e| store_err(&e))
    }

    fn drain(&mut self) {
        let s = self.inner.take_stderr();
        self.stderr.push_str(&s);
    }

    /// `get(coll, id)`.
    pub(crate) fn get(&mut self, coll: &str, id: &str) -> Result<PyDocOut, PyStoreError> {
        let r = self.inner.get(&text(coll), &text(id));
        self.drain();
        r
    }

    /// `list_docs(coll)`.
    pub(crate) fn list(&mut self, coll: &str) -> Result<Vec<PyDocOut>, PyStoreError> {
        let r = self.inner.list_docs(&text(coll), None, None, false, None);
        self.drain();
        r
    }

    /// `set` (`version` `None`), `update` or `delete` (`data` `None`).
    pub(crate) fn write(
        &mut self,
        op: &str,
        coll: &str,
        id: &str,
        data: Option<&PyValue>,
        version: Option<&PyInt>,
    ) -> Result<(), PyStoreError> {
        let v = version.map(|v| PyValue::Int(v.clone()));
        let (c, i) = (text(coll), text(id));
        let r = match op {
            "set" => self.inner.set(&c, &i, data, v.as_ref(), None),
            "update" => self.inner.update(&c, &i, data, v.as_ref(), None),
            _ => self.inner.delete(&c, &i, v.as_ref(), None),
        };
        self.drain();
        r.map(|_| ())
    }

    /// Why: the parity test compares the documents a write leaves behind.
    /// What: `[{id, version, data}]` of `coll` as `json.dumps` text.
    /// Test: `feed_store_matches_python_goldens`.
    ///
    /// # Errors
    /// The store's read error.
    pub fn docs_json(&mut self, coll: &str) -> Result<String, ViewsError> {
        let docs = self.list(coll).map_err(|e| store_err(&e))?;
        let rows = docs
            .into_iter()
            .map(|d| {
                dict(vec![
                    ("id", text(d.id)),
                    ("version", PyValue::Int(d.version)),
                    ("data", d.data),
                ])
            })
            .collect();
        Ok(super::dumps(&PyValue::List(rows)))
    }

    /// The stderr text written so far, cleared.
    pub fn take_stderr(&mut self) -> String {
        std::mem::take(&mut self.stderr)
    }
}

/// `write_feed(feed, out)`: `<out>.tmp`, then a rename onto `out`.
///
/// # Errors
/// The `OSError` of the directory, the temp file or the rename.
pub(crate) fn write_feed(feed: &PyValue, out: &str) -> Result<(), ViewsError> {
    makedirs(crate::lifecycle::pyos::dirname(out).as_str()).map_err(|e| store_err(&e))?;
    let tmp = format!("{out}.tmp");
    let body = crate::pyval::dumps(&sorted(feed), Some(1), true);
    let os = |e: &std::io::Error, p: &str| {
        ViewsError::new(
            crate::writers::os_class(e),
            crate::writers::errno_text(e, p),
        )
    };
    std::fs::write(&tmp, body).map_err(|e| os(&e, &tmp))?;
    std::fs::rename(&tmp, out).map_err(|e| {
        let msg = crate::writers::errno_text(&e, &tmp);
        ViewsError::new(
            crate::writers::os_class(&e),
            format!("{msg} -> {}", crate::pystr::py_repr(out)),
        )
    })
}

/// `slug(account)`: lower case, runs of other than `[a-z0-9]` as `-`,
/// stripped of `-`, at most 80 characters.
pub fn slug(account: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for c in account.to_lowercase().chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            out.push(c);
            dash = false;
        } else if !dash {
            out.push('-');
            dash = true;
        }
    }
    out.trim_matches('-').chars().take(80).collect()
}

/// `latest_accounts(ledger)`: `{slug: doc}` from the newest (by `ts`, as
/// text) ledger line per account; a missing ledger is empty.
///
/// # Errors
/// Any other `OSError`, or bytes that are not UTF-8.
pub(crate) fn latest_accounts(ledger: &str) -> Result<Vec<(String, PyValue)>, ViewsError> {
    let bytes = match std::fs::read(ledger) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(ViewsError::new(
                crate::writers::os_class(&e),
                crate::writers::errno_text(&e, ledger),
            ));
        }
    };
    let t = std::str::from_utf8(&bytes).map_err(|e| {
        ViewsError::new(
            "UnicodeDecodeError",
            crate::pyjson_file::decode_error(&bytes, &e),
        )
    })?;
    let t = crate::writers::universal_newlines(t.to_owned());
    let mut best: Vec<(String, PyValue)> = Vec::new();
    let ts = |r: &PyValue| get(r, "ts").map_or_else(String::new, py_str);
    for line in t.split_inclusive('\n') {
        let Ok(r @ PyValue::Dict(_)) = crate::pyjson_load::loads(line) else {
            continue;
        };
        let Some(acct) = get(&r, "account").filter(|a| truthy(a)) else {
            continue;
        };
        let acct = py_str(acct);
        let k = slug(&acct);
        if !acct.contains('@') || k.is_empty() {
            continue;
        }
        match best.iter_mut().find(|(s, _)| *s == k) {
            Some(slot) => {
                if ts(&r) >= ts(&slot.1) {
                    slot.1 = r;
                }
            }
            None => best.push((k, r)),
        }
    }
    Ok(best
        .into_iter()
        .map(|(k, r)| {
            let doc = ACCOUNT_FIELDS
                .iter()
                .map(|f| {
                    (
                        (*f).to_owned(),
                        get(&r, f).cloned().unwrap_or(PyValue::Null),
                    )
                })
                .collect();
            (k, PyValue::Dict(doc))
        })
        .collect())
}

/// `write_accounts(store, accounts)`: sets each changed `accounts/<slug>`
/// document; with any accounts, deletes the stored ones not among them
/// (each logged to stderr). Returns the slugs written.
///
/// # Errors
/// The first store error, as the script raises it.
pub(crate) fn write_accounts(
    st: &mut FeedStore,
    accounts: &[(String, PyValue)],
) -> Result<Vec<String>, PyStoreError> {
    let mut wrote = Vec::new();
    for (k, doc) in accounts {
        match st.get("accounts", k) {
            Ok(d) if py_eq(&d.data, doc) => continue,
            Ok(_) | Err(PyStoreError::NotFound(_)) => {}
            Err(e) => return Err(e),
        }
        st.write("set", "accounts", k, Some(doc), None)?;
        wrote.push(k.clone());
    }
    if !accounts.is_empty() {
        for d in st.list("accounts")? {
            if !accounts.iter().any(|(k, _)| *k == d.id) {
                st.stderr.push_str(&format!(
                    "dashboard_feed: dropping stale accounts/{} (not in the ledger's latest readings)\n",
                    d.id
                ));
                st.write("delete", "accounts", &d.id, None, Some(&d.version))?;
            }
        }
    }
    Ok(wrote)
}

/// `_changed(old, row)`: differs apart from the [`VOLATILE`] keys.
fn changed(old: Option<&PyValue>, row: &PyValue) -> bool {
    let strip = |d: &PyValue| match d {
        PyValue::Dict(p) => PyValue::Dict(
            p.iter()
                .filter(|(k, _)| !VOLATILE.contains(&k.as_str()))
                .cloned()
                .collect(),
        ),
        other => other.clone(),
    };
    !py_eq(&strip(old.unwrap_or(&PyValue::Null)), &strip(row))
}

/// What [`apply_feed`] did, as `{wrote, conflicts, errors}`.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Applied {
    /// Document ids written (`meta/state` for the fleet row).
    pub wrote: Vec<String>,
    /// Documents skipped on a version conflict or a vanished document.
    pub conflicts: Vec<String>,
    /// Store errors, one line each.
    pub errors: Vec<String>,
}

impl Applied {
    /// `{"wrote": [...], "conflicts": [...], "errors": [...]}`.
    pub(crate) fn to_value(&self) -> PyValue {
        let list = |v: &[String]| PyValue::List(v.iter().map(|s| text(s.as_str())).collect());
        dict(vec![
            ("wrote", list(&self.wrote)),
            ("conflicts", list(&self.conflicts)),
            ("errors", list(&self.errors)),
        ])
    }
}

/// One pinned field update: written, or a conflict; other errors returned.
fn put(
    st: &mut FeedStore,
    out: &mut Applied,
    (coll, id, label): (&str, &str, &str),
    field: &str,
    row: &PyValue,
    version: &PyInt,
) -> Result<(), PyStoreError> {
    let body = dict(vec![(field, row.clone())]);
    match st.write("update", coll, id, Some(&body), Some(version)) {
        Ok(()) => out.wrote.push(label.to_owned()),
        Err(PyStoreError::Conflict(_) | PyStoreError::NotFound(_)) => {
            out.conflicts.push(label.to_owned());
        }
        Err(e) => return Err(e),
    }
    Ok(())
}

/// `apply_feed(feed, store_root)`: see the module doc.
///
/// Why: the poller puts the feed on the dashboard with no Architect turn.
/// What: one pinned `usage` update per changed session row, then
/// `meta/state.fleet_usage`; a store error on one document is recorded and
/// the rest still run.
/// Test: `feed_store_matches_python_goldens`.
pub(crate) fn apply_feed(feed: &PyValue, st: &mut FeedStore) -> Applied {
    let mut out = Applied::default();
    let docs = match st.list("sessions") {
        Ok(d) => d,
        Err(e) => {
            out.errors.push(e.to_string());
            Vec::new()
        }
    };
    let rows = get(feed, "sessions")
        .cloned()
        .unwrap_or(PyValue::Dict(Vec::new()));
    for d in docs {
        let name = get(&d.data, "name").and_then(|n| match n {
            PyValue::Str(s) => Some(s.as_str()),
            _ => None,
        });
        let Some(row) = name
            .and_then(|n| get(&rows, n))
            .filter(|r| **r != PyValue::Null)
        else {
            continue;
        };
        if changed(get(&d.data, "usage"), row) {
            let target = ("sessions", d.id.as_str(), d.id.as_str());
            if let Err(e) = put(st, &mut out, target, "usage", row, &d.version) {
                out.errors.push(format!("sessions/{}: {e}", d.id));
            }
        }
    }
    let Some(fleet) = get(feed, "fleet").filter(|f| truthy(f)) else {
        return out;
    };
    match st.get("meta", "state") {
        Ok(meta) => {
            if changed(get(&meta.data, "fleet_usage"), fleet) {
                let target = ("meta", "state", "meta/state");
                if let Err(e) = put(st, &mut out, target, "fleet_usage", fleet, &meta.version) {
                    out.errors.push(format!("meta/state: {e}"));
                }
            }
        }
        Err(PyStoreError::NotFound(_)) => {}
        Err(e) => out.errors.push(format!("meta/state: {e}")),
    }
    out
}

/// Why: the parity tests drive the write side with JSON text.
/// What: `latest_accounts(ledger)` dumped, or the error.
/// Test: `feed_store_matches_python_goldens`.
///
/// # Errors
/// [`latest_accounts`]'s.
pub fn latest_accounts_json(ledger: &str) -> Result<String, ViewsError> {
    latest_accounts(ledger).map(|a| super::dumps(&PyValue::Dict(a)))
}

/// Why: the parity tests drive the write side with JSON text.
/// What: `write_accounts(store, accounts)` for an `accounts` JSON object;
/// the slugs written, or the store error as `<Class>: <message>`.
/// Test: `feed_store_matches_python_goldens`.
///
/// # Errors
/// The store's error, or `ValueError` for text that is not an object.
pub fn write_accounts_json(st: &mut FeedStore, accounts: &str) -> Result<Vec<String>, ViewsError> {
    let Ok(PyValue::Dict(acc)) = crate::pyjson_load::loads(accounts) else {
        return Err(ViewsError::new(
            "ValueError",
            "accounts is not a JSON object",
        ));
    };
    write_accounts(st, &acc).map_err(|e| store_err(&e))
}

/// Why: the parity tests drive the write side with JSON text.
/// What: `apply_feed(feed, store)` dumped as `{wrote, conflicts, errors}`.
/// Test: `feed_store_matches_python_goldens`.
///
/// # Errors
/// `ValueError` for text that is not JSON.
pub fn apply_feed_json(feed: &str, st: &mut FeedStore) -> Result<String, ViewsError> {
    let feed =
        crate::pyjson_load::loads(feed).map_err(|e| ViewsError::new("ValueError", e.py_str()))?;
    Ok(super::dumps(&apply_feed(&feed, st).to_value()))
}
