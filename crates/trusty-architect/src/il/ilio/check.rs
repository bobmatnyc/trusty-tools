//! `ilio check`: validate an IL block against the ledger.
//!
//! Why: the block is the model's only write path, so every field is checked
//! before anything is written: grammar, required fields, order, line length,
//! secrets, `pct`, reminders, and every id against the ledger (stale, re-issued,
//! look-alike). The reject text `IL-REJECT <CODE> <field>: <expected>` is what the
//! model reads and retries on, so it must match `ilio.py` exactly.
//! What: [`grammar`] returns every grammar reject line (#13005), [`check`] the
//! first one. The codes: NO-BLOCK, MISSING, ORDER, FIELD, LONG, SECRET, PCT,
//! REMIND, BADID, STALE-ID, RREF. [`parse_remind`] is the `REMIND` regex.
//! Test: `golden_steps_match_python_byte_for_byte` (every reject code), `check_matches_python_on_more_blocks`,
//! `ilio_check_warns_on_a_long_line_and_refuses_over_400`, `a_repeated_field_is_labelled`.

use super::idre::{id_full, ids_in, lookalike_full, rrefs_in};
use super::secret::looks_secret;
use super::{FIELDS, Lib, REQUIRED, ledger_ids, parse_block, relay_text, task_id};
use crate::il::json::Json;
use crate::il::remind::{note, parse_at, parse_every};
use crate::pystr::{is_space, parse_digits, py_repr};

// #12502: a generic line is refused over LINE_HARD_MAX (400); 241-400 only warns (`warn.rs`).
use super::warn::LINE_HARD_MAX;
const NEW_LINE_MAX: usize = 1200;

/// The groups of `REMIND`: `<task> at=<ts> [every=14d] "note"`.
pub struct RemindLine {
    /// The task token.
    pub task: String,
    /// The `at=` value.
    pub at: String,
    /// The `every=` value.
    pub every: Option<String>,
    /// The quoted note.
    pub note: String,
}

/// `REMIND.match(v)`.
pub fn parse_remind(v: &str) -> Option<RemindLine> {
    let t: Vec<char> = v.chars().collect();
    let mut i = 0;
    let word = |i: &mut usize| {
        let n = t[*i..].iter().take_while(|c| !is_space(**c)).count();
        let w: String = t[*i..*i + n].iter().collect();
        *i += n;
        (n > 0).then_some(w)
    };
    let ws1 = |i: &mut usize| {
        let n = t[*i..].iter().take_while(|c| is_space(**c)).count();
        *i += n;
        n > 0
    };
    let task = word(&mut i)?;
    if !ws1(&mut i) || !t[i..].starts_with(&['a', 't', '=']) {
        return None;
    }
    i += 3;
    let at = word(&mut i)?;
    if !ws1(&mut i) {
        return None;
    }
    let mut every = None;
    if t[i..].starts_with(&['e', 'v', 'e', 'r', 'y', '=']) {
        i += 6;
        every = Some(word(&mut i)?);
        if !ws1(&mut i) {
            return None;
        }
    }
    if t.get(i) != Some(&'"') || t.last() != Some(&'"') || t.len() < i + 3 {
        return None;
    }
    let body: Vec<char> = t[i + 1..t.len() - 1].to_vec();
    if body.contains(&'"') {
        return None;
    }
    Some(RemindLine {
        task,
        at,
        every,
        note: body.into_iter().collect(),
    })
}

/// `remind_problem`: `None` when a `remind:` value is valid, else the expected form or the reason.
pub(super) fn remind_problem(v: &str, st: &Json) -> Option<String> {
    let Some(m) = parse_remind(v) else {
        // #12294: the form reject names the at= shapes and the loose form (2b2096bf06).
        return Some(
            "form <task> at=<ts> [every=14d] \"note\"; at is YYYY-MM-DD or YYYY-MM-DDTHH:MMZ; example: \
             remind: ar-T12 at=2026-12-10 \"check the build\"; or just `remind: 2026-12-10 check the build` for the block task"
                .to_owned(),
        );
    };
    if task_id(st, &m.task).is_none() {
        return Some(format!("{} is not a live task in the ledger", m.task));
    }
    parse_at(&m.at)
        .and_then(|_| parse_every(m.every.as_deref().unwrap_or("")))
        .and_then(|_| note(&m.note))
        .err()
}

