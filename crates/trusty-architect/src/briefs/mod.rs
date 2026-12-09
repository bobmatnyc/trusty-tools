//! The morning brief schedule and the daily dream digest: ports of `morning_brief.py` and `dream_catchup.py` (#12285).
//!
//! Why: both are standard Architect routines the poller raises on a
//! deterministic clock; the owner customises the brief in the dashboard.
//! What: [`morning`] resolves `meta/settings.morning_brief` and decides when a
//! brief is due; [`dream`] builds the digest and its daily clock;
//! [`dream_cli`] is `dream_catchup.py`'s command line. The owner's name,
//! the transcript directory and the store root are caller inputs (#12277).
//! Test: `tests/briefs_parity.rs`.

pub mod cred;
pub mod dream;
pub mod dream_cli;
pub mod morning;

use serde_json::Value;

use crate::pyjson_load::{PyInt, PyValue};

/// A `serde_json` value as Python holds it, for `repr()` and `str()`.
pub(crate) fn to_py(v: &Value) -> PyValue {
    match v {
        Value::Null => PyValue::Null,
        Value::Bool(b) => PyValue::Bool(*b),
        Value::Number(n) => match (n.as_i64(), n.as_u64(), n.as_f64()) {
            (Some(i), _, _) => PyValue::Int(PyInt::Small(i)),
            (None, Some(u), _) => PyValue::Int(PyInt::Big(u.to_string())),
            (_, _, f) => PyValue::Float(f.unwrap_or(f64::NAN)),
        },
        Value::String(s) => PyValue::Str(s.clone()),
        Value::Array(a) => PyValue::List(a.iter().map(to_py).collect()),
        Value::Object(m) => PyValue::Dict(m.iter().map(|(k, x)| (k.clone(), to_py(x))).collect()),
    }
}
