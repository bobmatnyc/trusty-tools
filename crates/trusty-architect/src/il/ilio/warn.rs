//! #12502: `IL-WARN LONG` lines and their `warn` metrics rows.
//!
//! Why: an IL line of 241-400 characters is accepted with a warning and
//! refused only above 400 (Architect `ilio.py` at `57cb71a473`), so long lines
//! per day can be counted without failing the turn.
//! What: [`warn_all`] (ilio `warn_all`), [`warn_row`] (one `log_warnings` row)
//! and [`log_warnings`] (the row appended to `metrics.jsonl`); #13005 adds
//! [`log_rejects`], the `reject` rows of `check` and `apply`. #12294: one row
//! per block, keyed by [`block_key`], as `ilio.py` at `d6e298de5f` writes it.
//! Test: `ilio_stop_matches_python_goldens` (`long-*` cases),
//! `ilio_check_warns_on_a_long_line_and_refuses_over_400`, `rejects_are_logged_to_metrics`.

use std::io::Write as _;
use std::path::Path;

use super::{FIELDS, parse_block};
use crate::il::time::fmt_sec;
use crate::pyjson_load::{PyInt, PyValue};
use crate::pyval::dumps;

/// ilio `LINE_MAX`: a `field: value` line over this is accepted with an `IL-WARN LONG` line.
pub const LINE_MAX: usize = 240;
/// ilio `LINE_HARD_MAX`: a line over this (`new:` aside) is refused.
pub const LINE_HARD_MAX: usize = 400;

/// Why: the warning names the field the way the reject lines do.
/// What: ilio `warn_all`: one `IL-WARN LONG <field>: <n> > 240` line per
/// block line of 241..=400 characters, `new:` and unknown fields aside; a
/// field that repeats is labelled `<field>[<i>]`. Empty with no block.
/// Test: `ilio_stop_matches_python_goldens` (`long-two-warns`).
pub fn warn_all(text: &str) -> Vec<String> {
    let rows = parse_block(text).unwrap_or_default();
    let mut seen: Vec<(&str, usize)> = Vec::new();
    let mut out = Vec::new();
    for (k, v) in &rows {
        let k = k.as_str();
        let i = match seen.iter_mut().find(|(f, _)| *f == k) {
            Some((_, n)) => {
                *n += 1;
                *n
            }
            None => {
                seen.push((k, 1));
                1
            }
        };
        let n = k.chars().count() + 2 + v.chars().count();
        if FIELDS.contains(&k) && k != "new" && LINE_MAX < n && n <= LINE_HARD_MAX {
            let repeats = rows.iter().filter(|(f, _)| f == k).count() > 1;
            let lab = if repeats {
                format!("{k}[{i}]")
            } else {
                k.to_owned()
            };
            out.push(format!("IL-WARN LONG {lab}: {n} > {LINE_MAX}"));
        }
    }
    out
}

/// ilio `WARN_SEEN_TAIL`: bytes of `metrics.jsonl` read back to find a block another verb warned.
pub const WARN_SEEN_TAIL: u64 = 262_144;

/// Why: check, apply and the stop hook see the same block; its key ties their warnings (#12294).
/// What: ilio `_block_key(rows)`: the first 16 hex digits of the SHA-256 of
/// `json.dumps(rows, ensure_ascii=False)`, `rows` the parsed block (`null` for none).
/// Test: `ilio_stop_matches_python_goldens` (`long-*` cases).
pub fn block_key(text: &str) -> String {
    let rows = parse_block(text).map_or(PyValue::Null, |rows| {
        PyValue::List(
            rows.into_iter()
                .map(|(k, v)| PyValue::List(vec![PyValue::Str(k), PyValue::Str(v)]))
                .collect(),
        )
    });
    let mut key = crate::sha256::sha256_hex(dumps(&rows, None, false).as_bytes());
    key.truncate(16);
    key
}

/// ilio `_warned(path, key)`: the last [`WARN_SEEN_TAIL`] bytes of `path` hold
/// `"block": "<key>"`; a file that cannot be read is false.
fn warned(path: &Path, key: &str) -> bool {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let tail = std::fs::File::open(path).and_then(|mut f| {
        let len = f.metadata()?.len();
        f.seek(SeekFrom::Start(len.saturating_sub(WARN_SEEN_TAIL)))?;
        let mut buf = Vec::new();
        f.read_to_end(&mut buf)?;
        Ok(buf)
    });
    tail.is_ok_and(|b| String::from_utf8_lossy(&b).contains(&format!("\"block\": \"{key}\"")))
}

