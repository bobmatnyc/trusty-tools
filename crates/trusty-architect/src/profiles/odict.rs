//! Python `dict` operations on a [`PyValue::Dict`], insertion order kept (#12285).
//!
//! Why: the ported scripts read a JSON file, edit it with `setdefault`,
//! item assignment and `del`, and write it back; `serde_json`'s map sorts
//! its keys, so the written file would reorder. [`PyValue::Dict`] keeps the
//! file's order.
//! What: lookups ([`get`], [`get_mut`]), assignment that keeps an existing
//! key's place ([`set`]), [`setdefault`], [`remove`], and small builders.
//! Test: `odict_keeps_insertion_order`.

use crate::pyjson_load::PyValue;

/// The pairs of a dict value, `None` for any other value.
pub(crate) fn pairs(v: &PyValue) -> Option<&[(String, PyValue)]> {
    match v {
        PyValue::Dict(p) => Some(p),
        _ => None,
    }
}

/// `d.get(k)` on a dict value; `None` for a missing key or a non-dict.
pub(crate) fn get<'a>(v: &'a PyValue, k: &str) -> Option<&'a PyValue> {
    pairs(v)?.iter().find(|(n, _)| n == k).map(|(_, x)| x)
}

/// A mutable `d[k]`, `None` when absent or not a dict.
pub(crate) fn get_mut<'a>(v: &'a mut PyValue, k: &str) -> Option<&'a mut PyValue> {
    match v {
        PyValue::Dict(p) => p.iter_mut().find(|(n, _)| n == k).map(|(_, x)| x),
        _ => None,
    }
}

/// `d[k] = x`: an existing key keeps its place, a new one goes last.
/// A non-dict `v` is left unchanged.
pub(crate) fn set(v: &mut PyValue, k: &str, x: PyValue) {
    if let PyValue::Dict(p) = v {
        match p.iter_mut().find(|(n, _)| n == k) {
            Some(slot) => slot.1 = x,
            None => p.push((k.to_owned(), x)),
        }
    }
}

/// `d.setdefault(k, x)`, then the value now at `k` (`None` when `v` is not a dict).
pub(crate) fn setdefault<'a>(v: &'a mut PyValue, k: &str, x: PyValue) -> Option<&'a mut PyValue> {
    if get(v, k).is_none() {
        set(v, k, x);
    }
    get_mut(v, k)
}

/// `del d[k]`; true when the key was there.
pub(crate) fn remove(v: &mut PyValue, k: &str) -> bool {
    match v {
        PyValue::Dict(p) => {
            let before = p.len();
            p.retain(|(n, _)| n != k);
            p.len() != before
        }
        _ => false,
    }
}

/// A string value.
pub(crate) fn text(s: &str) -> PyValue {
    PyValue::Str(s.to_owned())
}

/// A dict from `(key, value)` pairs, in order.
pub(crate) fn dict(items: Vec<(&str, PyValue)>) -> PyValue {
    PyValue::Dict(items.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

/// `None` as JSON null, else the string.
pub(crate) fn opt_text(s: Option<&str>) -> PyValue {
    s.map_or(PyValue::Null, text)
}

/// The string inside a value, `None` for any other kind.
pub(crate) fn as_str(v: Option<&PyValue>) -> Option<&str> {
    match v {
        Some(PyValue::Str(s)) => Some(s),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn odict_keeps_insertion_order() {
        let mut d = dict(vec![("b", text("1")), ("a", text("2"))]);
        set(&mut d, "b", text("3"));
        set(&mut d, "c", text("4"));
        assert!(remove(&mut d, "a"));
        assert!(!remove(&mut d, "zz"));
        setdefault(&mut d, "b", text("ignored"));
        let keys: Vec<&str> = pairs(&d)
            .unwrap_or(&[])
            .iter()
            .map(|(k, _)| k.as_str())
            .collect();
        assert_eq!(keys, ["b", "c"]);
        assert_eq!(as_str(get(&d, "b")), Some("3"));
    }
}
