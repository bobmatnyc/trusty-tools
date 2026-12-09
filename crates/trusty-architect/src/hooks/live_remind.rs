//! `il_remind.py`'s owner ack and footer line, for the hook's live sources
//! (#12291 W3c-5).
//!
//! Why: an owner `ack <task>#<n>` turn clears a fired reminder, and every
//! reminder still unacked is listed until it is; the hook must say the same
//! lines as the script.
//! What: [`parse_ack`] is `parse_ack`; [`ack`] is `ack` without its ledger
//! write: it returns the acked rows and the problems. The caller writes the
//! `remind_done` ops ([`done_ops`]) when it writes live (#12599 PR 5), and
//! drops the acked rows from this call's listing either way. [`unacked`] and [`footer_line`] are
//! `unacked` (the [`crate::il::remind::listing`] port) and `footer_line`.
//! Test: `live_sources_match_python_goldens` (`ack-*`), `parse_ack_matches_the_script`,
//! `parse_ack_refusal_text_is_pinned`.

use crate::il::json::Json;
use crate::pyjson_load::PyValue;
use crate::pystr::{is_space, lstrip, py_repr, strip};

/// `FOOTER_MAX`.
const FOOTER_MAX: usize = 5;
/// `FOOTER_NOTE` at the 703709e56f baseline.
const FOOTER_NOTE: usize = 60;
/// `FOOTER_NOTE` from 57cb71a473 on (46b4c60a96), cut by `msg_limits.short`.
const FOOTER_NOTE_SHORT: usize = 120;

/// What an owner turn asks to ack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Ack {
    /// `ack all`.
    All,
    /// `(task id, n)` pairs, as typed.
    Ids(Vec<(String, i64)>),
}

/// `ID_N`: `^([a-z]{2,6}-T[0-9a-z]{2,4})#(\d{1,3})$`, case-insensitive.
fn id_n(w: &str) -> Option<(String, i64)> {
    let (tid, n) = w.split_once('#')?;
    let (code, rest) = tid.split_once('-')?;
    let tail = rest.strip_prefix(['T', 't'])?;
    let ok = (2..=6).contains(&code.len())
        && code.chars().all(|c| c.is_ascii_alphabetic())
        && (2..=4).contains(&tail.len())
        && tail.chars().all(|c| c.is_ascii_alphanumeric())
        && (1..=3).contains(&n.len())
        && n.chars().all(|c| c.is_ascii_digit());
    ok.then(|| (tid.to_owned(), n.parse().unwrap_or(0)))
}

/// Why: the owner's chat ack, as the script reads it.
/// What: `parse_ack(text)`: `None` when the text is not `ack <words>`;
/// [`Ack::All`] for `ack all`; else every word (split on whitespace and
/// commas) must be `<task>#<n>`.
/// Test: `parse_ack_matches_the_script`, `parse_ack_refusal_text_is_pinned`.
///
/// # Errors
/// The `RemindError` text for a word that is not an id.
pub(crate) fn parse_ack(text: &str) -> Result<Option<Ack>, String> {
    // `^\s*ack\s+(.+?)\s*$` (re.I): `.` never crosses a newline.
    let t = lstrip(text);
    let Some(head) = t.get(..3).filter(|h| h.eq_ignore_ascii_case("ack")) else {
        return Ok(None);
    };
    let rest = &t[head.len()..];
    if !rest.starts_with(is_space) {
        return Ok(None);
    }
    let body = strip(rest);
    if body.is_empty() || body.contains('\n') {
        return Ok(None);
    }
    let words: Vec<&str> = body
        .split(|c: char| is_space(c) || c == ',')
        .filter(|w| !w.is_empty())
        .collect();
    if let [w] = words.as_slice()
        && w.eq_ignore_ascii_case("all")
    {
        return Ok(Some(Ack::All));
    }
    let mut out = Vec::new();
    for w in words {
        let Some(pair) = id_n(w) else {
            return Err(format!(
                "ack {}: expected <task>#<n> (e.g. aq-T84#2) or `all`",
                py_repr(w)
            ));
        };
        out.push(pair);
    }
    Ok(Some(Ack::Ids(out)))
}

/// `key(x)`: `<task>#<n>`.
pub(crate) fn key(row: &Json) -> String {
    let n = row.get("n").map_or_else(|| "None".to_owned(), Json::py_str);
    format!("{}#{n}", row.s("task"))
}

/// `unacked(st, now)`: fired reminders and pending ones past due, oldest first.
pub(crate) fn unacked(st: &Json, now: f64) -> Vec<Json> {
    crate::il::remind::listing(st, now.floor() as i64, true, false)
}

