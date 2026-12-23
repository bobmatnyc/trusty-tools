//! Python's `float()`, `int()` and comparisons on a loaded JSON value, as
//! `gh_limit.py` applies them to its stamp and to the REST answer (#12294 C4a).
//!
//! Why: the poll reads every stored field through `float(...)` or `int(...)`;
//! a malformed stamp must raise the script's exception, never read as 0.
//! What: [`float_of`], [`float_or0`], [`int_of`], [`num_of`], [`num_eq`] and
//! [`ascii`] (`json.dump`'s `ensure_ascii`), with the script's messages.
//! Test: `gh_limit_poll_matches_the_freeze_goldens`.

use super::{GhLimitError, raised};
use crate::il::json::Json;
use crate::poller::pyfmt::{py_float, py_int};
use crate::pystr::py_repr;

/// `type(v).__name__`.
pub(crate) fn type_name(v: &Json) -> &'static str {
    match v {
        Json::Null => "NoneType",
        Json::Bool(_) => "bool",
        Json::Int(_) => "int",
        Json::Float(_) => "float",
        Json::Str(_) => "str",
        Json::Arr(_) => "list",
        Json::Obj(_) => "dict",
    }
}

/// `float(v)`.
pub(crate) fn float_of(v: &Json) -> Result<f64, GhLimitError> {
    match v {
        Json::Bool(b) => Ok(f64::from(u8::from(*b))),
        Json::Int(n) => Ok(*n as f64),
        Json::Float(f) => Ok(*f),
        Json::Str(s) => py_float(s).ok_or_else(|| {
            raised(
                "ValueError",
                &format!("could not convert string to float: {}", py_repr(s)),
            )
        }),
        other => Err(raised(
            "TypeError",
            &format!(
                "float() argument must be a string or a real number, not {}",
                py_repr(type_name(other))
            ),
        )),
    }
}

/// `float(v or 0)`: a missing or falsy value is `0.0`.
pub(crate) fn float_or0(v: Option<&Json>) -> Result<f64, GhLimitError> {
    match v {
        Some(v) if v.truthy() => float_of(v),
        _ => Ok(0.0),
    }
}

/// `int(v)`.
pub(crate) fn int_of(v: &Json) -> Result<i64, GhLimitError> {
    match v {
        Json::Bool(b) => Ok(i64::from(*b)),
        Json::Int(n) => Ok(*n),
        Json::Float(f) if f.is_finite() => Ok(f.trunc() as i64),
        Json::Float(_) => Err(raised(
            "OverflowError",
            "cannot convert float infinity to integer",
        )),
        Json::Str(s) => py_int(s).ok_or_else(|| {
            raised(
                "ValueError",
                &format!("invalid literal for int() with base 10: {}", py_repr(s)),
            )
        }),
        other => Err(raised(
            "TypeError",
            &format!(
                "int() argument must be a string, a bytes-like object or a real number, not {}",
                py_repr(type_name(other))
            ),
        )),
    }
}

/// A Python number: `bool` reads as `int`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Num {
    /// An `int`.
    Int(i64),
    /// A `float`.
    Float(f64),
}

impl Num {
    /// The value as a float.
    pub(crate) fn f(self) -> f64 {
        match self {
            Num::Int(n) => n as f64,
            Num::Float(x) => x,
        }
    }

    /// `str(n)`.
    pub(crate) fn text(self) -> String {
        match self {
            Num::Int(n) => n.to_string(),
            Num::Float(x) => crate::poller::pyfmt::py_float_repr(x),
        }
    }
}

/// The value as a number, `None` for a non-number (a comparison raises `TypeError`).
pub(crate) fn num_of(v: &Json) -> Option<Num> {
    match v {
        Json::Bool(b) => Some(Num::Int(i64::from(*b))),
        Json::Int(n) => Some(Num::Int(*n)),
        Json::Float(f) => Some(Num::Float(*f)),
        _ => None,
    }
}

/// `v == n` for an `int` `n`: `True` and `1.0` equal `1`.
pub(crate) fn num_eq(v: &Json, n: i64) -> bool {
    num_of(v).is_some_and(|x| match x {
        Num::Int(m) => m == n,
        Num::Float(f) => f == n as f64,
    })
}

/// `json.dump`'s `ensure_ascii`: every non-ASCII character as `\uXXXX`.
pub(crate) fn ascii(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_ascii() {
            out.push(c);
            continue;
        }
        let mut units = [0u16; 2];
        for u in c.encode_utf16(&mut units) {
            out.push_str(&format!("\\u{u:04x}"));
        }
    }
    out
}
