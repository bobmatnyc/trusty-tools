//! The selftest's child processes and what their failures read as.
//!
//! Why: every check must end; a child that hangs, is missing or prints
//! something that is not JSON has to become a failure line.
//! What: [`run`] is `subprocess.run(argv, capture_output=True, text=True,
//! timeout=T)` in the checkout; its [`Crash`] names the exception class the
//! script sees. Unlike there, the child leads a process group that is killed
//! when the child ends, so what it started never outlives the check.
//! [`json`] adds the exit-code and `json.loads` rules of `_il` and
//! `_dash_items`; [`stores`] is `_env(c)`.
//! Test: `a_child_that_hangs_is_missing_or_prints_no_json_fails_its_check`,
//! `a_grandchild_that_holds_the_pipe_is_killed_and_does_not_block`.

use std::process::Command;
use std::time::Duration;

use super::Cx;
use crate::il::Json;
use crate::ilcron::Crash;
use crate::process::{GroupFailure, RunFailure, run_bounded_group_input};
use crate::pyjson_load::loads;
use crate::pystr::{py_repr, strip};
use crate::writers::{errno_text, os_class};

/// A finished child.
pub(super) struct Done {
    /// `returncode`; 1 for a child a signal ended.
    pub(super) code: i32,
    pub(super) stdout: String,
    pub(super) stderr: String,
}

/// `prog` followed by `args`.
pub(super) fn argv(prog: &[String], args: &[&str]) -> Vec<String> {
    let mut v = prog.to_vec();
    v.extend(args.iter().map(|a| (*a).to_owned()));
    v
}

/// `_env(c)`: the two stores, for every child that writes or reads the dashboard.
pub(super) fn stores(cx: &Cx<'_>) -> Vec<(&'static str, String)> {
    vec![
        (
            "DASHBOARD_ROOT",
            cx.dash_root.to_string_lossy().into_owned(),
        ),
        ("ILIO_PROJECT", cx.il.to_string_lossy().into_owned()),
    ]
}

/// Why: see the module doc.
/// What: runs `argv` in the checkout with the canary's [`Cx::child_env`] and
/// `env` added to this process's environment, `input` on stdin, for at most
/// `bound` (and at least a second for the killed group to close its pipes).
/// Test: `a_child_that_hangs_is_missing_or_prints_no_json_fails_its_check`,
/// `a_grandchild_that_holds_the_pipe_is_killed_and_does_not_block`,
/// `a_short_hold_of_the_ps_pipes_outside_the_group_is_not_a_crash`.
pub(super) fn run(
    cx: &Cx<'_>,
    argv: &[String],
    env: &[(&str, String)],
    input: Option<&str>,
    bound: Duration,
) -> Result<Done, Crash> {
    let Some((prog, args)) = argv.split_first() else {
        return Err(Crash::new("IndexError", "no command"));
    };
    let mut cmd = Command::new(prog);
    cmd.args(args).current_dir(cx.o.checkout);
    cmd.envs(cx.child_env.borrow().iter().map(|(k, v)| (*k, v.as_str())));
    cmd.envs(env.iter().map(|(k, v)| (*k, v.as_str())));
    let input = input.map(|t| t.as_bytes().to_vec()).unwrap_or_default();
    let expired = |why: &str| {
        let shown: Vec<String> = argv.iter().map(|a| py_repr(a)).collect();
        let text = format!("Command '[{}]' {why}", shown.join(", "));
        Err(Crash::new("TimeoutExpired", text))
    };
    match run_bounded_group_input(cmd, input, bound) {
        Ok(f) => Ok(Done {
            code: f.status.code().unwrap_or(1),
            stdout: String::from_utf8_lossy(&f.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&f.stderr).into_owned(),
        }),
        Err(GroupFailure::Run(RunFailure::Spawn(e) | RunFailure::Wait(e))) => {
            Err(Crash::new(os_class(&e), errno_text(&e, prog)))
        }
        Err(GroupFailure::Run(RunFailure::Timeout)) => {
            expired(&format!("timed out after {} seconds", bound.as_secs()))
        }
        // #14595: a process outside the group held the pipes until the bound.
        Err(GroupFailure::Undrained) => expired("ended, but its output was still held open"),
    }
}

/// `s.strip()[:n]`.
pub(super) fn head(s: &str, n: usize) -> String {
    strip(s).chars().take(n).collect()
}

/// The JSON a successful child printed; `name` labels a non-zero exit.
fn json(name: &str, done: &Done) -> Result<Json, Crash> {
    if done.code != 0 {
        let err = head(&done.stderr, 120);
        return Err(Crash::new("RuntimeError", format!("{name}: {err}")));
    }
    loads(&done.stdout)
        .map(|v| crate::pyval::to_json(&v))
        .map_err(|e| Crash::new("JSONDecodeError", e.py_str()))
}

/// `_il(c)`: the ledger document.
pub(super) fn ledger(cx: &Cx<'_>) -> Result<Json, Crash> {
    let il = cx.il.to_string_lossy();
    let cmd = argv(&cx.o.commands.datg, &["--project", &il, "show"]);
    json("datg show", &run(cx, &cmd, &[], None, cx.o.limits.child)?)
}

/// `_dash_items(c)`: every dashboard item.
pub(super) fn dash_items(cx: &Cx<'_>) -> Result<Vec<Json>, Crash> {
    let cmd = argv(&cx.o.commands.dashboard_db, &["list", "items"]);
    let done = run(cx, &cmd, &stores(cx), None, cx.o.limits.child)?;
    match json("dashboard-db list", &done)? {
        Json::Arr(items) => Ok(items),
        other => Err(Crash::new(
            "TypeError",
            format!("dashboard-db list: not a list: {}", head(&other.dump(), 60)),
        )),
    }
}

/// `_sync(c, *extra)`.
pub(super) fn sync(cx: &Cx<'_>, extra: &[&str]) -> Result<Done, Crash> {
    let (il, root) = (cx.il.to_string_lossy(), cx.dash_root.to_string_lossy());
    let mut args = vec!["--il-project", &*il, "--root", &*root];
    args.extend(extra);
    let cmd = argv(&cx.o.commands.sync, &args);
    run(cx, &cmd, &stores(cx), None, cx.o.limits.child)
}

/// `v[key]`: `KeyError` for a dict without it, `TypeError` for anything else.
pub(super) fn index<'a>(v: &'a Json, key: &str) -> Result<&'a Json, Crash> {
    match v {
        Json::Obj(_) => v
            .get(key)
            .ok_or_else(|| Crash::new("KeyError", py_repr(key))),
        Json::Arr(_) => Err(Crash::new(
            "TypeError",
            "list indices must be integers or slices, not str",
        )),
        _ => Err(Crash::new("TypeError", "not a dict")),
    }
}