/// Why: an owner ack turn, applied as the script applies it, minus the write.
/// What: `ack(project, text, now)`: not an ack is `([], [])`; a bad word is
/// `([], [<RemindError>])`; else the unacked rows matched (task id
/// case-insensitive), with a problem per id that matches none (`ack all` on
/// nothing is one problem). [`key`] of a row is what the script returns.
/// Test: the `ack-one`, `ack-unknown` and `ack-all` golden cases.
///
/// # Errors
/// The ledger load's (`DatgError`), only when the text is an ack.
pub(crate) fn ack<E>(
    text: &str,
    load: impl FnOnce() -> Result<Json, E>,
    now: f64,
) -> Result<(Vec<Json>, Vec<String>), E> {
    let want = match parse_ack(text) {
        Err(e) => return Ok((Vec::new(), vec![e])),
        Ok(None) => return Ok((Vec::new(), Vec::new())),
        Ok(Some(w)) => w,
    };
    let rows = unacked(&load()?, now);
    let (hit, problems): (Vec<&Json>, Vec<String>) = match want {
        Ack::All if rows.is_empty() => (
            Vec::new(),
            vec!["ack all: no reminder is waiting for an ack".to_owned()],
        ),
        Ack::All => (rows.iter().collect(), Vec::new()),
        Ack::Ids(ids) => {
            let (mut hit, mut problems) = (Vec::new(), Vec::new());
            for (tid, n) in ids {
                let found = rows.iter().find(|x| {
                    x.s("task").to_lowercase() == tid.to_lowercase() && x.i("n") == Some(n)
                });
                match found {
                    Some(x) => hit.push(x),
                    None => problems.push(format!("ack {tid}#{n}: no such unacked reminder")),
                }
            }
            (hit, problems)
        }
    };
    Ok((hit.into_iter().cloned().collect(), problems))
}

/// Why: the script's write for an ack: one `datg` commit of every hit.
/// What: `[{"op": "remind_done", "id": <task>, "n": <n>, "now": _iso(now)}]`,
/// `_iso` being `%Y-%m-%dT%H:%MZ`.
/// Test: `an_owner_ack_writes_remind_done_to_the_live_ledger` (tests/hooks_live_writes.rs).
pub(crate) fn done_ops(rows: &[Json], now: f64) -> Vec<Json> {
    let at = crate::il::time::fmt_min(now.floor() as i64);
    rows.iter()
        .map(|x| {
            crate::il::json::obj([
                ("op", "remind_done".into()),
                ("id", x.s("task").into()),
                ("n", x.get("n").cloned().unwrap_or(Json::Null)),
                ("now", at.as_str().into()),
            ])
        })
        .collect()
}

/// `footer_line(rows)`: at most five `<task>#<n> <note[:60]>` joined by ` · `,
/// then `+N more`; `None` for no rows.
pub(crate) fn footer_line(rows: &[Json]) -> Option<String> {
    footer_with(rows, |n| n.chars().take(FOOTER_NOTE).collect())
}

/// Why: the Architect's `il_remind.py` from 57cb71a473 on (46b4c60a96, the
/// datg port's baseline) fits each note with `msg_limits.short` at 120;
/// the pending hook keeps its recorded 703709e56f baseline (#12599).
/// What: [`footer_line`] with each note folded and cut at a word to
/// [`FOOTER_NOTE_SHORT`] characters, ending `…` when cut.
/// Test: `datg_start_matches_python_goldens` (`reminders-*` cases).
pub(crate) fn footer_line_short(rows: &[Json]) -> Option<String> {
    footer_with(rows, |n| {
        crate::hooks::pending_dedupe::short(&PyValue::Str(n.to_owned()), FOOTER_NOTE_SHORT)
    })
}

fn footer_with(rows: &[Json], note: impl Fn(&str) -> String) -> Option<String> {
    if rows.is_empty() {
        return None;
    }
    let mut parts: Vec<String> = rows
        .iter()
        .take(FOOTER_MAX)
        .map(|x| format!("{} {}", key(x), note(x.s("note"))))
        .collect();
    if rows.len() > FOOTER_MAX {
        parts.push(format!("+{} more", rows.len() - FOOTER_MAX));
    }
    Some(format!("Reminders (ack): {}", parts.join(" · ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_ack_matches_the_script() {
        let ids = |v: &[(&str, i64)]| {
            Ok(Some(Ack::Ids(
                v.iter().map(|(t, n)| ((*t).to_owned(), *n)).collect(),
            )))
        };
        assert_eq!(parse_ack("hello"), Ok(None));
        assert_eq!(parse_ack("ack"), Ok(None));
        assert_eq!(parse_ack("acknowledge it"), Ok(None));
        assert_eq!(parse_ack("ack a\nb"), Ok(None));
        assert_eq!(parse_ack("  ACK All "), Ok(Some(Ack::All)));
        assert_eq!(
            parse_ack("ack aq-T01#1, AQ-t0b#12"),
            ids(&[("aq-T01", 1), ("AQ-t0b", 12)])
        );
        let bad = parse_ack("ack aq-T01#1 later").expect_err("refused");
        assert!(
            bad.starts_with("ack 'later': expected <task>#<n> (e.g. "),
            "{bad}"
        );
        assert!(bad.ends_with("-T84#2) or `all`"), "{bad}");
    }

    /// Pins the whole refusal line, example id included (W3c-5 review).
    #[test]
    fn parse_ack_refusal_text_is_pinned() {
        assert_eq!(
            parse_ack("ack later"),
            Err("ack 'later': expected <task>#<n> (e.g. aq-T84#2) or `all`".to_owned())
        );
        assert_eq!(
            parse_ack("ack aq-T01#1 don't"),
            Err("ack \"don't\": expected <task>#<n> (e.g. aq-T84#2) or `all`".to_owned())
        );
    }
}
