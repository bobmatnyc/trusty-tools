//! The Architect's inbox: PM messages, their ack cursor, and the push hook (#12288).
//!
//! Why: PMs and watched sessions reach the Architect through files in
//! `inbox/`; the port keeps every reader and writer of those files byte
//! compatible until the cutover removes the scripts.
//! What: [`cursor`] is `pm_cursor.py`'s read side (messages, unread, acks,
//! wake alert, push-due); [`escalate`] its escalation and hook block;
//! [`hook`] is `notify-supervisor.sh`; [`install`] is
//! `install-notify-hook.sh`; [`cli`] is the command line, which also carries
//! `pm-notify.sh` (`pm_intake.py notify`) and `pm_intake.py`'s cursor verbs;
//! [`receipt`] is the notify read-back and the `receipt` verb (#12320);
//! [`digest`] is `pm-digest.py` (#12301); [`lines`] streams a record's lines.
//! Test: `tests/inbox_parity.rs`.

pub mod cli;
pub mod cursor;
pub mod digest; // #12301 wire-2: pm-digest.py
pub mod escalate;
pub mod hook;
pub mod install;
pub(crate) mod lines; // ar-Tpx: stream inbox records line by line
#[cfg(test)]
mod lines_tests;
pub mod receipt;

use serde_json::Value;

use crate::pyjson_load::{PyInt, PyValue};

/// A Python-typed value as `serde_json` holds it (for the shared classifier).
pub(crate) fn to_json(v: &PyValue) -> Value {
    match v {
        PyValue::Null => Value::Null,
        PyValue::Bool(b) => Value::Bool(*b),
        PyValue::Int(PyInt::Small(i)) => Value::from(*i),
        PyValue::Int(PyInt::Big(t)) => t
            .parse::<f64>()
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map_or(Value::Null, Value::Number),
        PyValue::Float(f) => serde_json::Number::from_f64(*f).map_or(Value::Null, Value::Number),
        PyValue::Str(s) => Value::String(s.clone()),
        PyValue::List(items) => Value::Array(items.iter().map(to_json).collect()),
        PyValue::Dict(pairs) => {
            Value::Object(pairs.iter().map(|(k, x)| (k.clone(), to_json(x))).collect())
        }
    }
}
