//! #12502: `IL-WARN LONG` lines and their `warn` metrics rows.
//!
//! Why: an IL line of 241-400 characters is accepted with a warning and
//! refused only above 400 (Architect `ilio.py` at `57cb71a473`), so long lines
//! per day can be counted without failing the turn.
//! What: [`warn_all`] (ilio `warn_all`), [`warn_row`] (one `log_warnings` row)
//! and [`log_warnings`] (the rows appended to `metrics.jsonl`); #13005 adds
//! [`log_rejects`], the `reject` rows of `check` and `apply`.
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

/// One ilio `log_warnings` row for warning `line` of block `text`, as JSON.
pub fn warn_row(verb: &str, session: &str, line: &str, text: &str, now: f64) -> String {
    let parts: Vec<&str> = line.splitn(4, ' ').collect();
    let part = |i: usize| parts.get(i).copied().unwrap_or("");
    let n = |v: usize| PyValue::Int(PyInt::Small(i64::try_from(v).unwrap_or(i64::MAX)));
    let fields = parse_block(text).map_or(0, |r| r.len());
    let row = PyValue::Dict(vec![
        ("ts".into(), PyValue::Str(fmt_sec(now as i64))),
        ("event".into(), PyValue::Str("warn".into())),
        ("verb".into(), PyValue::Str(verb.into())),
        ("session".into(), PyValue::Str(session.into())),
        ("valid".into(), PyValue::Bool(true)),
        ("code".into(), PyValue::Str(part(1).into())),
        (
            "field".into(),
            PyValue::Str(part(2).trim_end_matches(':').into()),
        ),
        ("chars".into(), n(text.chars().count())),
        ("fields".into(), n(fields)),
    ]);
    dumps(&row, None, true)
}

/// Why: a `warn` row per long line, so long lines per day can be counted.
/// What: appends one [`warn_row`] per line to `<dir>/metrics.jsonl`,
/// creating `dir`; nothing is written for no lines.
/// Test: `ilio_stop_matches_python_goldens`,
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
    std::fs::create_dir_all(dir)?;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("metrics.jsonl"))?;
    for ln in lines {
        writeln!(f, "{}", warn_row(verb, session, ln, text, now))?;
    }
    Ok(())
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