fn reject(code: &str, field: &str, expected: &str) -> String {
    format!("IL-REJECT {code} {field}: {expected}")
}

fn split_ids(v: &str) -> Vec<&str> {
    v.split([' ', ',']).collect()
}

fn pct_ok(v: &str) -> bool {
    let chars: Vec<char> = v.chars().collect();
    !chars.is_empty() && parse_digits(&chars).is_some_and(|n| n <= 100)
}

/// The rejects for the ids of a `task`, `open` or `close` value: every look-alike token, then every stale id.
fn check_ids(lab: &str, v: &str, ids: &super::LedgerIds, out: &mut Vec<String>) {
    for tok in split_ids(v) {
        if !tok.is_empty() && lookalike_full(tok) && id_full(tok).is_none() {
            out.push(reject(
                "BADID",
                lab,
                &format!("{tok} is not base 34 (no o, no l; did you mean 0 or 1)"),
            ));
        }
    }
    let chars: Vec<char> = v.chars().collect();
    for m in ids_in(&chars) {
        if m.pre == 'R' {
            continue;
        }
        let shown: String = chars[m.start..m.end].iter().collect();
        let full = m.code.as_ref().map(|c| format!("{c}-{}{}", m.pre, m.n));
        let suffix = format!("-{}{}", m.pre, m.n);
        let hit = full
            .as_ref()
            .and_then(|f| ids.iter().find(|(id, ..)| id == f))
            .or_else(|| ids.iter().find(|(id, ..)| id.ends_with(&suffix)));
        let Some(hit) = hit else {
            out.push(reject(
                "STALE-ID",
                lab,
                &format!("{shown} is not in the ledger"),
            ));
            continue;
        };
        if let (Some(stamp), Some(holder)) = (&m.stamp, &hit.3)
            && stamp != holder
        {
            out.push(reject(
                "STALE-ID",
                lab,
                &format!("{shown} was re-issued; holder created @{holder}"),
            ));
        }
    }
}

/// `_check_row`: every grammar reject for one block line `k: v`, labelled `lab`.
fn check_row(
    k: &str,
    v: &str,
    lab: &str,
    st: &Json,
    ids: &super::LedgerIds,
    lib: &Lib,
) -> Vec<String> {
    if !FIELDS.contains(&k) {
        return vec![reject(
            "FIELD",
            lab,
            &format!("unknown field; allowed {}", FIELDS.join(",")),
        )];
    }
    let mut out = Vec::new();
    let cap = if k == "new" {
        NEW_LINE_MAX
    } else {
        LINE_HARD_MAX
    };
    let n = format!("{k}: {v}").chars().count();
    if n > cap {
        // #12502: the reject names the length, as `ilio.py` does at 57cb71a473.
        out.push(reject("LONG", lab, &format!("{n} > {cap}")));
    }
    if looks_secret(v) {
        out.push(reject(
            "SECRET",
            lab,
            "a secret-shaped value; record its location only",
        ));
    }
    if k == "pct" && !pct_ok(v) {
        // #12294: the reject names the bad value, `{v[:20]!r}` (2b2096bf06).
        let head: String = v.chars().take(20).collect();
        out.push(reject(
            "PCT",
            lab,
            &format!("an integer 0-100, got {}", py_repr(&head)),
        ));
    }
    if k == "remind" {
        // #12294: the REMIND line is no longer cut at 200 characters (2b2096bf06).
        out.extend(remind_problem(v, st).map(|bad| reject("REMIND", lab, &bad)));
        return out;
    }
    if k == "goal"
        || (matches!(k, "task" | "open" | "close" | "done" | "next") && v.starts_with("free:"))
    {
        return out;
    }
    // #12502 (baseline 57cb71a473): `task: <id> <free title>`: only the first word is an id.
    let scan = if k == "task" {
        v.split(is_space).find(|w| !w.is_empty()).unwrap_or("")
    } else {
        v
    };
    if matches!(k, "task" | "open" | "close") {
        check_ids(lab, scan, ids, &mut out);
    }
    if k == "done" {
        for r in rrefs_in(v) {
            if relay_text(&r, &[], lib).is_none() {
                out.push(reject("RREF", lab, &format!("{r} is not in the R library")));
            }
        }
    }
    out
}

