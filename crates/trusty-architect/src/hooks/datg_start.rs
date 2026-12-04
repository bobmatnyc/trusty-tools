//! The port of the Architect's datg SessionStart hook: `datg-hook.sh`
//! (session gate, cap stage) over `datg.py hook` (`hook_output`'s
//! SessionStart arm) (#12599 PR 3).
//!
//! Why: owner ruling Dpp folds every Architect hook into one Rust process;
//! PR 3 moves the DATG rules, ledger summary, due reminders and IL digest
//! the PM sees at session start. The output is byte for byte today's,
//! including the lines that name `python3 <checkout>/scripts/datg.py`
//! (Architect ruling 13:38Z B: a rename is a later change).
//! What: [`run`] reads the hook JSON; a truthy `agent_id` prints nothing.
//! Else it loads the ledger at `<checkout>/local/il` ([`LEDGER`]) as
//! `DATG_SESSION=tm-architect` ([`SESSION`]) resolves it, and builds
//! [`RULES`] with the script path, the summary, the due-reminders line and
//! the digest. A context over [`CAP`] characters is written whole to
//! `<checkout>/.trusty-mpm/datg-session-start.txt` ([`SPILL`]) and cut, and
//! the document is printed as the cap stage prints it (spaced JSON and a
//! newline); otherwise the compact document with no newline. The tmux
//! session gate is the rule's `session_name` predicate, not this module.
//! Every error prints nothing and exits 0 (fail open); a spill that cannot
//! be written prints the uncut document with a warning, as the shell does.
//!
//! Departures, each marked `// #12599:` at its site:
//! - the owner's name in the reminders line comes from the Architect
//!   config (`ARCHITECT_OWNER_NAME`), never a literal;
//! - the checkout is the one at or above the working directory, as for
//!   every routed hook (the shell uses its own location).
//!
//! Test: `datg_start_matches_python_goldens`,
//! `a_datg_start_error_prints_nothing_and_names_it` (tests/hooks_datg_parity.rs).

use std::path::{Path, PathBuf};

use crate::hooks::live_remind::{footer_line_short, unacked};
use crate::hooks::{HookError, Outcome, hook_object, stdin_text};
use crate::il::build_digest;
use crate::il::cli_read::summary;
use crate::il::json::Json;
use crate::il::store::{Where, load_state, per_pm_session_with, resolve_with};
use crate::pyjson_load::PyValue;
use crate::pyval::{dumps, dumps_compact, get, truthy};

/// `DATG_HOOK_CAP` in the Architect's SessionStart entry (ruling A).
pub const CAP: usize = 1400;
/// The ledger project, the hook's second argument, under the checkout (ruling A).
pub const LEDGER: &str = "local/il";
/// The hook's first argument; the embedded rule's `session_name` is the same.
pub const SESSION: &str = "tm-architect";
/// Where the cap stage writes the uncut context, under the checkout.
pub const SPILL: &str = ".trusty-mpm/datg-session-start.txt";
/// What the cap stage appends to the cut context.
const CUT: &str = " ...[cut; full text in .trusty-mpm/datg-session-start.txt; digest: python3 scripts/datg.py --project local/il digest]";
/// `build_digest`'s default token budget.
const DIGEST_TOKENS: i64 = 3000;

/// `RULES`, with `{py}` and `{code}` where `str.format` fills them.
pub const RULES: &str = concat!(
    "DATG rules (state: .trusty-mpm/datg/state.json). Only writer: one `python3 {py} <verb>` call at the end of EVERY turn. ",
    "1) Every Agent dispatch prompt starts 'Task: {code}-Txx@MMDD' (an open task; a subagent carries its parent's id; ",
    "the goal is read from the ledger; unplanned work stacks on a task or waits). ",
    "2) Handbacks end 'Task: <id>@MMDD | done: <x> | est: <x> | remaining: <x> | pct: <n>', above it Goals, Open D/A, Next. ",
    "3) Owner questions are D, owner actions are A (options, recommendation first); cite ids. ",
    "4) Before dispatch: does it serve the top goal? If not, record a D 'drift:'. ",
    "5) Unsettled D/A: set esc=architect and SendMessage tm-architect. ",
    "6) Relayed answer: write it in, act, close with a verified outcome. ",
    "Never change goal ranks. No secret values."
);

