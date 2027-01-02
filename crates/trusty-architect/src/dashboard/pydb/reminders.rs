//! The footer's `Reminders (ack): ...` line (#12029 P2g).
//!
//! Why: the owner acks IL reminders from the reply footer; a
//! reminder fired and not acked must show in every reply until it is acked,
//! and a ledger that cannot be read must be named, never hidden.
//! What: [`reminders_line`]: no `state.json` where `datg.paths(project)` puts
//! it (`$ARCHITECT_IL_DIR`, else `<checkout>/local/il`; `$DATG_STATE_DIR`
//! and `$DATG_SESSION` as `datg.py` reads them) is no line. Otherwise one
//! bounded `datg --project <dir> reminders --due --json` (found on `PATH`,
//! stdin closed) lists the rows, and `il_remind.footer_line` formats them:
//! at most five `<task>#<n>[@<at>] <msg_limits.short(note, 120)>` joined by ` · `
//! (a note over 120 characters is cut at a word and ends with `…`), then `+N more`. A
//! failure is `Reminders: check failed (<Type>: <msg[:80]>)`.
//! Intended divergence (#12029 P2g): the frozen script imports `datg` and
//! `il_remind` and reads the state in process; the port reads the same rows
//! through the one subprocess. With per-PM state directories and
//! `$TMUX_PANE` set, tmux names the directory, so the port cannot tell
//! whether it holds a `state.json`: it runs `datg`, and `datg`'s
//! `state.json missing` answer is no line, as the script's `isfile` is.
//! Test: `reminders_line_formats_the_datg_rows_as_il_remind_does`,
//! `reminders_line_names_each_failure`,
//! `reminders_line_is_absent_when_the_tmux_pm_has_no_ledger`, and the
//! `footer-reminders*` recordings.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use super::Ctx;
use crate::hooks::pending_dedupe::short;
use crate::process::{RunFailure, run_bounded};
use crate::pyjson_load::{PyValue, loads};
use crate::pystr::py_repr;
use crate::pyval::{get, has, py_str};

/// How long the `datg` read may run.
const DATG_TIMEOUT: Duration = Duration::from_secs(10);
/// `il_remind.FOOTER_MAX`.
const FOOTER_MAX: usize = 5;
/// `il_remind.FOOTER_NOTE`.
// #12294: freeze 2b2096bf06 raised the footer note limit from 60 to 120.
const FOOTER_NOTE: usize = 120;
/// The variables `datg.py` resolves its state directory from.
const DATG_ENV: [&str; 3] = ["DATG_STATE_DIR", "DATG_SESSION", "TMUX_PANE"];

/// `datg.SESSION_RE`: `^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$`.
fn session_name(s: &str) -> bool {
    let b = s.strip_suffix('\n').unwrap_or(s);
    let mut c = b.chars();
    c.next().is_some_and(|f| f.is_ascii_alphanumeric())
        && b.chars().count() <= 64
        && c.all(|x| x.is_ascii_alphanumeric() || "._-".contains(x))
}

/// Whether `datg.paths(project)[1]` is a file.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ledger {
    /// It is not.
    No,
    /// It is.
    Yes,
    /// tmux names the per-PM directory, so only `datg` can tell.
    Maybe,
}

/// `os.path.isfile(datg.paths(project)[1])`, as far as it resolves without tmux.
fn state_exists(ctx: &Ctx, project: &Path) -> Ledger {
    let set = |k: &str| (ctx.o.env)(k).filter(|v| !v.is_empty());
    let file = |p: PathBuf| {
        if p.join("state.json").is_file() {
            Ledger::Yes
        } else {
            Ledger::No
        }
    };
    if let Some(forced) = set("DATG_STATE_DIR") {
        return file(ctx.o.cwd.join(forced));
    }
    let base = project.join(".trusty-mpm").join("datg");
    if let Some(s) = set("DATG_SESSION").filter(|s| session_name(s))
        && base.join(s).join("state.json").is_file()
    {
        return Ledger::Yes;
    }
    let subs = std::fs::read_dir(&base)
        .map(|rd| {
            rd.flatten()
                .any(|e| e.path().is_dir() && e.path().join("state.json").is_file())
        })
        .unwrap_or(false);
    // #12029 P2g: tmux names the per-PM directory; `datg` resolves it itself.
    if subs && set("TMUX_PANE").is_some() {
        return Ledger::Maybe;
    }
    file(base)
}