/// Why: the model fixes every line of a refused block in one retry, so `ilio.py`
/// `check_all` reports each grammar reject, not only the first (#13005).
/// What: the grammar pass of `check_all`: NO-BLOCK alone; else each MISSING field,
/// one ORDER line, then every reject of every line (`_check_row`), a repeated field
/// labelled `<field>[<i>]` (#13005). The planning problems are added by
/// [`super::dry::check_all`].
/// Test: `check_prints_every_grammar_reject_and_the_planning_lines`, `a_repeated_field_is_labelled`,
/// `golden_steps_match_python_byte_for_byte`.
pub fn grammar(text: &str, st: &Json, lib: &Lib) -> Vec<String> {
    let Some(rows) = parse_block(text) else {
        return vec![reject(
            "NO-BLOCK",
            "il",
            "end the turn with one ```il fenced block",
        )];
    };
    let names: Vec<&str> = rows.iter().map(|(k, _)| k.as_str()).collect();
    let mut out: Vec<String> = REQUIRED
        .iter()
        .filter(|want| !names.contains(want))
        .map(|want| {
            reject(
                "MISSING",
                want,
                &format!("required fields {}", REQUIRED.join(",")),
            )
        })
        .collect();
    let order: Vec<usize> = names
        .iter()
        .filter_map(|k| FIELDS.iter().position(|f| f == k))
        .collect();
    if order.windows(2).any(|w| w[0] > w[1]) {
        out.push(reject(
            "ORDER",
            names[0],
            &format!("fields in the order {}...", FIELDS[..10].join(",")),
        ));
    }
    let ids = ledger_ids(st);
    let mut seen: Vec<(&str, usize)> = Vec::new();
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
        // #13005: a field that repeats names its line, `pct[2]`.
        let lab = if names.iter().filter(|n| **n == k).count() > 1 {
            format!("{k}[{i}]")
        } else {
            k.to_owned()
        };
        out.extend(check_row(k, v, &lab, st, &ids, lib));
    }
    out
}

/// The first grammar reject ([`grammar`]), or `None`; `il_agent` checks a handback with it.
/// `ilio.py` `check` is the first line of `check_all`, which adds the planning problems:
/// [`super::dry::check_all`].
pub fn check(text: &str, st: &Json, lib: &Lib) -> Option<String> {
    grammar(text, st, lib).into_iter().next()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remind_line_grammar() {
        let m = parse_remind(r#"pm-T0f at=2026-11-20 every=14d "ping Bob""#).unwrap();
        assert_eq!(
            (
                m.task.as_str(),
                m.at.as_str(),
                m.every.as_deref(),
                m.note.as_str()
            ),
            ("pm-T0f", "2026-11-20", Some("14d"), "ping Bob")
        );
        assert!(parse_remind(r#"pm-T0f at=2026-11-20 "n""#).is_some());
        for bad in [
            r#"pm-T0f at=x"#,
            r#"pm-T0f at=x """#,
            r#"pm-T0f at=x "a"b""#,
            r#"pm-T0f x=1 "n""#,
            "",
        ] {
            assert!(parse_remind(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn pct_accepts_zero_to_hundred() {
        for ok in ["0", "7", "100"] {
            assert!(pct_ok(ok), "{ok}");
        }
        for no in ["", "101", "-1", "5%", "x"] {
            assert!(!pct_ok(no), "{no}");
        }
    }
}
