//! Python's `json.loads` for a `str`, error messages and value kinds included.
//!
//! Why: a ported config reader must say what the script says about a bad
//! file (#12028 AC1): `json.JSONDecodeError`'s message, line and column, and
//! the values Python accepts that `serde_json` refuses (`NaN`, `Infinity`,
//! integers past 64 bits, a repeated key).
//! What: [`loads`] follows CPython 3.14's C scanner (`Modules/_json.c`) over
//! code points: the same checks in the same order, so the first error and
//! its position match. [`PyValue::Dict`] keeps first-insertion order with the
//! last value of a repeated key, as `dict(pairs)` does.
//! Two values Python handles apart from the rest depend on the caller.
//! [`loads`], for every reader: a lone surrogate escape becomes U+FFFD (a
//! known gap: Rust strings cannot hold one) and an integer has any length.
//! [`loads_strict`], for the write commands of `dashboard-db`: a lone
//! surrogate becomes a mark the store refuses to write, and an integer past
//! [`MAX_INT_DIGITS`] is Python's `ValueError` (#14221).
//! Nesting deeper than [`MAX_DEPTH`] arrays and objects is an
//! error (#12028: a recursive scan must not overflow the stack); Python 3.14
//! decodes deeper and raises `RecursionError` near 200,000 levels.
//! Test: `architect_config_recordings_replay_clean_against_the_port`
//! (`bad-json-*` recordings), `loads_matches_python_errors`,
//! `readers_keep_a_lone_surrogate_and_a_long_integer`,
//! `strict_marks_a_lone_surrogate_and_refuses_a_long_integer`,
//! `deep_nesting_is_a_config_error_not_a_crash`,
//! `many_keys_load_in_linear_time_last_wins`.

use std::cell::Cell;
use std::collections::HashMap;

/// The deepest nesting of arrays and objects [`loads`] decodes. Each level
/// costs two stack frames, so 1,000 levels fit a 2 MiB thread stack in a
/// debug build with room to spare; no instance config nests past a handful.
pub(crate) const MAX_DEPTH: usize = 1000;

const TOO_DEEP: &str = "Nesting deeper than 1000 arrays and objects";

/// `sys.get_int_max_str_digits()`: the most digits `int(text)` converts, the sign not counted.
const MAX_INT_DIGITS: usize = 4300;

/// What [`lone_mark`] adds to a surrogate, which lands in the plane 16 private use area.
const LONE_BASE: u32 = 0x10_0000;

/// The character that stands for the lone surrogate `unit` in a strictly loaded text.
/// Real text may hold it too, so it means a surrogate only when one was seen.
pub(crate) fn lone_mark(unit: u32) -> char {
    char::from_u32(LONE_BASE + unit).unwrap_or('\u{fffd}')
}

/// The surrogate [`lone_mark`] made `c` from.
pub(crate) fn lone_unit(c: char) -> Option<u32> {
    u32::from(c)
        .checked_sub(LONE_BASE)
        .filter(|u| (0xd800..=0xdfff).contains(u))
}

/// A Python integer from JSON text.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum PyInt {
    /// Fits `i64`.
    Small(i64),
    /// Past `i64`: the decimal text (`-` included), compared by sign only.
    Big(String),
}

/// A decoded JSON value with Python's types.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum PyValue {
    Null,
    Bool(bool),
    Int(PyInt),
    Float(f64),
    Str(String),
    List(Vec<PyValue>),
    Dict(Vec<(String, PyValue)>),
}

/// `JSONDecodeError`: the bare message and its position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DecodeError {
    /// `err.msg`.
    pub(crate) msg: String,
    /// `err.lineno`.
    pub(crate) lineno: usize,
    /// `err.colno`.
    pub(crate) colno: usize,
    /// `err.pos`, a code-point index (#12028 P1d: `str(err)` prints it).
    pub(crate) pos: usize,
}

