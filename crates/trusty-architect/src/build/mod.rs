//! The dashboard's Build view logic: the per-PR pipeline, its waits, the
//! owner and ledger context joined to it, and the run-cancel request.
//!
//! Why: the Architect's `build_pipeline.py`, `build_waits.py`,
//! `build_context.py` and `dashboard_cancel.py` move to Rust before the
//! cutover (#12284); the Python stays until then.
//! What: [`pipeline::pipeline`] is `build_pipeline.pipeline` (stages, stale
//! PRs, holdups, binaries) with [`waits`] annotating each row; [`context::read`]
//! is `build_context.read` over documents and ledger metas the caller reads;
//! [`cancel`] holds the cancel request's checks, decision, audit row and the
//! `gh run cancel` call. Values are [`PyValue`]s, so a result prints with
//! `json.dumps`' bytes ([`crate::pyval::dumps`]).
//! Rig names the scripts hard-code (the owner's label, the runner host, the
//! gh config directory per owner) are inputs: [`BuildRig`], `cancel::GhDirs`.
//! Known gap: a number the scripts pass through unchanged is read as a float,
//! so an integer timestamp in the input prints as `N.0`; a non-string where a
//! string is expected reads as absent where Python raises.
//! Test: `build_pipeline_matches_python_goldens`,
//! `build_context_matches_python_goldens`, `build_cancel_matches_python_goldens`.
// #12284: the W2d build port. See #12277 for the shared rig table.

mod cancel;
mod context;
mod dash; // #12293: dashboard_build
mod dash_text;
mod pipeline;
pub mod refresh; // #12471: item a, the gh refresh pool
mod stages;
mod text;
mod waits;

#[cfg(test)]
mod tests;

pub use dash::build_json;
// #12717: PR3a-2, the Build view's inputs read a job line's `path=`.
pub(crate) use dash_text::kv_fields;

use crate::pyjson_load::PyValue;
use crate::pystrptime::strptime;
use crate::pyval::{py_str, truthy};

/// The rig names the Build view prints. See #12277.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildRig {
    /// The owner's label in a wait (`"<label>: D12 ..."`).
    pub owner_label: String,
    /// The display name of the gate host.
    pub runner_host: String,
    /// The lower-case token that marks a runner as the gate host: a runner
    /// name containing it, or a label equal to it.
    pub runner_match: String,
}

static NULL: PyValue = PyValue::Null;

/// `d.get(k)` with a missing key or a non-dict read as `None`.
pub(crate) fn g<'a>(v: &'a PyValue, k: &str) -> &'a PyValue {
    crate::pyval::get(v, k).unwrap_or(&NULL)
}

/// The text of a `str` value.
pub(crate) fn s_of(v: &PyValue) -> Option<&str> {
    match v {
        PyValue::Str(s) => Some(s),
        _ => None,
    }
}

/// `v or ""` for a value expected to be a `str`.
pub(crate) fn s_or_empty(v: &PyValue) -> &str {
    s_of(v).unwrap_or("")
}

/// `str(v)` when `v` is truthy, else `alt`.
pub(crate) fn str_or(v: &PyValue, alt: &str) -> String {
    if truthy(v) { py_str(v) } else { alt.to_owned() }
}

/// The items of a list value (`v or []`).
pub(crate) fn list(v: &PyValue) -> &[PyValue] {
    match v {
        PyValue::List(l) => l,
        _ => &[],
    }
}

/// A float or `None`.
pub(crate) fn num(v: Option<f64>) -> PyValue {
    v.map_or(PyValue::Null, PyValue::Float)
}

/// An int or `None`.
pub(crate) fn int(v: Option<i64>) -> PyValue {
    v.map_or(PyValue::Null, |n| {
        PyValue::Int(crate::pyjson_load::PyInt::Small(n))
    })
}

/// A `str` value.
pub(crate) fn st(s: &str) -> PyValue {
    PyValue::Str(s.to_owned())
}

