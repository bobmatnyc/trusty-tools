//! Python semantics the W3c-2 hooks need: exceptions by name, `float()`,
//! `int()`, comparison for `sorted` and `max`, and the shared `NON_OWNER`
//! prompt test (#12291 W3c-2).
//!
//! Why: the scripts' output depends on where Python raises (a guard turns a
//! raise into a context line, a stderr line, or no output at all), so the
//! port names each raise by its exception type.
//! What: [`PyErr`], [`py_float`], [`py_int_text`], [`cmp`], [`eq`] and
//! [`non_owner`].
//! Test: `pending_dedupe_matches_python_goldens`, `owner_prompt_matches_python_goldens`
//! (tests/hooks_w3c2_parity.rs).

use std::cmp::Ordering;

use crate::pyjson_load::{PyInt, PyValue};
use crate::pystr::{is_word, lstrip, py_repr};
use crate::pyval::{cmp_int, type_name};

/// A Python exception: its type name and its argument.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PyErr {
    /// `type(e).__name__`, e.g. `OSError`.
    pub kind: String,
    /// The single argument the exception was raised with.
    pub msg: String,
}

/// The `OSError` subclasses a script's `except OSError` catches.
const OS_ERRORS: [&str; 18] = [
    "OSError",
    "IOError",
    "EnvironmentError",
    "FileNotFoundError",
    "FileExistsError",
    "PermissionError",
    "IsADirectoryError",
    "NotADirectoryError",
    "TimeoutError",
    "InterruptedError",
    "BlockingIOError",
    "ChildProcessError",
    "ProcessLookupError",
    "ConnectionError",
    "BrokenPipeError",
    "ConnectionAbortedError",
    "ConnectionRefusedError",
    "ConnectionResetError",
];

impl PyErr {
    /// An exception of type `kind` raised with `msg`.
    pub fn new(kind: &str, msg: impl Into<String>) -> Self {
        Self {
            kind: kind.to_owned(),
            msg: msg.into(),
        }
    }

    /// `str(e)`: the argument; a `KeyError` shows it quoted.
    pub fn text(&self) -> String {
        if self.kind == "KeyError" {
            py_repr(&self.msg)
        } else {
            self.msg.clone()
        }
    }

    /// `repr(e)`: `Kind('msg')`.
    pub fn repr(&self) -> String {
        format!("{}({})", self.kind, py_repr(&self.msg))
    }

    /// `f"{type(e).__name__}: {e}"`.
    pub fn line(&self) -> String {
        format!("{}: {}", self.kind, self.text())
    }

    /// True when `except OSError` catches it.
    pub fn is_os_error(&self) -> bool {
        OS_ERRORS.contains(&self.kind.as_str())
    }
}

/// `AttributeError: '<type>' object has no attribute 'get'`.
pub(crate) fn no_get(v: &PyValue) -> PyErr {
    PyErr::new(
        "AttributeError",
        format!("'{}' object has no attribute 'get'", type_name(v)),
    )
}

/// `float(v)`.
pub(crate) fn py_float(v: &PyValue) -> Result<f64, PyErr> {
    match v {
        PyValue::Bool(b) => Ok(f64::from(u8::from(*b))),
        PyValue::Int(PyInt::Small(n)) => Ok(*n as f64),
        PyValue::Int(PyInt::Big(s)) => s
            .parse::<f64>()
            .map_err(|_| PyErr::new("OverflowError", "int too large to convert to float")),
        PyValue::Float(f) => Ok(*f),
        PyValue::Str(s) => {
            let t = crate::pystr::strip(s).replace('_', "");
            t.parse::<f64>().map_err(|_| {
                PyErr::new(
                    "ValueError",
                    format!("could not convert string to float: {}", py_repr(s)),
                )
            })
        }
        other => Err(PyErr::new(
            "TypeError",
            format!(
                "float() argument must be a string or a real number, not '{}'",
                type_name(other)
            ),
        )),
    }
}