impl DecodeError {
    /// `str(err)`: `<msg>: line L column C (char P)`.
    pub(crate) fn py_str(&self) -> String {
        format!(
            "{}: line {} column {} (char {})",
            self.msg, self.lineno, self.colno, self.pos
        )
    }
}

enum Fail {
    /// `StopIteration(idx)`: "Expecting value" at the top.
    Stop(usize),
    /// `raise_errmsg(msg, pos)`.
    Msg(&'static str, usize),
    /// `int(text)`'s `ValueError` for this many digits ([`loads_strict`] only).
    Digits(usize),
}

/// The text to decode, and how [`loads`] and [`loads_strict`] differ.
struct Src {
    chars: Vec<char>,
    strict: bool,
    /// Whether [`string`] met a lone surrogate.
    lone: Cell<bool>,
}

impl Src {
    fn new(text: &str, strict: bool) -> Self {
        Self {
            chars: text.chars().collect(),
            strict,
            lone: Cell::new(false),
        }
    }
}

impl std::ops::Deref for Src {
    type Target = [char];

    fn deref(&self) -> &[char] {
        &self.chars
    }
}

fn ws(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r')
}

fn error(s: &[char], msg: &str, pos: usize) -> DecodeError {
    let before = &s[..pos.min(s.len())];
    let lineno = before.iter().filter(|c| **c == '\n').count() + 1;
    let colno = match before.iter().rposition(|c| *c == '\n') {
        Some(nl) => pos - nl,
        None => pos + 1,
    };
    DecodeError {
        msg: msg.to_owned(),
        lineno,
        colno,
        pos,
    }
}

/// `json.loads(text)` for a reader.
pub(crate) fn loads(text: &str) -> Result<PyValue, DecodeError> {
    let s = Src::new(text, false);
    decode(&s).map_err(|e| match e {
        Fail::Stop(i) => error(&s, "Expecting value", i),
        Fail::Msg(m, i) => error(&s, m, i),
        Fail::Digits(n) => error(&s, &too_many_digits(n), 0),
    })
}

/// Why: a write command must refuse what Python cannot store (#14221).
/// What: `json.loads(text)` with a lone surrogate as its [`lone_mark`], and
/// whether there was one; an integer past [`MAX_INT_DIGITS`] is an error. The
/// error is `str(e)`.
/// Test: `strict_marks_a_lone_surrogate_and_refuses_a_long_integer`.
pub(crate) fn loads_strict(text: &str) -> Result<(PyValue, bool), String> {
    let s = Src::new(text, true);
    match decode(&s) {
        Ok(v) => Ok((v, s.lone.get())),
        Err(Fail::Stop(i)) => Err(error(&s, "Expecting value", i).py_str()),
        Err(Fail::Msg(m, i)) => Err(error(&s, m, i).py_str()),
        Err(Fail::Digits(n)) => Err(too_many_digits(n)),
    }
}

fn too_many_digits(n: usize) -> String {
    format!(
        "Exceeds the limit ({MAX_INT_DIGITS} digits) for integer string conversion: value has {n} digits; use sys.set_int_max_str_digits() to increase the limit"
    )
}

/// The one value of the whole text.
fn decode(s: &Src) -> Result<PyValue, Fail> {
    if s.first() == Some(&'\u{feff}') {
        return Err(Fail::Msg(
            "Unexpected UTF-8 BOM (decode using utf-8-sig)",
            0,
        ));
    }
    let (value, end) = scan(s, skip_ws(s, 0), 0)?;
    let end = skip_ws(s, end);
    if end != s.len() {
        return Err(Fail::Msg("Extra data", end));
    }
    Ok(value)
}

fn word(s: &[char], i: usize, w: &str) -> bool {
    let w: Vec<char> = w.chars().collect();
    s.len() >= i + w.len() && s[i..i + w.len()] == w[..]
}

/// `scan_once_unicode`: the value at `i` and the index after it.
fn scan(s: &Src, i: usize, depth: usize) -> Result<(PyValue, usize), Fail> {
    let Some(&c) = s.get(i) else {
        return Err(Fail::Stop(i));
    };
    let constant: &[(&str, char)] = &[
        ("null", 'n'),
        ("true", 't'),
        ("false", 'f'),
        ("NaN", 'N'),
        ("Infinity", 'I'),
        ("-Infinity", '-'),
    ];
    match c {
        '"' => return string(s, i + 1).map(|(v, e)| (PyValue::Str(v), e)),
        // #12028: bounded recursion; the error names the opening bracket.
        '{' | '[' if depth >= MAX_DEPTH => return Err(Fail::Msg(TOO_DEEP, i)),
        '{' => return object(s, i + 1, depth + 1),
        '[' => return array(s, i + 1, depth + 1),
        _ => {}
    }
    for (w, first) in constant {
        if c == *first && word(s, i, w) {
            let v = match *w {
                "null" => PyValue::Null,
                "true" => PyValue::Bool(true),
                "false" => PyValue::Bool(false),
                "NaN" => PyValue::Float(f64::NAN),
                "Infinity" => PyValue::Float(f64::INFINITY),
                _ => PyValue::Float(f64::NEG_INFINITY),
            };
            return Ok((v, i + w.chars().count()));
        }
    }
    number(s, i)
}

/// `_match_number_unicode`.
fn number(s: &Src, start: usize) -> Result<(PyValue, usize), Fail> {
    let digit = |i: usize| s.get(i).is_some_and(char::is_ascii_digit);
    let mut i = start;
    if s[i] == '-' {
        i += 1;
        if i >= s.len() {
            return Err(Fail::Stop(start));
        }
    }
    match s[i] {
        '1'..='9' => {
            i += 1;
            while digit(i) {
                i += 1;
            }
        }
        '0' => i += 1,
        _ => return Err(Fail::Stop(start)),
    }
    let mut float = false;
    if s.get(i) == Some(&'.') && digit(i + 1) {
        float = true;
        i += 2;
        while digit(i) {
            i += 1;
        }
    }
    if i + 1 < s.len() && matches!(s[i], 'e' | 'E') {
        let e_start = i;
        i += 1;
        if i + 1 < s.len() && matches!(s[i], '-' | '+') {
            i += 1;
        }
        while digit(i) {
            i += 1;
        }
        if digit(i - 1) {
            float = true;
        } else {
            i = e_start;
        }
    }
    let digits = i - start - usize::from(s[start] == '-');
    if s.strict && !float && digits > MAX_INT_DIGITS {
        return Err(Fail::Digits(digits)); // #14221: `int()` refuses it
    }
    let text: String = s[start..i].iter().collect();
    let v = if float {
        PyValue::Float(text.parse().unwrap_or(f64::NAN))
    } else {
        PyValue::Int(match text.parse::<i64>() {
            Ok(n) => PyInt::Small(n),
            Err(_) => PyInt::Big(text),
        })
    };
    Ok((v, i))
}

fn hex4(s: &[char], at: usize) -> Option<u32> {
    s.get(at..at + 4)?
        .iter()
        .try_fold(0u32, |acc, c| Some(acc * 16 + c.to_digit(16)?))
}

/// `scanstring_unicode` (strict): the text and the index after the quote.
fn string(s: &Src, end: usize) -> Result<(String, usize), Fail> {
    let begin = end - 1;
    let unterminated = Fail::Msg("Unterminated string starting at", begin);
    let mut out = String::new();
    let mut end = end;
    loop {
        let mut next = end;
        while next < s.len() && s[next] != '"' && s[next] != '\\' {
            if u32::from(s[next]) <= 0x1f {
                return Err(Fail::Msg("Invalid control character at", next));
            }
            out.push(s[next]);
            next += 1;
        }
        if next == s.len() {
            return Err(unterminated);
        }
        if s[next] == '"' {
            return Ok((out, next + 1));
        }
        next += 1;
        let Some(&c) = s.get(next) else {
            return Err(unterminated);
        };
        if c != 'u' {
            end = next + 1;
            let ch = match c {
                '"' | '\\' | '/' => c,
                'b' => '\u{8}',
                'f' => '\u{c}',
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                _ => return Err(Fail::Msg("Invalid \\escape", end - 2)),
            };
            out.push(ch);
            continue;
        }
        next += 1;
        end = next + 4;
        if end >= s.len() {
            return Err(Fail::Msg("Invalid \\uXXXX escape", next - 1));
        }
        let bad = Fail::Msg("Invalid \\uXXXX escape", end - 5);
        let mut cp = hex4(s, next).ok_or(bad)?;
        if (0xd800..=0xdbff).contains(&cp)
            && end + 6 < s.len()
            && s[end] == '\\'
            && s[end + 1] == 'u'
        {
            let c2 = hex4(s, end + 2).ok_or(Fail::Msg("Invalid \\uXXXX escape", end + 1))?;
            if (0xdc00..=0xdfff).contains(&c2) {
                cp = 0x10000 + ((cp - 0xd800) << 10 | (c2 - 0xdc00));
                end += 6;
            }
        }
        out.push(match char::from_u32(cp) {
            Some(c) => c,
            None if s.strict => {
                s.lone.set(true); // #14221: the store refuses it
                lone_mark(cp)
            }
            None => '\u{fffd}',
        });
    }
}

fn skip_ws(s: &[char], mut i: usize) -> usize {
    while i < s.len() && ws(s[i]) {
        i += 1;
    }
    i
}

/// `_parse_object_unicode` from just after `{`.
fn object(s: &Src, i: usize, depth: usize) -> Result<(PyValue, usize), Fail> {
    let mut pairs: Vec<(String, PyValue)> = Vec::new();
    // #12028: key to its slot in `pairs`, so a repeated key is O(1).
    let mut slots: HashMap<String, usize> = HashMap::new();
    let mut i = skip_ws(s, i);
    if s.get(i) != Some(&'}') {
        loop {
            if s.get(i) != Some(&'"') {
                return Err(Fail::Msg(
                    "Expecting property name enclosed in double quotes",
                    i,
                ));
            }
            let (key, next) = string(s, i + 1)?;
            i = skip_ws(s, next);
            if s.get(i) != Some(&':') {
                return Err(Fail::Msg("Expecting ':' delimiter", i));
            }
            i = skip_ws(s, i + 1);
            let (val, next) = scan(s, i, depth)?;
            match slots.get(&key) {
                Some(&at) => pairs[at].1 = val,
                None => {
                    slots.insert(key.clone(), pairs.len());
                    pairs.push((key, val));
                }
            }
            i = skip_ws(s, next);
            if s.get(i) == Some(&'}') {
                break;
            }
            if s.get(i) != Some(&',') {
                return Err(Fail::Msg("Expecting ',' delimiter", i));
            }
            let comma = i;
            i = skip_ws(s, i + 1);
            if s.get(i) == Some(&'}') {
                return Err(Fail::Msg(
                    "Illegal trailing comma before end of object",
                    comma,
                ));
            }
        }
    }
    Ok((PyValue::Dict(pairs), i + 1))
}

/// `_parse_array_unicode` from just after `[`.
fn array(s: &Src, i: usize, depth: usize) -> Result<(PyValue, usize), Fail> {
    let mut items = Vec::new();
    let mut i = skip_ws(s, i);
    if s.get(i) != Some(&']') {
        loop {
            let (val, next) = scan(s, i, depth)?;
            items.push(val);
            i = skip_ws(s, next);
            if s.get(i) == Some(&']') {
                break;
            }
            if s.get(i) != Some(&',') {
                return Err(Fail::Msg("Expecting ',' delimiter", i));
            }
            let comma = i;
            i = skip_ws(s, i + 1);
            if s.get(i) == Some(&']') {
                return Err(Fail::Msg(
                    "Illegal trailing comma before end of array",
                    comma,
                ));
            }
        }
    }
    Ok((PyValue::List(items), i + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn err(text: &str) -> (String, usize, usize) {
        let e = loads(text).expect_err("an error");
        (e.msg, e.lineno, e.colno)
    }

    // Expected values from CPython 3.14.8 `json.loads`.
    #[test]
    fn loads_matches_python_errors() {
        assert_eq!(err(""), ("Expecting value".into(), 1, 1));
        assert_eq!(
            err("{\"a\": 1,}"),
            ("Illegal trailing comma before end of object".into(), 1, 8)
        );
        assert_eq!(err("{\"a\" 1}"), ("Expecting ':' delimiter".into(), 1, 6));
        assert_eq!(
            err("{\n  'a': 1}"),
            (
                "Expecting property name enclosed in double quotes".into(),
                2,
                3
            )
        );
        assert_eq!(err("[1 2]"), ("Expecting ',' delimiter".into(), 1, 4));
        assert_eq!(err("{} x"), ("Extra data".into(), 1, 4));
        assert_eq!(
            err("\"ab"),
            ("Unterminated string starting at".into(), 1, 1)
        );
        assert_eq!(err("\"a\\qb\""), ("Invalid \\escape".into(), 1, 3));
        assert_eq!(
            err("\"a\tb\""),
            ("Invalid control character at".into(), 1, 3)
        );
        assert_eq!(err("[-]"), ("Expecting value".into(), 1, 2));
        let Ok(PyValue::Dict(pairs)) = loads("{\"a\": 1, \"b\": NaN, \"a\": 2.5e0}") else {
            panic!("a dict");
        };
        assert_eq!(pairs[0], ("a".into(), PyValue::Float(2.5)));
        assert!(matches!(pairs[1].1, PyValue::Float(f) if f.is_nan()));
        assert_eq!(pairs.len(), 2);
    }

    #[test]
    fn readers_keep_a_lone_surrogate_and_a_long_integer() {
        assert_eq!(
            loads("{\"\\udc00\": \"ok \\ud83d\"}"),
            Ok(PyValue::Dict(vec![(
                "\u{fffd}".into(),
                PyValue::Str("ok \u{fffd}".into())
            )]))
        );
        let long = "9".repeat(5000);
        assert_eq!(loads(&long), Ok(PyValue::Int(PyInt::Big(long.clone()))));
    }

    #[test]
    fn strict_marks_a_lone_surrogate_and_refuses_a_long_integer() {
        let (v, lone) = loads_strict("[\"\\ud83d\", \"\\ud83d\\ude00\"]").expect("json");
        let PyValue::List(items) = v else {
            panic!("a list");
        };
        assert!(lone);
        assert!(matches!(&items[0], PyValue::Str(t)
            if t.chars().map(lone_unit).eq([Some(0xd83d)])));
        assert_eq!(items[1], PyValue::Str("\u{1f600}".into()));
        for text in ["\"\\ud83d\\ude00\"", "\"\\ufffd\"", "\"\u{10d83d}\""] {
            assert_eq!(loads_strict(text), Ok((loads(text).expect("json"), false)));
        }
        let ok = "9".repeat(4300);
        for text in [
            ok.clone(),
            format!("-{ok}"),
            format!("{ok}9.5"),
            format!("{ok}9e0"),
            format!("1e{ok}9"),
        ] {
            assert_eq!(
                loads_strict(&text),
                Ok((loads(&text).expect("json"), false))
            );
        }
        for text in [format!("{ok}9"), format!("-{ok}9"), format!("[{ok}9")] {
            assert_eq!(
                loads_strict(&text),
                Err("Exceeds the limit (4300 digits) for integer string conversion: value has 4301 digits; use sys.set_int_max_str_digits() to increase the limit".to_owned())
            );
        }
    }
}