/// One ilio `log_warnings` row for the warning `lines` of block `text`, keyed `key`, as JSON.
// #12294: one row per block (Architect d6e298de5f): `field` is the first long line, `lines` all of them.
pub fn warn_row(
    verb: &str,
    session: &str,
    lines: &[String],
    text: &str,
    key: &str,
    now: f64,
) -> String {
    let part = |ln: &str, i: usize| ln.splitn(4, ' ').nth(i).unwrap_or("").to_owned();
    let labels: Vec<String> = lines
        .iter()
        .map(|ln| part(ln, 2).trim_end_matches(':').to_owned())
        .collect();
    let first = |v: &[String]| v.first().cloned().unwrap_or_default();
    let n = |v: usize| PyValue::Int(PyInt::Small(i64::try_from(v).unwrap_or(i64::MAX)));
    let fields = parse_block(text).map_or(0, |r| r.len());
    let row = PyValue::Dict(vec![
        ("ts".into(), PyValue::Str(fmt_sec(now as i64))),
        ("event".into(), PyValue::Str("warn".into())),
        ("verb".into(), PyValue::Str(verb.into())),
        ("session".into(), PyValue::Str(session.into())),
        ("valid".into(), PyValue::Bool(true)),
        ("code".into(), PyValue::Str(part(&first(lines), 1))),
        ("field".into(), PyValue::Str(first(&labels))),
        (
            "lines".into(),
            PyValue::List(labels.into_iter().map(PyValue::Str).collect()),
        ),
        ("block".into(), PyValue::Str(key.into())),
        ("chars".into(), n(text.chars().count())),
        ("fields".into(), n(fields)),
    ]);
    dumps(&row, None, true)
}

/// Why: long lines per day are counted from the metrics file, once per block (#12294).
/// What: ilio `log_warnings` at Architect `d6e298de5f`: for any `lines`, one
/// [`warn_row`] appended to `<dir>/metrics.jsonl` (creating `dir`), unless the
/// file's tail already holds a row for the same [`block_key`] (another verb
/// warned it); nothing is written for no lines.
/// Test: `ilio_stop_matches_python_goldens` (`long-warned-before`, `long-warned-other-block`),
/// `ilio_check_warns_on_a_long_line_and_refuses_over_400`.
///
/// # Errors
/// The directory or file cannot be created or written.
pub fn log_warnings(
    dir: &Path,
    verb: &str,
    session: &str,
    lines: &[String],
    text: &str,
    now: f64,
) -> std::io::Result<()> {
    if lines.is_empty() {
        return Ok(());
    }
    let key = block_key(text);
    let path = dir.join("metrics.jsonl");
    // #12294: a block already warned by check, apply or the stop hook logs nothing more.
    if warned(&path, &key) {
        return Ok(());
    }
    std::fs::create_dir_all(dir)?;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)?;
    writeln!(f, "{}", warn_row(verb, session, lines, text, &key, now))
}

/// One ilio `log_rejects` row for reject `line` of block `text`, as JSON (#13005).
fn reject_row(verb: &str, session: &str, line: &str, text: &str, now: f64) -> String {
    let parts: Vec<&str> = line.splitn(4, ' ').collect();
    let (code, field) = if parts.len() > 2 {
        (parts[1], parts[2].trim_end_matches(':'))
    } else {
        ("", "")
    };
    let n = |v: usize| PyValue::Int(PyInt::Small(i64::try_from(v).unwrap_or(i64::MAX)));
    let fields = parse_block(text).map_or(0, |r| r.len());
    let row = PyValue::Dict(vec![
        ("ts".into(), PyValue::Str(fmt_sec(now as i64))),
        ("event".into(), PyValue::Str("reject".into())),
        ("verb".into(), PyValue::Str(verb.into())),
        ("session".into(), PyValue::Str(session.into())),
        ("valid".into(), PyValue::Bool(false)),
        ("reject".into(), PyValue::Str(code.into())),
        ("code".into(), PyValue::Str(code.into())),
        ("field".into(), PyValue::Str(field.into())),
        ("chars".into(), n(text.chars().count())),
        ("fields".into(), n(fields)),
    ]);
    dumps(&row, None, true)
}

/// Why: rejects per day are counted from the metrics file (#13005).
/// What: ilio `log_rejects`: creates `dir`, opens `<dir>/metrics.jsonl` for
/// append (even for no lines, as the script does) and writes one
/// [`reject_row`] per `IL-REJECT` line.
/// Test: `rejects_are_logged_to_metrics`.
///
/// # Errors
/// The directory or file cannot be created or written.
pub fn log_rejects(
    dir: &Path,
    verb: &str,
    session: &str,
    lines: &[String],
    text: &str,
    now: f64,
) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("metrics.jsonl"))?;
    for ln in lines {
        writeln!(f, "{}", reject_row(verb, session, ln, text, now))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(next_len: usize) -> String {
        format!(
            "```il\ntask: aq-T01\ndone: x\npct: 1\nnext: {}\n```",
            "n".repeat(next_len - 6)
        )
    }

    #[test]
    fn warns_only_between_241_and_400() {
        assert!(warn_all(&block(240)).is_empty());
        assert_eq!(warn_all(&block(241)), ["IL-WARN LONG next: 241 > 240"]);
        assert_eq!(warn_all(&block(400)), ["IL-WARN LONG next: 400 > 240"]);
        assert!(warn_all(&block(401)).is_empty());
        assert!(warn_all("no block").is_empty());
    }
}