/// What [`run`] reads besides stdin.
pub struct Context<'a> {
    /// The process environment.
    pub env: &'a dyn Fn(&str) -> Option<String>,
    /// The Architect checkout (the script's `$R`).
    pub checkout: &'a Path,
    /// `time.time()`.
    pub now: f64,
    /// The tmux session of a pane (`datg._tmux_session`).
    pub pane_session: &'a dyn Fn(&str) -> Option<String>,
    /// The owner's name in the reminders line.
    pub owner_name: &'a str,
}

/// `hook_output`'s SessionStart `additionalContext` for the loaded `st`.
fn context(cx: &Context, w: &Where, st: &Json, paths: &crate::il::store::Paths) -> String {
    let py = cx.checkout.join("scripts").join("datg.py");
    let mut py = py.to_string_lossy().into_owned();
    // `per_pm_session` raises only on a bad `--session`, which the hook never passes.
    let pm = per_pm_session_with(w, cx.pane_session).ok().flatten();
    if let Some(pm) = &pm {
        py.push_str(&format!(" --session {pm}"));
    }
    let text = RULES.replace("{py}", &py).replace("{code}", st.s("code"));
    let s = summary(st);
    // #12599: 46b4c60a96's footer: notes cut at a word to 120 characters.
    let rl = footer_line_short(&unacked(st, cx.now))
        .and_then(|l| l.split_once(": ").map(|(_, rest)| rest.to_owned()))
        .map_or_else(String::new, |rest| {
            // #12599: the owner's name from the config, never a literal.
            format!(
                "\nREMINDERS DUE, act on them this turn; {} acks with `ack <id>`: {rest}",
                cx.owner_name
            )
        });
    // `_digest_sections`: `per_pm_session(project) or DATG_SESSION or code`.
    let name = pm.unwrap_or_else(|| SESSION.to_owned());
    let dig = build_digest(paths, &name, st, DIGEST_TOKENS, cx.now);
    let sep = if s.is_empty() { "" } else { " " };
    format!("{text}{sep}{s}{rl}\n{dig}")
}

/// Why: `summary(st)` runs outside `hook_output`'s guards, so an entry it
/// cannot index makes `run_hook` print nothing; the port prints nothing too
/// (#12599 critic).
/// What: the `KeyError`/`TypeError` `summary` raises: a goal that is not an
/// object or has no `status`; an active goal with no `rank`; an item that is
/// not an object or has no `status`; an open or answered item whose `id` is
/// not a string; a top goal whose `title` is not a string.
/// Test: the `goal-without-status` and `item-without-status` golden cases.
fn summary_raises(st: &Json) -> Result<(), HookError> {
    let raised = |what: &str| Err(HookError::Raised(format!("summary: {what}")));
    let has = |o: &Json, k: &str| matches!(o, Json::Obj(_)) && o.get(k).is_some();
    let goals = st.arr("goals");
    if let Some(g) = goals.iter().find(|g| !has(g, "status")) {
        return raised(&format!("KeyError: 'status' in goal {}", g.s("id")));
    }
    let active: Vec<&Json> = goals.iter().filter(|g| g.s("status") == "active").collect();
    if let Some(g) = active.iter().find(|g| !has(g, "rank")) {
        return raised(&format!("KeyError: 'rank' in goal {}", g.s("id")));
    }
    let items = st.arr("items");
    if let Some(i) = items.iter().find(|i| !has(i, "status")) {
        return raised(&format!("KeyError: 'status' in item {}", i.s("id")));
    }
    let listed = |i: &&Json| matches!(i.s("status"), "open" | "answered");
    if items
        .iter()
        .filter(listed)
        .any(|i| i.get("id").and_then(Json::as_str).is_none())
    {
        return raised("an open or answered item id is not a string");
    }
    let mut ranked = active;
    ranked.sort_by_key(|g| g.i("rank").unwrap_or(0));
    match ranked.first() {
        Some(g) if g.get("title").and_then(Json::as_str).is_none() => {
            raised("the top goal's title is not a string")
        }
        _ => Ok(()),
    }
}

/// `{"hookSpecificOutput": {"hookEventName": "SessionStart", "additionalContext": ctx}}`.
fn document(ctx: String) -> PyValue {
    PyValue::Dict(vec![(
        "hookSpecificOutput".into(),
        PyValue::Dict(vec![
            ("hookEventName".into(), PyValue::Str("SessionStart".into())),
            ("additionalContext".into(), PyValue::Str(ctx)),
        ]),
    )])
}