/// `int(s)` of a string: surrounding whitespace, a sign, and `_` between digits.
pub(crate) fn py_int_text(s: &str) -> Result<i64, PyErr> {
    let bad = || {
        PyErr::new(
            "ValueError",
            format!("invalid literal for int() with base 10: {}", py_repr(s)),
        )
    };
    let t = crate::pystr::strip(s);
    let (neg, digits) = match t.strip_prefix('-') {
        Some(d) => (true, d),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let ok = !digits.is_empty()
        && !digits.starts_with('_')
        && !digits.ends_with('_')
        && !digits.contains("__")
        && digits.chars().all(|c| c.is_ascii_digit() || c == '_');
    if !ok {
        return Err(bad());
    }
    let n: i64 = digits.replace('_', "").parse().map_err(|_| bad())?;
    Ok(if neg { -n } else { n })
}

fn num(v: &PyValue) -> Option<f64> {
    match v {
        PyValue::Bool(_) | PyValue::Int(_) | PyValue::Float(_) => py_float(v).ok(),
        _ => None,
    }
}

/// `a == b` with Python's numeric tower (`1 == 1.0 == True`) and order-free dicts.
pub(crate) fn eq(a: &PyValue, b: &PyValue) -> bool {
    match (a, b) {
        (PyValue::Int(x), PyValue::Int(y)) => cmp_int(x, y) == Ordering::Equal,
        (PyValue::Str(x), PyValue::Str(y)) => x == y,
        (PyValue::Null, PyValue::Null) => true,
        (PyValue::List(x), PyValue::List(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| eq(p, q))
        }
        (PyValue::Dict(x), PyValue::Dict(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(k, v)| y.iter().any(|(k2, v2)| k == k2 && eq(v, v2)))
        }
        _ => matches!((num(a), num(b)), (Some(x), Some(y)) if x == y),
    }
}

/// `a < b` as an ordering; mismatched types are Python's `TypeError`.
pub(crate) fn cmp(a: &PyValue, b: &PyValue) -> Result<Ordering, PyErr> {
    match (a, b) {
        (PyValue::Int(x), PyValue::Int(y)) => Ok(cmp_int(x, y)),
        (PyValue::Str(x), PyValue::Str(y)) => Ok(x.cmp(y)),
        (PyValue::List(x), PyValue::List(y)) => {
            for (p, q) in x.iter().zip(y) {
                if !eq(p, q) {
                    return cmp(p, q);
                }
            }
            Ok(x.len().cmp(&y.len()))
        }
        _ => match (num(a), num(b)) {
            (Some(x), Some(y)) => Ok(x.partial_cmp(&y).unwrap_or(Ordering::Equal)),
            _ => Err(PyErr::new(
                "TypeError",
                format!(
                    "'<' not supported between instances of '{}' and '{}'",
                    type_name(a),
                    type_name(b)
                ),
            )),
        },
    }
}

/// `sorted(v)` (stable) over Python comparison; the first failed compare raises.
pub(crate) fn sort_by_key<T>(v: &mut [T], key: impl Fn(&T) -> &PyValue) -> Result<(), PyErr> {
    let mut err = None;
    v.sort_by(|a, b| {
        cmp(key(a), key(b)).unwrap_or_else(|e| {
            err.get_or_insert(e);
            Ordering::Equal
        })
    });
    err.map_or(Ok(()), Err)
}

/// `re.I` folding for the `NON_OWNER` keywords, with the non-ASCII letters
/// Python's ignore-case also maps onto them (`ſ`, `ı`, the Kelvin sign).
fn fold(c: char) -> char {
    match c {
        '\u{17f}' => 's',
        '\u{131}' => 'i',
        '\u{212a}' => 'k',
        c => c.to_ascii_lowercase(),
    }
}

fn starts_ci(text: &str, pat: &str) -> Option<usize> {
    let mut it = text.char_indices();
    for p in pat.chars() {
        let (_, c) = it.next()?;
        if fold(c) != p {
            return None;
        }
    }
    Some(it.next().map_or(text.len(), |(i, _)| i))
}

/// `NON_OWNER.match(prompt)` (shared by `ilio-stop.py` and
/// `pending_hook_dedupe.py`): `^\s*` then `[poll`, `[heartbeat`, `[handback`,
/// `[relay`, `[mcp`, `[cross-session`, `[tm-`, or `<channel` / `<cross-session`
/// at a word boundary, ignoring case.
pub fn non_owner(prompt: &str) -> bool {
    let p = lstrip(prompt);
    const BRACKET: [&str; 7] = [
        "[poll",
        "[heartbeat",
        "[handback",
        "[relay",
        "[mcp",
        "[cross-session",
        "[tm-",
    ];
    if BRACKET.iter().any(|k| starts_ci(p, k).is_some()) {
        return true;
    }
    ["<channel", "<cross-session"]
        .iter()
        .any(|k| starts_ci(p, k).is_some_and(|end| !p[end..].chars().next().is_some_and(is_word)))
}