/// `type(e).__name__` and `str(e)` of a failed read.
type Failure = (String, String);

/// The rows `datg reminders --due --json` prints, one JSON object per line.
fn datg_rows(ctx: &Ctx, project: &Path) -> Result<Vec<PyValue>, Failure> {
    let mut cmd = Command::new(&ctx.o.datg);
    cmd.arg("--project")
        .arg(project)
        .args(["reminders", "--due", "--json"])
        .current_dir(&ctx.o.cwd);
    for k in DATG_ENV {
        match (ctx.o.env)(k) {
            Some(v) => cmd.env(k, v),
            None => cmd.env_remove(k),
        };
    }
    let shown = ctx.o.datg.to_string_lossy().into_owned();
    let done = run_bounded(cmd, DATG_TIMEOUT).map_err(|f| match f {
        RunFailure::Spawn(e) | RunFailure::Wait(e) => {
            let class = crate::writers::os_error(&e, &shown);
            let (c, m) = class.split_once(": ").unwrap_or(("OSError", &class));
            (c.to_owned(), m.to_owned())
        }
        RunFailure::Timeout => (
            "TimeoutExpired".into(),
            format!(
                "{shown} reminders timed out after {} seconds",
                DATG_TIMEOUT.as_secs()
            ),
        ),
    })?;
    if !done.status.success() {
        let err = String::from_utf8_lossy(&done.stderr);
        let last = err
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("")
            .trim_end();
        return Err(exit_failure(last, done.status.code()));
    }
    let out = String::from_utf8_lossy(&done.stdout);
    out.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| loads(l).map_err(|e| ("JSONDecodeError".to_owned(), e.py_str())))
        .collect()
}

/// A non-zero `datg` exit as the exception the in-process read raises:
/// `datg: <msg>` is a `DatgError`, a traceback's `<Class>: <msg>` keeps its class.
fn exit_failure(last: &str, code: Option<i32>) -> Failure {
    if let Some(msg) = last.strip_prefix("datg: ") {
        return ("DatgError".into(), msg.to_owned());
    }
    if let Some((class, msg)) = last.split_once(": ")
        && !class.is_empty()
        && class
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
    {
        let class = class.rsplit('.').next().unwrap_or(class);
        return (class.to_owned(), msg.to_owned());
    }
    let code = code.map_or("a signal".to_owned(), |c| format!("exit {c}"));
    (
        "DatgError".into(),
        if last.is_empty() {
            code
        } else {
            last.to_owned()
        },
    )
}

/// `x[k]`: a missing key is the `KeyError` the script catches.
fn item<'a>(x: &'a PyValue, k: &str) -> Result<&'a PyValue, Failure> {
    get(x, k).ok_or_else(|| ("KeyError".into(), py_repr(k)))
}

/// `str(x[k])`, with [`item`]'s `KeyError`.
fn field(x: &PyValue, k: &str) -> Result<String, Failure> {
    item(x, k).map(py_str)
}

/// Why: a hard 60-character slice ended a footer note mid-word with no sign
/// it was cut (freeze 2b2096bf06).
/// What: `il_remind.footer_line(rows)`: `<ident(x)> <msg_limits.short(note,
/// 120)>` for at most five rows, then `+N more`. `ident` is `<task>#<n>`,
/// plus `@<at>` when `x.get("every")` is truthy. A missing key is the
/// `KeyError` of the first one read (`task`, `n`, `at` if repeating, `note`).
/// Test: `footer_line_matches_the_freeze_il_remind`,
/// `footer_line_adds_the_firing_time_to_a_repeating_reminder`.
fn footer_line(rows: &[PyValue]) -> Result<String, Failure> {
    if rows.is_empty() {
        return Ok(String::new());
    }
    let mut parts = Vec::new();
    for x in rows.iter().take(FOOTER_MAX) {
        // #12294: `f"{key(x)} {short(x['note'], 120)}"` reads task, n, note in that order.
        let mut key = format!("{}#{}", field(x, "task")?, field(x, "n")?);
        // #14221: `il_remind.ident` names a repeating reminder's firing as `@<at>`.
        if has(x, "every") {
            key = format!("{key}@{}", field(x, "at")?);
        }
        // #12294: `msg_limits.short`, the one copy `il::fit::short_word` also calls.
        let note = short(item(x, "note")?, FOOTER_NOTE);
        parts.push(format!("{key} {note}"));
    }
    if rows.len() > FOOTER_MAX {
        parts.push(format!("+{} more", rows.len() - FOOTER_MAX));
    }
    Ok(format!("Reminders (ack): {}", parts.join(" \u{b7} ")))
}

