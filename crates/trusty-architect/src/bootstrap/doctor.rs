//! `doctor.sh [--no-host]`: the post-install check of one Architect checkout (#12290 W3b-1).
//!
//! Why: a fresh install is complete only when every piece the Architect was
//! built with is in place; this names the pieces that are not.
//! What: [`report`] prints `OK` / `FAIL` per check and answers 1 on any
//! `FAIL`: the local files and ledgers, the instruction files, the IL reader
//! (`datg acts --since 48h`), the settings `statusLine`, the tracked agents and
//! skills, and, unless `--no-host`, the tm supervisor grant and the
//! `tm-architect-poll` tmux session. The guard lift is the owner's choice
//! (#13749, ruling Dca A): an `INFO` line after the `statusLine` check, never a
//! `FAIL`. Read-only. Departures: see [`crate::bootstrap`] (`DATG_CMD`, the
//! checkout lookup, the guard lift).
//! Test: `bootstrap_goldens_replay_against_the_port` (`doctor-*`),
//! `doctor_reports_the_guard_lift_as_info`.

use std::path::Path;

use super::{Deps, command_var, done, grant_config, grep_qs, root, run_child, tmux};
use crate::il::Json;
use crate::spec_drift::Outcome;

const FILES: [&str; 10] = [
    "local/goals.md",
    "local/user.md",
    "local/improvements/ledger.jsonl",
    "local/improvements/rules.jsonl",
    "local/usage/ledger.jsonl",
    "local/.gitignore",
    "owner/README.md",
    "ARCHITECT.md",
    "AGENTS.md",
    "CLAUDE.md",
];

const TRACKED: [&str; 5] = [
    ".claude/agents/architect.md",
    ".claude/agents/improvement-curator.md",
    ".claude/agents/token-optimizer.md",
    ".claude/skills/architect-improvements/SKILL.md",
    ".claude/skills/architect/references/architect-token-optimizer.md",
];

/// `d.get('env',{}).get('TRUSTY_MPM_PM_UNRESTRICTED')=='1'`; a raise is `false`.
fn unrestricted(d: &Json) -> bool {
    match d {
        Json::Obj(_) => match d.get("env") {
            None => false,
            Some(env @ Json::Obj(_)) => {
                env.get("TRUSTY_MPM_PM_UNRESTRICTED") == Some(&Json::Str("1".into()))
            }
            Some(_) => false,
        },
        _ => false,
    }
}

/// `'statusline-tee.sh' in (d.get('statusLine') or {}).get('command','')`; a raise is `false`.
fn tee_line(d: &Json) -> bool {
    const TEE: &str = "statusline-tee.sh";
    let Json::Obj(_) = d else {
        return false;
    };
    let line = match d.get("statusLine").filter(|v| v.truthy()) {
        None => return false,
        Some(v @ Json::Obj(_)) => v,
        Some(_) => return false,
    };
    match line.get("command") {
        None => false,
        Some(Json::Str(s)) => s.contains(TEE),
        Some(Json::Arr(a)) => a.iter().any(|x| x.as_str() == Some(TEE)),
        Some(Json::Obj(m)) => m.iter().any(|(k, _)| k == TEE),
        Some(_) => false,
    }
}

/// `setting <expr>`: the settings file loads as JSON and `test` holds.
fn setting(root: &Path, test: fn(&Json) -> bool) -> bool {
    crate::pyjson_file::load(&root.join(".claude").join("settings.json")).is_ok_and(|d| test(&d))
}

/// Why: the check behind `doctor` and the tail of `init`.
/// What: the checks in the script's order into `out`; `1` when any fails. The
/// guard-lift line is `INFO` and never sets the code (#13749).
/// Test: `bootstrap_goldens_replay_against_the_port`, `doctor_reports_the_guard_lift_as_info`.
pub(crate) fn report(
    root: &Path,
    host: bool,
    d: &Deps<'_>,
    datg: &[String],
    out: &mut String,
) -> i32 {
    let mut bad = 0;
    let mut check = |out: &mut String, label: &str, ok: bool| {
        out.push_str(&format!(
            "{}{label}\n",
            if ok { "OK       " } else { "FAIL     " }
        ));
        if !ok {
            bad = 1;
        }
    };
    for f in FILES {
        check(out, &format!("file {f}"), root.join(f).exists());
    }
    let mut argv = datg.to_vec();
    argv.extend(["--project", "local/il", "acts", "--since", "48h"].map(str::to_owned));
    // #12290: bounded (hydrate's datg bound); an overrun is a FAIL, never a hang.
    let bound = Some(super::hydrate::TIMEOUT);
    let acts = run_child(&argv, Some(root), d.environ, bound).is_ok_and(|r| r.code == 0);
    check(out, "IL acts readable (datg.py acts)", acts);
    check(
        out,
        "settings statusLine -> statusline-tee.sh",
        setting(root, tee_line),
    );
    // #13749: the lift is the owner's choice (ruling Dca A): reported, never a FAIL.
    out.push_str(if setting(root, unrestricted) {
        "INFO     guard lift: lifted (owner choice; scripts/init.sh --guard-lift)\n"
    } else {
        "INFO     guard lift: off\n"
    });
    for f in TRACKED {
        check(out, &format!("tracked {f}"), root.join(f).is_file());
    }
    if host {
        let config = grant_config(d.env); // #12290: the resolved config dir, not `$HOME`
        let root_s = root.to_string_lossy();
        let granted = config.is_some_and(|c| grep_qs(&c, &root_s));
        check(out, &format!("tm supervisor grant for {root_s}"), granted);
        let poll = tmux(d.environ, &["has-session", "-t", "=tm-architect-poll"])
            .is_some_and(|r| r.code == 0);
        check(out, "tmux session tm-architect-poll", poll);
    }
    bad
}

/// `doctor.sh [--no-host]`: see the module doc.
pub fn run(args: &[String], d: &Deps<'_>) -> Outcome {
    let root = match root(d, "doctor") {
        Ok(r) => r,
        Err(o) => return o,
    };
    let datg = match command_var(d.env, "doctor", "DATG_CMD", &d.datg) {
        Ok(c) => c,
        Err(e) => return done(String::new(), e, 1),
    };
    let host = args.first().map(String::as_str) != Some("--no-host");
    let mut out = String::new();
    let code = report(root, host, d, &datg, &mut out);
    done(out, String::new(), code)
}
