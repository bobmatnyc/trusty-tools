//! The `urllib.parse` and number-parsing pieces the server's routes use.
//!
//! Why: routing, the doc reader's path checks and the query parameters must
//! split and decode a request target exactly as `urlsplit`, `unquote`,
//! `parse_qs`, `int()` and `float()` do, or a golden case answers differently.
//! What: [`split_target`], [`unquote`], [`parse_qs`] (blank values dropped,
//! as `keep_blank_values=False`), [`py_int`] and [`py_float`].
//! Test: `url_helpers_follow_python` and the parity cases in
//! `tests/dashboard_serve_parity.rs` (`api-cli-profiles-error`, `api-viz-days`).

/// `(path, query)` of a request target: the fragment is dropped, the query
/// is the text after the first `?`. Known gap: an absolute-form target
/// (`http://host/x`) keeps its scheme and host in the path.
pub(crate) fn split_target(target: &str) -> (&str, &str) {
    let no_frag = target.split_once('#').map_or(target, |(a, _)| a);
    no_frag.split_once('?').unwrap_or((no_frag, ""))
}

/// `urllib.parse.unquote`: `%XX` escapes decoded as UTF-8, bad bytes replaced.
pub(crate) fn unquote(s: &str) -> String {
    if !s.contains('%') {
        return s.to_owned();
    }
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = |c: u8| (c as char).to_digit(16);
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `parse_qs(query)`: `(key, values)` in first-seen key order; pairs without
/// `=` and pairs with an empty value are dropped; `+` is a space.
pub(crate) fn parse_qs(query: &str) -> Vec<(String, Vec<String>)> {
    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    for pair in query.split('&') {
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        if v.is_empty() {
            continue;
        }
        let k = unquote(&k.replace('+', " "));
        let v = unquote(&v.replace('+', " "));
        match out.iter_mut().find(|(name, _)| *name == k) {
            Some((_, vs)) => vs.push(v),
            None => out.push((k, vec![v])),
        }
    }
    out
}

/// The first value of `key`, as `(q.get(key) or [None])[0]`.
pub(crate) fn first<'a>(q: &'a [(String, Vec<String>)], key: &str) -> Option<&'a str> {
    q.iter()
        .find(|(k, _)| k == key)
        .and_then(|(_, v)| v.first())
        .map(String::as_str)
}

/// Strips Python's whitespace and removes `_` digit separators; `None` when
/// a separator is not between two digits.
fn py_digits(s: &str) -> Option<String> {
    let t = s.trim_matches(|c: char| c.is_whitespace());
    if !t.contains('_') {
        return Some(t.to_owned());
    }
    let cs: Vec<char> = t.chars().collect();
    for (i, c) in cs.iter().enumerate() {
        if *c == '_'
            && !(i > 0
                && i + 1 < cs.len()
                && cs[i - 1].is_ascii_digit()
                && cs[i + 1].is_ascii_digit())
        {
            return None;
        }
    }
    Some(t.replace('_', ""))
}

/// `int(s)` for base-10 text; `None` where Python raises `ValueError`.
/// Known gap: a value past `i64` is refused (Python takes it).
pub(crate) fn py_int(s: &str) -> Option<i64> {
    let t = py_digits(s)?;
    let digits = t.strip_prefix(['+', '-']).unwrap_or(&t);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    t.strip_prefix('+').unwrap_or(&t).parse().ok()
}

/// `float(s)`; `None` where Python raises `ValueError`.
pub(crate) fn py_float(s: &str) -> Option<f64> {
    let t = py_digits(s)?;
    let body = t
        .strip_prefix(['+', '-'])
        .unwrap_or(&t)
        .to_ascii_lowercase();
    let neg = t.starts_with('-');
    let special = match body.as_str() {
        "nan" => Some(f64::NAN),
        "inf" | "infinity" => Some(f64::INFINITY),
        _ => None,
    };
    if let Some(v) = special {
        return Some(if neg { -v } else { v });
    }
    let ok = body
        .bytes()
        .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'+' | b'-'))
        && body.bytes().any(|b| b.is_ascii_digit());
    if !ok {
        return None;
    }
    t.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_helpers_follow_python() {
        assert_eq!(split_target("/a/b?x=1#f"), ("/a/b", "x=1"));
        assert_eq!(unquote("%2e%2e/a%20b%zz%"), "../a b%zz%");
        let q = parse_qs("a=1&b=&c&a=2&d=x+y");
        assert_eq!(
            q,
            vec![
                ("a".to_owned(), vec!["1".to_owned(), "2".to_owned()]),
                ("d".to_owned(), vec!["x y".to_owned()])
            ]
        );
        assert_eq!(py_int(" +4 "), Some(4));
        assert_eq!(py_int("1_0"), Some(10));
        assert_eq!(py_int("1.5"), None);
        assert_eq!(py_int("_1"), None);
        assert_eq!(py_float("5"), Some(5.0));
        assert_eq!(py_float("-inf"), Some(f64::NEG_INFINITY));
        assert_eq!(py_float("soon"), None);
    }
}