/// `il_remind.il_dir()`: `$ARCHITECT_IL_DIR`, else `<checkout>/local/il`.
fn il_dir(ctx: &Ctx) -> PathBuf {
    (ctx.o.env)("ARCHITECT_IL_DIR")
        .filter(|d| !d.is_empty())
        .map_or_else(
            || ctx.o.checkout.join("local").join("il"),
            |d| ctx.o.cwd.join(d),
        )
}

/// Why: see the module doc.
/// What: `reminders_line()`: `""` with no ledger or nothing due, the line, or
/// the `check failed` line.
/// Test: `reminders_line_formats_the_datg_rows_as_il_remind_does`.
pub(crate) fn reminders_line(ctx: &Ctx) -> String {
    let project = il_dir(ctx);
    let ledger = state_exists(ctx, &project);
    if ledger == Ledger::No {
        return String::new();
    }
    match datg_rows(ctx, &project).and_then(|rows| footer_line(&rows)) {
        Ok(line) => line,
        // The tmux-named directory has no ledger: the script's `isfile` is false.
        Err((class, msg))
            if ledger == Ledger::Maybe
                && class == "DatgError"
                && msg.starts_with("state.json missing") =>
        {
            String::new()
        }
        Err((class, msg)) => {
            let msg: String = msg.chars().take(80).collect();
            format!("Reminders: check failed ({class}: {msg})")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #12294: `tests/fixtures/reminders/gen.py` recorded each case from the
    /// freeze `il_remind.footer_line`: the 120 limit, the word cut, `…`, a
    /// hard cut with no space, multi-byte notes, folding, `None`, a number,
    /// `+N more`, and the `KeyError` of the first missing key.
    #[test]
    fn footer_line_matches_the_freeze_il_remind() {
        let cases = include_str!("../../../tests/fixtures/reminders/footer_note.jsonl");
        let mut n = 0;
        for line in cases.lines().filter(|l| !l.trim().is_empty()) {
            let case = loads(line).unwrap_or_else(|e| panic!("{e:?}: {line}"));
            let rows = match get(&case, "rows") {
                Some(PyValue::List(rows)) => rows.clone(),
                other => panic!("no rows: {other:?}"),
            };
            let got = footer_line(&rows);
            match (get(&case, "want"), get(&case, "error")) {
                (Some(want), _) => assert_eq!(got, Ok(py_str(want)), "{line}"),
                (None, Some(PyValue::List(e))) if e.len() == 2 => {
                    assert_eq!(got, Err((py_str(&e[0]), py_str(&e[1]))), "{line}");
                }
                other => panic!("bad case {other:?}: {line}"),
            }
            n += 1;
        }
        assert_eq!(n, 15, "every recorded case ran");
    }

    /// #14221: `il_remind.ident` adds `@<at>` only when `every` is truthy,
    /// and reads `at` before `note`.
    #[test]
    fn footer_line_adds_the_firing_time_to_a_repeating_reminder() {
        let row = |s: &str| loads(s).unwrap_or_else(|e| panic!("{e:?}: {s}"));
        let rows = [
            row(r#"{"task":"sam-T02","n":3,"at":"2026-11-20T12:00Z","every":null,"note":"two-c"}"#),
            row(
                r#"{"task":"sam-T01","n":2,"at":"2026-11-26T12:00Z","every":"14d","note":"a note"}"#,
            ),
            row(r#"{"task":"sam-T03","n":1,"at":"2026-11-27T12:00Z","every":"","note":"empty"}"#),
        ];
        assert_eq!(
            footer_line(&rows),
            Ok("Reminders (ack): sam-T02#3 two-c \u{b7} sam-T01#2@2026-11-26T12:00Z a note \u{b7} sam-T03#1 empty".to_owned())
        );
        let no_at = row(r#"{"task":"sam-T01","n":2,"every":"14d","note":"a note"}"#);
        assert_eq!(
            footer_line(&[no_at]),
            Err(("KeyError".to_owned(), "'at'".to_owned()))
        );
    }
}