/// Why: the shell's cap stage keeps the startup context short and the full
/// text one file away (Architect ruling Dph, audit A5).
/// What: at most [`CAP`] characters is the compact document, no newline.
/// Longer, the full text goes to `spill`, and the document carries the
/// first [`CAP`] characters plus [`CUT`], spaced, with a newline. A spill
/// that cannot be written is the compact document and a warning.
/// Test: the `*-cut-*`, `tiny-uncut` and `long-no-spill-dir` golden cases.
fn capped(ctx: String, spill: &Path) -> (String, Option<String>) {
    if ctx.chars().count() <= CAP {
        return (dumps_compact(&document(ctx)), None);
    }
    if let Err(e) = write_atomic(spill, &ctx) {
        // #12599: the shell swallows this; the port names it on stderr.
        let warn = format!("datg-start: {}: cannot write: {e}", spill.display());
        return (dumps_compact(&document(ctx)), Some(warn));
    }
    let mut cut: String = ctx.chars().take(CAP).collect();
    cut.push_str(CUT);
    (format!("{}\n", dumps(&document(cut), None, true)), None)
}

fn decide(stdin: &[u8], cx: &Context) -> Result<(Option<String>, Option<String>), HookError> {
    let text = stdin_text(stdin)?;
    let hook = hook_object(if text.is_empty() { "{}" } else { text })?;
    if get(&hook, "agent_id").is_some_and(truthy) {
        return Ok((None, None));
    }
    let var = |k: &str| (cx.env)(k).filter(|v| !v.is_empty());
    let w = Where {
        project: cx.checkout.join(LEDGER),
        session: None,
        state_dir: var("DATG_STATE_DIR").map(PathBuf::from),
        // The shell exports `DATG_SESSION` as its first argument.
        env_session: Some(SESSION.to_owned()),
        tmux_pane: var("TMUX_PANE"),
    };
    let paths = resolve_with(&w, cx.pane_session).map_err(|e| HookError::Ledger(e.to_string()))?;
    let st = load_state(&paths).map_err(|e| HookError::Ledger(e.to_string()))?;
    summary_raises(&st)?;
    let ctx = context(cx, &w, &st, &paths);
    let (out, warn) = capped(ctx, &spill_path(cx.checkout));
    Ok((Some(out), warn))
}

/// Why: a reader of the spill must never see half a file (#12599 critic).
/// What: writes `<path>.tmp` beside `path`, then renames it over `path`; on
/// any error the tmp file is removed and `path` is left as it was.
/// Test: `a_datg_start_error_prints_nothing_and_names_it` (the blocked
/// rename), `datg_start_matches_python_goldens` (the spill bytes).
fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let r = std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, path));
    if r.is_err() {
        // Best effort: a tmp file that was never made cannot be removed.
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

/// `<checkout>/.trusty-mpm/datg-session-start.txt`.
pub fn spill_path(checkout: &Path) -> PathBuf {
    checkout.join(SPILL)
}

/// Why: the hook's whole contract is stdout, the spill file and exit 0.
/// What: see the module doc.
/// Test: `datg_start_matches_python_goldens`,
/// `a_datg_start_error_prints_nothing_and_names_it`.
pub fn run(stdin: &[u8], cx: &Context) -> Outcome {
    match decide(stdin, cx) {
        Ok((out, warning)) => Outcome {
            stdout: out.unwrap_or_default(),
            exit: 0,
            error: None,
            warning,
        },
        Err(e) => Outcome::from_result(Err(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hooks::rules::{Builtin, RuleSet};

    /// Why: the shell exports its first argument as `DATG_SESSION`, and
    /// the same name gates it; the port keeps the two as one.
    /// What: the embedded `datg_start` rule's `session_name` is [`SESSION`].
    /// Test: this test.
    #[test]
    fn the_embedded_rule_gates_on_the_session_the_port_exports() {
        let set = RuleSet::embedded().expect("embedded rules");
        let gates: Vec<Option<&str>> = set
            .rules
            .iter()
            .filter(|r| r.run == Some(Builtin::DatgStart))
            .map(|r| r.when.session_name.as_deref())
            .collect();
        assert_eq!(gates, [Some(SESSION)]);
    }
}
