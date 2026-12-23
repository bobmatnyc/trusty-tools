//! The owner turns a relay cite names: `dashboard_turns` over a frozen view of the dashboard store (#12298).
//!
//! Why: `relay_provenance.py` reads the cited dashboard document through
//! `dashboard_store.Store.get` (a CHANGING module) and `dashboard_qual.resolve`;
//! the port keeps the slice of both it reaches, as they read at the freeze.
//! What: [`dashboard_turns`] resolves a bare or `S..:` qualified ref per
//! collection (`items`, `il_steers`, `sessions`, `goals`) the way
//! `dashboard_qual.resolve` does (the store's own S id from `meta/state`,
//! `S14` for the default root, `meta/id-aliases.json` prefix rules), reads
//! `<root>/<coll>/<id>.json` the way the `dir` format's `get` does (a
//! `<coll>.jsonl` beside it, a bad id, an unreadable, non-UTF-8, non-JSON or
//! non-object file are each a `StoreError`, so that collection is skipped),
//! and returns [`owner_fields`] of each document found.
//! Test: `relay_provenance_golden_replays_against_the_port`.

use std::path::{Component, Path, PathBuf};

use crate::dashboard::pyqual::ARCHITECT_SID;
use crate::pyjson_load::{PyValue, loads};
use crate::pystr::{py_repr, strip};
use crate::pyval::get;

use super::{Context, RelayError};

/// The collections `dashboard_turns` reads, in order.
const COLLECTIONS: [&str; 4] = ["items", "il_steers", "sessions", "goals"];

/// Why a `get` failed: `NotFound`, or any other `StoreError`.
enum Miss {
    NotFound,
    Other,
}

/// The frozen `dir`-format store.
struct Store {
    root: PathBuf,
    default_root: PathBuf,
}

/// `os.path.abspath`: joined to the working directory, `.` and `..` folded.
pub(crate) fn abspath(p: &Path, cwd: &Path) -> PathBuf {
    let joined = if p.is_absolute() {
        p.to_path_buf()
    } else {
        cwd.join(p)
    };
    let mut out = PathBuf::new();
    for c in joined.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// `os.path.realpath`, for a path that exists; else the path as given.
fn realpath(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// `ID_RE`: `^[A-Za-z0-9][A-Za-z0-9_.-]{0,79}$`.
fn id_ok(s: &str) -> bool {
    let t: Vec<char> = s.chars().collect();
    !t.is_empty()
        && t.len() <= 80
        && t[0].is_ascii_alphanumeric()
        && t.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(*c, '_' | '.' | '-'))
}

impl Store {
    /// `Store.get(coll, doc_id)["data"]` in the `dir` format.
    fn get(&self, coll: &str, doc_id: &str) -> Result<PyValue, Miss> {
        if self.root.join(format!("{coll}.jsonl")).exists() || !id_ok(doc_id) {
            return Err(Miss::Other);
        }
        let path = self.root.join(coll).join(format!("{doc_id}.json"));
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(Miss::NotFound),
            Err(_) => return Err(Miss::Other),
        };
        let text = String::from_utf8(bytes).map_err(|_| Miss::Other)?;
        match loads(&text) {
            Ok(PyValue::Dict(pairs)) => Ok(PyValue::Dict(
                pairs.into_iter().filter(|(k, _)| k != "version").collect(),
            )),
            _ => Err(Miss::Other),
        }
    }

    /// `dashboard_qual.store_sid(store)`.
    fn sid(&self) -> Option<String> {
        if let Ok(data) = self.get("meta", "state")
            && let Some(PyValue::Str(sid)) = get(&data, "session_id")
            && qual_sid(sid)
        {
            return Some(sid.clone());
        }
        (realpath(&self.root) == realpath(&self.default_root)).then(|| ARCHITECT_SID.to_owned())
    }

    /// `dashboard_qual.alias_rules(store)`: (from, to) letter pairs.
    fn alias_rules(&self) -> Vec<(char, char)> {
        let Ok(data) = self.get("meta", "id-aliases") else {
            return Vec::new();
        };
        let Some(PyValue::List(rules)) = get(&data, "rules") else {
            return Vec::new();
        };
        let letter = |v: Option<&PyValue>| match v {
            Some(PyValue::Str(s)) if s.len() == 1 && s.chars().all(|c| c.is_ascii_uppercase()) => {
                s.chars().next()
            }
            _ => None,
        };
        rules
            .iter()
            .filter_map(|r| Some((letter(get(r, "from"))?, letter(get(r, "to"))?)))
            .collect()
    }

    /// `dashboard_qual.resolve(store, coll, ref)`; `None` is a `StoreError`.
    fn resolve(&self, coll: &str, reference: &str) -> Option<String> {
        let (sid, local) = split(reference);
        if let Some(sid) = sid
            && let Some(own) = self.sid()
            && sid != own
        {
            return None;
        }
        // `alias_target`: `^([A-Z])([0-9a-km-np-z]{2})$`.
        let t: Vec<char> = local.chars().collect();
        let alias_ok =
            t.len() == 3 && t[0].is_ascii_uppercase() && t[1..].iter().all(|c| qual_char(*c));
        if !alias_ok {
            return Some(local);
        }
        for (from, to) in self.alias_rules() {
            if t[0] == from {
                return match self.get(coll, &local) {
                    Ok(_) => Some(local),
                    Err(Miss::NotFound) => Some(format!("{to}{}{}", t[1], t[2])),
                    Err(Miss::Other) => None,
                };
            }
        }
        Some(local)
    }
}

