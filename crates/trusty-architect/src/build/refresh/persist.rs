//! `load_persisted` and `save_persisted`: the cache file `build-repos.json`.
//!
//! Why: the first request after a restart answers from disk, and a restart
//! must not forget a rate-limit refusal or the hour's GraphQL spend.
//! What: `viz_cache.read_json` is [`crate::tasks::read_json`] (any read or
//! parse failure is "no file"); `viz_cache.atomic_write` is
//! [`crate::il::store::atomic_write`] after creating the directory, with the
//! script's compact separators. A failed write is logged, as the script
//! does, and kept in [`super::PersistStatus::Failed`].
//! Test: `refresh_matches_python_goldens` (cases `persist_*`),
//! `cache_write_failure_is_never_reported_as_saved`.

use std::fmt::Write as _;
use std::path::Path;

use super::pool::{Inner, PersistStatus, Row};
use super::{CACHE_FILE, SCHEMA};
use crate::pyjson_load::{PyInt, PyValue};
use crate::pyval::{dumps, get, json_str};

/// `json.dumps(v, separators=(",", ":"))` (ASCII escapes, as `json.dump`).
pub(crate) fn dumps_compact(v: &PyValue, out: &mut String) {
    match v {
        PyValue::List(items) => {
            out.push('[');
            for (n, item) in items.iter().enumerate() {
                if n > 0 {
                    out.push(',');
                }
                dumps_compact(item, out);
            }
            out.push(']');
        }
        PyValue::Dict(pairs) => {
            out.push('{');
            for (n, (k, item)) in pairs.iter().enumerate() {
                if n > 0 {
                    out.push(',');
                }
                json_str(k, true, out);
                out.push(':');
                dumps_compact(item, out);
            }
            out.push('}');
        }
        scalar => {
            let _ = write!(out, "{}", dumps(scalar, None, true));
        }
    }
}

fn is_number(v: &PyValue) -> bool {
    matches!(v, PyValue::Int(_) | PyValue::Float(_) | PyValue::Bool(_))
}

fn as_num(v: &PyValue) -> f64 {
    match v {
        PyValue::Bool(b) => f64::from(u8::from(*b)),
        PyValue::Int(PyInt::Small(n)) => *n as f64,
        PyValue::Int(PyInt::Big(s)) => s.parse().unwrap_or(f64::NAN),
        PyValue::Float(f) => *f,
        _ => f64::NAN,
    }
}

impl Inner {
    /// `load_persisted(cache_dir)`: fills the cache from the file once per directory.
    pub(crate) fn load_persisted(&self, cache_dir: Option<&Path>) {
        let Some(dir) = cache_dir.filter(|d| !d.as_os_str().is_empty()) else {
            return;
        };
        {
            let mut st = self.lock();
            if st.loaded.as_deref() == Some(dir) {
                return;
            }
            st.loaded = Some(dir.to_path_buf());
        }
        let Ok(d) = crate::tasks::read_json(&dir.join(CACHE_FILE)) else {
            return;
        };
        let schema_ok = matches!(get(&d, "schema"), Some(PyValue::Int(PyInt::Small(SCHEMA))))
            || matches!(get(&d, "schema"), Some(PyValue::Float(f)) if *f == SCHEMA as f64);
        if !matches!(d, PyValue::Dict(_)) || !schema_ok {
            return;
        }
        let mut st = self.lock();
        if let Some(v) = get(&d, "rate_until").filter(|v| is_number(v)) {
            let v = as_num(v);
            if v > st.rate_until {
                st.rate_until = v;
            }
        }
        if let Some(PyValue::List(calls)) = get(&d, "gql_calls") {
            st.gql_calls
                .extend(calls.iter().filter(|t| is_number(t)).cloned());
            st.gql_calls.sort_by(|a, b| as_num(a).total_cmp(&as_num(b)));
        }
        if let Some(PyValue::Dict(repos)) = get(&d, "repos") {
            for (repo, v) in repos {
                if let PyValue::List(items) = v {
                    if let ([a, b, c, e], None) = (items.as_slice(), st.row(repo)) {
                        let row = Row([a.clone(), b.clone(), c.clone(), e.clone()]);
                        st.put(repo, row);
                    }
                }
            }
        }
    }

    /// `save_persisted()`: writes the cache, the backoff and the GraphQL spend.
    pub(crate) fn save_persisted(&self) {
        let (dir, text) = {
            let st = self.lock();
            let Some(dir) = st.persist_dir.clone() else {
                return;
            };
            let repos = st
                .cache
                .iter()
                .map(|(r, row)| (r.clone(), PyValue::List(row.0.to_vec())))
                .collect();
            let snap = PyValue::Dict(vec![
                ("schema".to_owned(), PyValue::Int(PyInt::Small(SCHEMA))),
                ("repos".to_owned(), PyValue::Dict(repos)),
                ("rate_until".to_owned(), PyValue::Float(st.rate_until)),
                ("gql_calls".to_owned(), PyValue::List(st.gql_calls.clone())),
            ]);
            let mut text = String::new();
            dumps_compact(&snap, &mut text);
            (dir, text)
        };
        let path = dir.join(CACHE_FILE);
        let result = std::fs::create_dir_all(&dir)
            .map_err(|e| format!("{}: {e}", dir.display()))
            .and_then(|()| {
                crate::il::store::atomic_write(&path, text.as_bytes(), false)
                    .map_err(|e| e.to_string())
            });
        let status = match result {
            Ok(()) => PersistStatus::Saved { at: self.now() },
            Err(e) => {
                tracing::warn!(target: "build", "cache write of {} failed: {e}", path.display());
                PersistStatus::Failed(e)
            }
        };
        self.lock().persist = status;
    }
}
