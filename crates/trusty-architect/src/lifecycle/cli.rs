//! `project_lifecycle.py`'s command line, and `render` (#12287).
//!
//! Why: the drop-in for `project_lifecycle.py {archive|decommission|restore|plan}
//! <owner>/<project> [--live] [--json] [--confirm TOKEN] [--name NAME]`.
//! What: [`run`] parses argv as argparse does (errors and `-h` before any
//! other work), builds the context, runs [`super::execute`] and prints the
//! plan (`--json`: `json.dumps(indent=2, sort_keys=True)`; else
//! [`render`]). Exit 0 when the plan (and a live run) is ok, 2 when not or
//! on a usage error, 1 when the context cannot be built or an exception ends
//! the run (stderr carries the traceback's last line). `plan <ref>` is a dry
//! run of archive.
//! Test: `lifecycle_cli_matches_the_goldens`, `lifecycle_cases_match_the_goldens`.

use super::model::Plan;
use super::{Ctx, LifecycleError, VERBS, execute};
use crate::argparse::{self, HELP, Nargs, Opt, Parsed, Pos};
use crate::dashboard::canonical::python_pretty;
use crate::writers::{Outcome, outcome};

/// The script name argparse prints.
pub const PROG: &str = "project_lifecycle.py";

const USAGE: &str = "usage: project_lifecycle.py [-h] [--live] [--json] [--confirm CONFIRM]
                            [--name NAME]
                            {archive,decommission,restore,plan} project
";

const HELP_TEXT: &str = "
Archive, decommission or restore a tm-registered project (dry run unless
--live).

positional arguments:
  {archive,decommission,restore,plan}
  project               <owner>/<project> (the registry label)

options:
  -h, --help            show this help message and exit
  --live                execute; the default is a dry run
  --json
  --confirm CONFIRM     plan token from a prior dry run; a mismatch refuses
  --name NAME           decommission: the project name typed to confirm
";

const OPTS: [Opt; 5] = [
    HELP,
    Opt {
        long: "--live",
        short: None,
        value: false,
    },
    Opt {
        long: "--json",
        short: None,
        value: false,
    },
    Opt {
        long: "--confirm",
        short: None,
        value: true,
    },
    Opt {
        long: "--name",
        short: None,
        value: true,
    },
];

const CHOICES: [&str; 4] = ["archive", "decommission", "restore", "plan"];

const POS: [Pos; 2] = [
    Pos {
        name: "verb",
        nargs: Nargs::One,
        choices: &CHOICES,
        required: true,
    },
    Pos {
        name: "project",
        nargs: Nargs::One,
        choices: &[],
        required: true,
    },
];

/// `render(plan)`: the plan as the owner reads it.
pub fn render(plan: &Plan) -> String {
    let live = plan.live == Some(true);
    let root = plan
        .root
        .as_deref()
        .map(|r| format!("  root {r}"))
        .unwrap_or_default();
    let mode = if live { "LIVE" } else { "dry run" };
    let mut out = vec![format!(
        "{} {} ({mode}){root}",
        plan.verb.to_uppercase(),
        plan.label
    )];
    if let Some(t) = plan.target.as_deref().filter(|t| !t.is_empty())
        && plan.verb != "decommission"
    {
        out.push(format!("  target {t}"));
    }
    for r in &plan.refusals {
        out.push(format!("  REFUSED [{}] {}", r.code, r.detail));
    }
    for s in &plan.steps {
        out.push(format!("  {:<13} {:<8} {}", s.step, s.status, s.detail));
    }
    let result = if live {
        if plan.ok == Some(true) {
            "done".to_owned()
        } else {
            "STOPPED".to_owned()
        }
    } else if !plan.refusals.is_empty() {
        "refused: no change made".to_owned()
    } else {
        format!(
            "plan ok; confirm token {}",
            plan.token.as_deref().unwrap_or("None")
        )
    };
    out.push(format!("  result: {result}"));
    out.join("\n")
}

/// The plan as `--json` prints it.
pub fn plan_json(plan: &Plan) -> String {
    python_pretty(&plan.to_value())
}

/// A parsed command line.
struct Invocation {
    verb: String,
    project: String,
    live: bool,
    json: bool,
    confirm: Option<String>,
    name: Option<String>,
}

fn parse(args: &[String]) -> Result<Invocation, Outcome> {
    let usage_err = |msg: &str| outcome(String::new(), argparse::error(USAGE, PROG, msg), 2);
    let a = match argparse::parse_known(args, &OPTS, &POS, &|_, _| Ok(())) {
        Parsed::Help => return Err(outcome(format!("{USAGE}{HELP_TEXT}"), String::new(), 0)),
        Parsed::Error(msg) => return Err(usage_err(&msg)),
        Parsed::Run(a) => a,
    };
    if !a.extras.is_empty() {
        return Err(usage_err(&format!(
            "unrecognized arguments: {}",
            a.extras.join(" ")
        )));
    }
    let one = |i: usize| {
        a.pos
            .get(i)
            .cloned()
            .flatten()
            .and_then(|v| v.into_iter().next())
            .unwrap_or_default()
    };
    let (verb, project) = (one(0), one(1));
    let live = a.flags.get(1).copied().unwrap_or(false);
    if verb == "plan" && live {
        return Err(usage_err("plan is a dry run; use archive --live"));
    }
    Ok(Invocation {
        verb: if verb == "plan" {
            "archive".into()
        } else {
            verb
        },
        project,
        live,
        json: a.flags.get(2).copied().unwrap_or(false),
        confirm: a.values.get(3).cloned().flatten(),
        name: a.values.get(4).cloned().flatten(),
    })
}

/// Runs the command line; `make_ctx` builds the context once argv parsed.
pub fn run(args: &[String], make_ctx: impl FnOnce() -> Result<Ctx, String>) -> Outcome {
    let inv = match parse(args) {
        Ok(i) => i,
        Err(o) => return o,
    };
    debug_assert!(VERBS.contains(&inv.verb.as_str()));
    let mut ctx = match make_ctx() {
        Ok(c) => c,
        Err(e) => return outcome(String::new(), format!("{PROG}: {e}\n"), 1),
    };
    let res: Result<Plan, LifecycleError> = execute(
        &mut ctx,
        &inv.verb,
        &inv.project,
        inv.live,
        inv.confirm.as_deref(),
        inv.name.as_deref(),
    );
    match res {
        Ok(plan) => {
            let text = if inv.json {
                plan_json(&plan)
            } else {
                render(&plan)
            };
            outcome(
                format!("{text}\n"),
                String::new(),
                if plan.ok == Some(true) { 0 } else { 2 },
            )
        }
        Err(e) => outcome(String::new(), format!("{e}\n"), 1),
    }
}