/// `[0-9a-km-np-z]`.
fn qual_char(c: char) -> bool {
    c.is_ascii_digit() || (c.is_ascii_lowercase() && c != 'l' && c != 'o')
}

/// `QUAL_RE.match(sid + ":x")`: `S` and two qualifier characters.
fn qual_sid(s: &str) -> bool {
    let t: Vec<char> = s.chars().collect();
    t.len() == 3 && t[0] == 'S' && qual_char(t[1]) && qual_char(t[2])
}

/// `dashboard_qual.split(ref)`: `^(S[0-9a-km-np-z]{2}):([A-Za-z0-9_.-]+)$`.
fn split(reference: &str) -> (Option<String>, String) {
    if let Some((sid, local)) = reference.split_once(':') {
        let local_ok = !local.is_empty()
            && local
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
        if qual_sid(sid) && local_ok {
            return (Some(sid.to_owned()), local.to_owned());
        }
    }
    (None, reference.to_owned())
}

/// `_owner_fields(coll, data)`: the owner-written strings of one document,
/// never `answer_note`.
pub(crate) fn owner_fields(coll: &str, data: &PyValue) -> Vec<String> {
    let mut out: Vec<Option<&PyValue>> = Vec::new();
    match coll {
        "items" => {
            out.push(get(data, "answer"));
            out.push(get(data, "cancel_note"));
            for key in ["wont_do", "feedback"] {
                if let Some(d) = get(data, key)
                    && matches!(d, PyValue::Dict(_))
                {
                    out.push(get(d, "note"));
                }
            }
            if let Some(PyValue::List(steers)) = get(data, "steer_requests") {
                for s in steers {
                    if matches!(s, PyValue::Dict(_)) {
                        out.push(get(s, "text"));
                    }
                }
            }
        }
        "il_steers" => out.push(get(data, "text")),
        "sessions" => {
            if let Some(c) = get(data, "command")
                && matches!(c, PyValue::Dict(_))
            {
                out.push(get(c, "text"));
                out.push(get(c, "note"));
            }
        }
        "goals" => out.push(get(data, "done_note")),
        _ => {}
    }
    out.into_iter()
        .filter_map(|v| match v {
            Some(PyValue::Str(s)) if !strip(s).is_empty() => Some(s.clone()),
            _ => None,
        })
        .collect()
}

/// `dashboard_turns(ref)`: the owner-written strings of every collection's
/// document for `ref`. `Err` is the uncaught error `Store()` raises on a bad
/// `DASHBOARD_FORMAT` or `DASHBOARD_SCHEMA`.
pub(crate) fn dashboard_turns(
    ctx: &Context<'_>,
    reference: &str,
) -> Result<Vec<String>, RelayError> {
    let format = ctx.var("DASHBOARD_FORMAT").unwrap_or("dir");
    if format != "dir" && format != "jsonl" {
        return Err(RelayError::Crash(format!(
            "dashboard_store.StoreError: DASHBOARD_FORMAT={}: use dir or jsonl",
            py_repr(format)
        )));
    }
    if format == "jsonl" {
        // #12298: known gap, the jsonl store format is not part of the frozen view.
        return Err(RelayError::Crash(
            "relay port: DASHBOARD_FORMAT=jsonl is not modelled".to_owned(),
        ));
    }
    if let Some(mode) = ctx.var("DASHBOARD_SCHEMA")
        && !["off", "warn", "enforce"].contains(&mode)
    {
        return Err(RelayError::Crash(format!(
            "dashboard_schema.SchemaError: DASHBOARD_SCHEMA={}: use one of off, warn, enforce",
            py_repr(mode)
        )));
    }
    let default_root = ctx.checkout.join("local").join("owner-queue");
    let root = match ctx.var("DASHBOARD_ROOT") {
        Some(r) => abspath(Path::new(r), ctx.cwd),
        None => default_root.clone(),
    };
    let store = Store { root, default_root };
    let mut out = Vec::new();
    for coll in COLLECTIONS {
        let Some(id) = store.resolve(coll, reference) else {
            continue;
        };
        if let Ok(data) = store.get(coll, &id) {
            out.extend(owner_fields(coll, &data));
        }
    }
    Ok(out)
}