/// A dict in insertion order.
pub(crate) fn dict(pairs: Vec<(&str, PyValue)>) -> PyValue {
    PyValue::Dict(pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

/// A number value as `f64` (`None` for anything else).
pub(crate) fn as_f64(v: &PyValue) -> Option<f64> {
    match v {
        PyValue::Float(f) => Some(*f),
        PyValue::Int(crate::pyjson_load::PyInt::Small(n)) => Some(*n as f64),
        _ => None,
    }
}

/// An `int` value as `i64`.
pub(crate) fn as_i64(v: &PyValue) -> Option<i64> {
    match v {
        PyValue::Int(crate::pyjson_load::PyInt::Small(n)) => Some(*n),
        _ => None,
    }
}

fn epoch_of(s: &str, n: usize, fmt: &str) -> Option<f64> {
    let head: String = s.chars().take(n).collect();
    strptime(&head, fmt).map(|(micros, _)| micros as f64 / 1e6)
}

/// `build_pipeline.ts_of`: a GitHub time's epoch, `None` for empty, the zero
/// time (`0001...`) and text that does not parse.
pub(crate) fn ts_of(v: &PyValue) -> Option<f64> {
    let s = s_of(v)?;
    if s.is_empty() || s.starts_with("0001") {
        return None;
    }
    epoch_of(s, 19, "%Y-%m-%dT%H:%M:%S")
}

/// `build_waits.iso_epoch`: `YYYY-MM-DDTHH:MM:SSZ` or `YYYY-MM-DDTHH:MMZ`.
pub(crate) fn iso_epoch(v: &PyValue) -> Option<f64> {
    let s = py_str(v);
    epoch_of(&s, 20, "%Y-%m-%dT%H:%M:%SZ").or_else(|| epoch_of(&s, 17, "%Y-%m-%dT%H:%MZ"))
}

/// A Build view input that could not be read.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum BuildError {
    /// The input is not JSON (Python's `JSONDecodeError` text).
    #[error("invalid JSON input: {0}")]
    Json(String),
    /// A required field is missing or has the wrong type.
    #[error("input field `{0}` is missing or not a number")]
    Field(&'static str),
    /// The audit row of a decided cancel request was not written; the
    /// reply (`status`) is withheld (#12284 fail-closed).
    #[error("cancel audit row not written (reply {status} withheld): {error}")]
    Audit {
        /// The status the reply would have had.
        status: u16,
        /// The append failure, naming the log's path.
        error: String,
    },
    /// #12302: the Build view lookup failed, or gave text that is not a
    /// JSON list; the server answers 500 and no audit row is written.
    #[error("build view lookup failed: {0}")]
    Lookup(String),
}

/// `json.dumps(build_pipeline.pipeline(now, since, rows, events, ext))`.
///
/// Why: the one entry point the dashboard server (W5b) and the parity
/// harness call.
/// What: `input` is `{now, since, rows, events, ext}`; `rows` items are
/// `[repo, runs, prs, extra]`, `ext` is a [`context_json`] result or `null`.
/// Test: `build_pipeline_matches_python_goldens`,
/// `build_pipeline_bin_prints_the_golden`.
///
/// # Errors
/// [`BuildError`] when `input` is not JSON or `now`/`since` is not a number.
pub fn pipeline_json(input: &str, rig: &BuildRig) -> Result<String, BuildError> {
    let v = crate::pyjson_load::loads(input).map_err(|e| BuildError::Json(e.py_str()))?;
    let now = as_f64(g(&v, "now")).ok_or(BuildError::Field("now"))?;
    let since = as_f64(g(&v, "since")).ok_or(BuildError::Field("since"))?;
    let ext = match g(&v, "ext") {
        PyValue::Null => None,
        e => Some(waits::Ext::from_value(e)),
    };
    let out = pipeline::pipeline(
        now,
        since,
        list(g(&v, "rows")),
        list(g(&v, "events")),
        ext.as_ref(),
        rig,
    );
    Ok(crate::pyval::dumps(&out, None, true))
}

/// `json.dumps(build_context.read(Store(root), ...))` with the ledger metas
/// given as `(session, state_path)` pairs, or the text of the error
/// `dashboard_il.discover` raised (that reader is outside this slice).
///
/// Why: see [`context`]; the store is read as the frozen Python reads it.
/// Test: `build_context_matches_python_goldens`.
pub fn context_json(
    store_root: &str,
    format: crate::dashboard::Format,
    metas: Result<Vec<(String, String)>, String>,
) -> String {
    let docs = |coll: &str| {
        crate::tasks::store_read::list_docs(store_root, format, coll)
            .map(|ds| ds.into_iter().map(|d| (d.id, d.data)).collect::<Vec<_>>())
    };
    let metas = metas.map(|ms| {
        ms.into_iter()
            .map(|(session, state_path)| context::Meta {
                session,
                state_path,
            })
            .collect()
    });
    let ext = context::read(docs("sessions"), docs("items"), metas);
    crate::pyval::dumps(&ext.value(), None, true)
}

pub use cancel::{GhDirs, gh_cancel};

/// The reply to one cancel request: status, JSON body, and the audit line
/// [`cancel_reply`] appended (`None` when the request was refused before the lookup).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CancelReply {
    /// The HTTP status.
    pub status: u16,
    /// `json.dumps` of the reply body.
    pub body: String,
    /// `json.dumps` of the audit row.
    pub audit: Option<String>,
}

/// `dashboard_cancel.handle` after its guard and body read.
///
/// Why: the cancel route's decision, testable without a server.
/// What: `body` is the request JSON, `lookup` the Build view's items as a
/// JSON list, `cancel` the run cancel ([`gh_cancel`] in production).
/// An audit row goes to `<inbox>/build-cancels.jsonl` for every request
/// that passes validation and lookup, as the script writes it.
/// Test: `build_cancel_matches_python_goldens`,
/// `cancel_reply_fails_closed_when_the_audit_log_is_unwritable`,
/// `cancel_reply_fails_closed_when_the_lookup_fails`,
/// `cancel_audit_terminates_a_torn_tail`.
///
/// # Errors
/// [`BuildError::Json`] when `body` is not JSON; [`BuildError::Lookup`] when
/// `lookup` fails or its text is not a JSON list (no audit row);
/// [`BuildError::Audit`] when the audit row was not appended, whatever the
/// decision. On `Lookup` and `Audit` the server answers HTTP 500, never the
/// withheld reply (#12284, #12302).
pub fn cancel_reply<E: std::fmt::Display>(
    body: &str,
    lookup: impl FnOnce() -> Result<String, E>,
    cancel: impl FnOnce(&str, &str) -> (bool, String),
    inbox: &std::path::Path,
    ts: &str,
    who: &str,
) -> Result<CancelReply, BuildError> {
    let b = crate::pyjson_load::loads(body).map_err(|e| BuildError::Json(e.py_str()))?;
    let items = || {
        let text = lookup().map_err(|e| e.to_string())?;
        match crate::pyjson_load::loads(&text) {
            Ok(PyValue::List(items)) => Ok(items),
            Ok(other) => Err(format!(
                "items are {}, not a list",
                crate::pyval::type_name(&other)
            )),
            Err(e) => Err(e.py_str()),
        }
    };
    let d = cancel::decide(&b, items, cancel, ts, who).map_err(BuildError::Lookup)?;
    if let Some(row) = &d.audit {
        cancel::audit(inbox, row).map_err(|error| BuildError::Audit {
            status: d.status,
            error,
        })?;
    }
    Ok(CancelReply {
        status: d.status,
        body: crate::pyval::dumps(&d.payload, None, true),
        audit: d.audit.as_ref().map(|r| crate::pyval::dumps(r, None, true)),
    })
}

/// `who(headers)` over a header lookup.
pub fn cancel_who(header: impl Fn(&str) -> Option<String>) -> String {
    cancel::who(header)
}
