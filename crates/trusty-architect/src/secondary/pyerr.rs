//! The Python exceptions the secondary guard prints, as `str(e)` and `repr(e)` (#12286).
//!
//! Why: the guard writes exception text into deny reasons (`fault, denied
//! (KeyError: 'ts')`, `context unusable: KeyError('user')`) and into the
//! prompt hook's stderr; the port must name the same class in the same words.
//! What: [`PyErr`] holds the class name, `str(e)` and `repr(e)`; one
//! constructor per exception shape the scripts raise.
//! Test: the `ctx-*`, `burst-*-row` and `prompt-*` goldens in `tests/secondary_parity.rs`.

use std::io;

use crate::pyjson_load::DecodeError;
use crate::pystr::py_repr;

/// One Python exception: `type(e).__name__`, `str(e)` and `repr(e)`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{class}: {text}")]
pub struct PyErr {
    /// `type(e).__name__`.
    pub class: String,
    /// `str(e)`.
    pub text: String,
    /// `repr(e)`.
    pub repr: String,
}

impl PyErr {
    /// An exception built from one message argument (`ValueError('x')`).
    pub(crate) fn msg(class: &str, text: &str) -> Self {
        Self {
            class: class.to_owned(),
            text: text.to_owned(),
            repr: format!("{class}({})", py_repr(text)),
        }
    }

    /// `ValueError(text)`.
    pub(crate) fn value(text: &str) -> Self {
        Self::msg("ValueError", text)
    }

    /// `TypeError(text)`.
    pub(crate) fn type_error(text: &str) -> Self {
        Self::msg("TypeError", text)
    }

    /// `KeyError(key)`: `str()` is the key's repr.
    pub(crate) fn key(key: &str) -> Self {
        Self {
            class: "KeyError".into(),
            text: py_repr(key),
            repr: format!("KeyError({})", py_repr(key)),
        }
    }

    /// `AttributeError: '<type>' object has no attribute '<name>'`.
    pub(crate) fn attribute(type_name: &str, name: &str) -> Self {
        Self::msg(
            "AttributeError",
            &format!("'{type_name}' object has no attribute '{name}'"),
        )
    }

    /// `TypeError` for `value[key]` with a `str` key on a non-dict.
    pub(crate) fn not_subscriptable(type_name: &str) -> Self {
        Self::type_error(&match type_name {
            "list" => "list indices must be integers or slices, not str".to_owned(),
            "str" => "string indices must be integers, not 'str'".to_owned(),
            t => format!("'{t}' object is not subscriptable"),
        })
    }

    /// `json.JSONDecodeError`.
    pub(crate) fn json(e: &DecodeError) -> Self {
        Self::msg("JSONDecodeError", &e.py_str())
    }

    /// The `OSError` subclass for `e` raised on `path`.
    pub(crate) fn os(e: &io::Error, path: &str) -> Self {
        let class = crate::writers::os_class(e);
        let text = crate::writers::errno_text(e, path);
        let repr = match e.raw_os_error() {
            Some(n) => format!("{class}({n}, {})", py_repr(&strerror(e))),
            None => format!("{class}({})", py_repr(&text)),
        };
        Self {
            class: class.into(),
            text,
            repr,
        }
    }

    /// `UnicodeDecodeError` for `bytes` that are not UTF-8.
    pub(crate) fn unicode(bytes: &[u8], e: &std::str::Utf8Error) -> Self {
        let text = crate::pyjson_file::decode_error(bytes, e);
        let start = e.valid_up_to();
        let end = e.error_len().map_or(bytes.len(), |n| start + n);
        let reason = text.rsplit(": ").next().unwrap_or_default().to_owned();
        Self {
            class: "UnicodeDecodeError".into(),
            repr: format!(
                "UnicodeDecodeError('utf-8', {}, {start}, {end}, {})",
                bytes_repr(bytes),
                py_repr(&reason)
            ),
            text,
        }
    }
}

/// The OS message alone (`Permission denied`), as `OSError.strerror`.
fn strerror(e: &io::Error) -> String {
    let msg = e.to_string();
    msg.split(" (os error").next().unwrap_or(&msg).to_owned()
}

/// Python's `repr()` of a `bytes` value.
fn bytes_repr(bytes: &[u8]) -> String {
    let quote = if bytes.contains(&b'\'') && !bytes.contains(&b'"') {
        b'"'
    } else {
        b'\''
    };
    let mut out = String::from("b");
    out.push(char::from(quote));
    for &b in bytes {
        match b {
            b'\\' => out.push_str("\\\\"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            b if b == quote => {
                out.push('\\');
                out.push(char::from(b));
            }
            0x20..=0x7e => out.push(char::from(b)),
            b => out.push_str(&format!("\\x{b:02x}")),
        }
    }
    out.push(char::from(quote));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reprs_match_python() {
        assert_eq!(PyErr::key("ts").text, "'ts'");
        assert_eq!(PyErr::key("ts").repr, "KeyError('ts')");
        assert_eq!(
            PyErr::not_subscriptable("str").repr,
            "TypeError(\"string indices must be integers, not 'str'\")"
        );
        let bad: Vec<u8> = vec![b'a', b'\'', 0xff];
        let e = std::str::from_utf8(&bad).unwrap_err();
        assert_eq!(
            PyErr::unicode(&bad, &e).repr,
            "UnicodeDecodeError('utf-8', b\"a'\\xff\", 2, 3, 'invalid start byte')"
        );
        let io = io::Error::from_raw_os_error(libc::EACCES);
        let p = PyErr::os(&io, "/x");
        assert_eq!(p.repr, "PermissionError(13, 'Permission denied')");
        assert_eq!(p.text, "[Errno 13] Permission denied: '/x'");
    }
}
