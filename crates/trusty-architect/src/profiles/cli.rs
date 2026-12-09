//! `cli-profile.py`'s command line (#12285).
//!
//! Why: the run wrapper and the profile edits are the Architect's contract
//! with every project CLI call; the port prints the same text, writes the
//! same file bytes and exits with the same code.
//! What: [`run`] splits argv at the first `--` (the rest is `run`'s
//! command), parses the rest as the script's argparse does, loads the table
//! (`--file`, else `<checkout>/local/cli-profiles.json`) and runs one verb:
//! `list`, `show`, `env`, `run`, `status`, `login-cmd`, or an edit (`add`,
//! `rm`, `map`, `map-owner`, `unmap`) saved atomically. A [`super::ProfileError`]
//! prints `cli-profile: <text>`, exit 2. `run` replaces the process through
//! [`Options::exec`]; `login-cmd` only prints. The projects roots come from
//! `ARCHITECT_PROJECTS_ROOT`, else the checkout's config (#12277).
//! Divergence: an uncaught `OSError` prints its text only, not the traceback;
//! a failed save after `rm` drops the `removed;` line the script printed first.
//! Test: `profiles_cli_matches_python_goldens` (tests/profiles_parity.rs).

use std::path::{Path, PathBuf};

use super::odict::{dict, get, pairs};
use super::resolve::resolved_value;
use super::{ProfileError, Profiles, Runner, resolve, status};
use crate::argparse::{Args, HELP, Nargs, Opt, Pos};
use crate::argparse_sub::{self, Cli, Cmd, Sub};
use crate::il_agent::pulse::shell_quote;
use crate::pyjson_load::PyValue;
use crate::pyval::{dumps, py_str, truthy};
use crate::writers::{Outcome, outcome};

/// The script's name in its own messages.
pub const PROG: &str = "cli-profile.py";

/// The exec seam: `(file, argv, env)`; returns the error when the process was not replaced, `None` when a test stood in.
pub type Exec<'a> = &'a dyn Fn(&str, &[String], &[(String, String)]) -> Option<std::io::Error>;

/// What one run reads from its surroundings.
pub struct Options<'a> {
    /// The Architect checkout, when found.
    pub checkout: Option<PathBuf>,
    /// The process environment.
    pub environ: Vec<(String, String)>,
    /// The git and auth-check runner.
    pub runner: &'a dyn Runner,
    /// Replaces the process for `run`.
    pub exec: Exec<'a>,
}

const fn flag(long: &'static str) -> Opt {
    Opt {
        long,
        short: None,
        value: false,
    }
}
const fn val(long: &'static str) -> Opt {
    Opt {
        long,
        short: None,
        value: true,
    }
}
const fn one(name: &'static str) -> Pos {
    Pos {
        name,
        nargs: Nargs::One,
        choices: &[],
        required: true,
    }
}

const TOP_USAGE: &str = "usage: cli-profile.py [-h] [--file FILE]\n                      {list,show,env,run,status,login-cmd,add,rm,map,map-owner,unmap} ...\n";
const TOP_HELP: &str = concat!(
    "usage: cli-profile.py [-h] [--file FILE]\n                      {list,show,env,run,status,login-cmd,add,rm,map,map-owner,unmap} ...\n\n",
    "CLI auth profiles per tool, owner and project. Logins are run by the user.\n\n",
    "positional arguments:\n  {list,show,env,run,status,login-cmd,add,rm,map,map-owner,unmap}\n\n",
    "options:\n  -h, --help            show this help message and exit\n  --file FILE\n"
);
const TOOL_PROFILE: [Pos; 2] = [one("tool"), one("profile")];
const KEY_TOOL_PROFILE: [Pos; 3] = [one("key"), one("tool"), one("profile")];
const TARGET: [Pos; 1] = [one("target")];
const JSON_OPTS: [Opt; 2] = [HELP, flag("--json")];
const TOOL_OPTS: [Opt; 2] = [HELP, val("--tool")];

const SUBS: [Sub; 11] = [
    Sub {
        name: "list",
        opts: &JSON_OPTS,
        pos: &[],
        usage: "usage: cli-profile.py list [-h] [--json]\n",
        help: concat!(
            "usage: cli-profile.py list [-h] [--json]\n\noptions:\n",
            "  -h, --help  show this help message and exit\n",
            "  --json\n"
        ),
    },
    Sub {
        name: "show",
        opts: &JSON_OPTS,
        pos: &TARGET,
        usage: "usage: cli-profile.py show [-h] [--json] target\n",
        help: concat!(
            "usage: cli-profile.py show [-h] [--json] target\n\npositional arguments:\n  target\n\noptions:\n",
            "  -h, --help  show this help message and exit\n",
            "  --json\n"
        ),
    },
    Sub {
        name: "env",
        opts: &TOOL_OPTS,
        pos: &TARGET,
        usage: "usage: cli-profile.py env [-h] [--tool TOOL] target\n",
        help: "usage: cli-profile.py env [-h] [--tool TOOL] target\n\npositional arguments:\n  target\n\noptions:\n  -h, --help   show this help message and exit\n  --tool TOOL\n",
    },
    Sub {
        name: "run",
        opts: &TOOL_OPTS,
        pos: &TARGET,
        usage: "usage: cli-profile.py run [-h] [--tool TOOL] target\n",
        help: "usage: cli-profile.py run [-h] [--tool TOOL] target\n\npositional arguments:\n  target\n\noptions:\n  -h, --help   show this help message and exit\n  --tool TOOL\n",
    },
    Sub {
        name: "status",
        opts: &[HELP, val("--tool"), flag("--json")],
        pos: &[],
        usage: "usage: cli-profile.py status [-h] [--tool TOOL] [--json]\n",
        help: "usage: cli-profile.py status [-h] [--tool TOOL] [--json]\n\noptions:\n  -h, --help   show this help message and exit\n  --tool TOOL\n  --json\n",
    },
    Sub {
        name: "login-cmd",
        opts: &[HELP],
        pos: &TOOL_PROFILE,
        usage: "usage: cli-profile.py login-cmd [-h] tool profile\n",
        help: concat!(
            "usage: cli-profile.py login-cmd [-h] tool profile\n\npositional arguments:\n  tool\n  profile\n\noptions:\n",
            "  -h, --help  show this help message and exit\n"
        ),
    },
    Sub {
        name: "add",
        opts: &[HELP, val("--account"), val("--orgs"), val("--value")],
        pos: &TOOL_PROFILE,
        usage: ADD_USAGE,
        help: concat!(
            "usage: cli-profile.py add [-h] [--account ACCOUNT] [--orgs ORGS]\n                          [--value VALUE]\n                          tool profile\n",
            "\npositional arguments:\n  tool\n  profile\n\noptions:\n  -h, --help         show this help message and exit\n  --account ACCOUNT\n  --orgs ORGS\n  --value VALUE\n"
        ),
    },
    Sub {
        name: "rm",
        opts: &[HELP],
        pos: &TOOL_PROFILE,
        usage: "usage: cli-profile.py rm [-h] tool profile\n",
        help: concat!(
            "usage: cli-profile.py rm [-h] tool profile\n\npositional arguments:\n  tool\n  profile\n\noptions:\n",
            "  -h, --help  show this help message and exit\n"
        ),
    },
    Sub {
        name: "map",
        opts: &[HELP],
        pos: &KEY_TOOL_PROFILE,
        usage: "usage: cli-profile.py map [-h] key tool profile\n",
        help: concat!(
            "usage: cli-profile.py map [-h] key tool profile\n\npositional arguments:\n  key\n  tool\n  profile\n\noptions:\n",
            "  -h, --help  show this help message and exit\n"
        ),
    },
    Sub {
        name: "map-owner",
        opts: &[HELP],
        pos: &KEY_TOOL_PROFILE,
        usage: "usage: cli-profile.py map-owner [-h] key tool profile\n",
        help: concat!(
            "usage: cli-profile.py map-owner [-h] key tool profile\n\npositional arguments:\n  key\n  tool\n  profile\n\noptions:\n",
            "  -h, --help  show this help message and exit\n"
        ),
    },
    Sub {
        name: "unmap",
        opts: &[HELP, flag("--owner")],
        pos: &[one("key"), one("tool")],
        usage: "usage: cli-profile.py unmap [-h] [--owner] key tool\n",
        help: concat!(
            "usage: cli-profile.py unmap [-h] [--owner] key tool\n\npositional arguments:\n  key\n  tool\n\noptions:\n",
            "  -h, --help  show this help message and exit\n",
            "  --owner\n"
        ),
    },
];
const ADD_USAGE: &str = "usage: cli-profile.py add [-h] [--account ACCOUNT] [--orgs ORGS]\n                          [--value VALUE]\n                          tool profile\n";

const CLI: Cli = Cli {
    prog: PROG,
    usage: TOP_USAGE,
    help: TOP_HELP,
    top: &[HELP, val("--file")],
    dest: "verb",
    names: &[
        "list",
        "show",
        "env",
        "run",
        "status",
        "login-cmd",
        "add",
        "rm",
        "map",
        "map-owner",
        "unmap",
    ],
    required: true,
    subs: &SUBS,
};

/// Positional `i` of a parsed subcommand.
fn pos(a: &Args, i: usize) -> String {
    a.pos
        .get(i)
        .and_then(|p| p.as_ref())
        .and_then(|v| v.first())
        .cloned()
        .unwrap_or_default()
}

fn ljust(s: &str, n: usize) -> String {
    format!("{s}{}", " ".repeat(n.saturating_sub(s.chars().count())))
}

/// Shared inputs of one verb.
struct Ctx<'a> {
    data: Profiles,
    roots: Vec<PathBuf>,
    home: Option<String>,
    opts: &'a Options<'a>,
}

impl Ctx<'_> {
    fn picked(&self, target: &str, tool: Option<&str>) -> Vec<(String, String)> {
        let (_, tools) = resolve(
            &self.data,
            target,
            self.opts.runner,
            &self.roots,
            self.home.as_deref(),
        );
        tools
            .into_iter()
            .filter_map(|(t, (p, _, _))| p.filter(|_| tool.is_none_or(|x| x == t)).map(|p| (t, p)))
            .collect()
    }
}

fn list(c: &Ctx<'_>, json: bool) -> String {
    if json {
        let keys = ["tools", "owners", "projects", "aliases"];
        let body = dict(
            keys.iter()
                .map(|k| (*k, get(&c.data.root, k).cloned().unwrap_or(PyValue::Null)))
                .collect(),
        );
        return format!("{}\n", dumps(&body, Some(1), true));
    }
    let mut out = String::new();
    for (tool, m) in c.data.tools() {
        let default = get(m, "default")
            .filter(|d| truthy(d))
            .map_or_else(|| "-".to_owned(), py_str);
        out.push_str(&format!("{tool}  (default: {default})\n"));
        let profs = get(m, "profiles").and_then(pairs).unwrap_or(&[]);
        for (n, p) in profs {
            let account = get(p, "account").map_or_else(String::new, py_str);
            let orgs: Vec<String> = match get(p, "orgs") {
                Some(PyValue::List(o)) => o.iter().map(py_str).collect(),
                _ => Vec::new(),
            };
            out.push_str(&format!(
                "  {} {account}  [{}]\n",
                ljust(n, 12),
                orgs.join(", ")
            ));
        }
        if !get(m, "profiles").is_some_and(truthy) {
            out.push_str("  (no profiles)\n");
        }
    }
    for title in ["owners", "projects"] {
        out.push_str(&format!("{title}\n"));
        for (k, row) in c.data.table(title) {
            let cells: Vec<String> = pairs(row)
                .unwrap_or(&[])
                .iter()
                .map(|(t, p)| format!("{t}={}", py_str(p)))
                .collect();
            out.push_str(&format!("  {} {}\n", ljust(k, 16), cells.join("  ")));
        }
    }
    out
}

fn show(c: &Ctx<'_>, target: &str, json: bool) -> String {
    let (ident, tools) = resolve(&c.data, target, c.opts.runner, &c.roots, c.home.as_deref());
    if json {
        return format!(
            "{}\n",
            dumps(&resolved_value(&ident, &tools), Some(1), true)
        );
    }
    let d = |v: &Option<String>| v.clone().unwrap_or_else(|| "-".to_owned());
    let mut out = format!(
        "target={target} project={} owner={} repo={} path={}\n",
        d(&ident.project),
        d(&ident.owner),
        d(&ident.repo),
        d(&ident.path)
    );
    for (t, (p, level, via)) in &tools {
        let via = via.as_ref().map_or_else(String::new, |v| format!(" ({v})"));
        out.push_str(&format!(
            "  {} {} {level}{via}\n",
            ljust(t, 7),
            ljust(p.as_deref().unwrap_or("-"), 12)
        ));
    }
    out
}

fn verb(
    c: &mut Ctx<'_>,
    index: usize,
    a: &Args,
    cmd: &[String],
    file: &Path,
) -> Result<(String, i32), ProfileError> {
    let home = c.home.clone();
    let home = home.as_deref();
    let value = |i: usize| a.values.get(i).cloned().flatten();
    match index {
        0 => Ok((list(c, a.flags[1]), 0)),
        1 => Ok((show(c, &pos(a, 0), a.flags[1]), 0)),
        2 => {
            let mut out = String::new();
            for (tool, prof) in c.picked(&pos(a, 0), value(1).as_deref()) {
                let (env, unset, _) = c.data.selector(&tool, &prof, home)?;
                unset
                    .iter()
                    .for_each(|k| out.push_str(&format!("unset {k}\n")));
                env.iter()
                    .for_each(|(k, v)| out.push_str(&format!("export {k}={}\n", shell_quote(v))));
            }
            Ok((out, 0))
        }
        3 => {
            let Some(first) = cmd.first() else {
                return Err(ProfileError::Usage(
                    "run needs a command after --".to_owned(),
                ));
            };
            let tool = value(1).or_else(|| c.data.tool_for_bin(first));
            let picked = c.picked(&pos(a, 0), tool.as_deref());
            let (env, argv) = c.data.apply(&picked, cmd, &c.opts.environ, home)?;
            match (c.opts.exec)(&argv[0], &argv, &env) {
                None => Ok((String::new(), 0)),
                Some(e) if e.kind() == std::io::ErrorKind::NotFound => Err(ProfileError::Usage(
                    format!("{} not found on PATH", argv[0]),
                )),
                Some(e) => Err(ProfileError::Os(e.to_string())),
            }
        }
        4 => {
            let rows = status(
                &c.data,
                value(1).as_deref(),
                c.opts.runner,
                &c.opts.environ,
                home,
            )?;
            if a.flags[2] {
                let list = PyValue::List(rows.iter().map(super::Row::value).collect());
                return Ok((format!("{}\n", dumps(&list, Some(1), true)), 0));
            }
            let out: String = rows
                .iter()
                .map(|r| {
                    format!(
                        "{} {} {} {}\n",
                        ljust(&r.tool, 7),
                        ljust(&r.profile, 12),
                        ljust(r.status, 9),
                        r.names.join(", ")
                    )
                })
                .collect();
            let code = i32::from(!rows.iter().all(|r| matches!(r.status, "ok" | "unchecked")));
            Ok((out, code))
        }
        5 => Ok((
            format!("{}\n", c.data.login_cmd(&pos(a, 0), &pos(a, 1), home)?),
            0,
        )),
        _ => {
            let mut out = String::new();
            match index {
                6 => {
                    let orgs: Vec<String> = value(2)
                        .unwrap_or_default()
                        .split(',')
                        .filter(|o| !o.is_empty())
                        .map(str::to_owned)
                        .collect();
                    c.data.add_profile(
                        &pos(a, 0),
                        &pos(a, 1),
                        &value(1).unwrap_or_default(),
                        &orgs,
                        &value(3).unwrap_or_default(),
                    )?;
                }
                7 => {
                    out = format!(
                        "removed; {} mapping(s) dropped\n",
                        c.data.remove_profile(&pos(a, 0), &pos(a, 1))?
                    )
                }
                8 | 9 => c.data.map_to(
                    if index == 8 { "projects" } else { "owners" },
                    &pos(a, 0),
                    &pos(a, 1),
                    &pos(a, 2),
                )?,
                _ => c.data.unmap(
                    if a.flags[1] { "owners" } else { "projects" },
                    &pos(a, 0),
                    &pos(a, 1),
                )?,
            }
            c.data.save(file)?;
            Ok((out, 0))
        }
    }
}

fn env_of(environ: &[(String, String)], k: &str) -> Option<String> {
    environ
        .iter()
        .find(|(n, _)| n == k)
        .map(|(_, v)| v.clone())
        .filter(|v| !v.is_empty())
}

/// The projects roots: `ARCHITECT_PROJECTS_ROOT`, else the checkout's config, else the default; `~` expanded.
fn roots(opts: &Options<'_>, home: Option<&str>) -> Result<Vec<PathBuf>, String> {
    let env = |k: &str| {
        opts.environ
            .iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.clone())
    };
    let root = match &opts.checkout {
        Some(c) => {
            crate::architect_config::load(c, &env)
                .map_err(|e| e.0)?
                .projects_root
        }
        None => env_of(&opts.environ, "ARCHITECT_PROJECTS_ROOT")
            .unwrap_or_else(|| crate::architect_config::DEFAULT_PROJECTS_ROOT.to_owned()),
    };
    Ok(vec![PathBuf::from(super::expand_user(&root, home))])
}

/// Why: `main()` of `cli-profile.py`; one body for the binary and the parity tests.
/// What: as the module doc says.
/// Test: `profiles_cli_matches_python_goldens`.
pub fn run(args: &[String], opts: &Options<'_>) -> Outcome {
    let (argv, tail) = match args.iter().position(|a| a == "--") {
        Some(i) => (&args[..i], &args[i + 1..]),
        None => (args, &[][..]),
    };
    let (cmd, top) = argparse_sub::parse_top(&CLI, argv, &|_, _, _| Ok(()));
    let (index, sub) = match cmd {
        Cmd::Run(i, a) => (i, a),
        Cmd::Help(text) => return outcome(text.to_owned(), String::new(), 0),
        Cmd::Error(e) => return outcome(String::new(), e, 2),
        Cmd::None => return outcome(String::new(), String::new(), 0),
    };
    let file = match (top.values.get(1).cloned().flatten(), &opts.checkout) {
        (Some(f), _) => PathBuf::from(f),
        (None, Some(c)) => c.join("local").join("cli-profiles.json"),
        (None, None) => return crate::writers::no_checkout(PROG, " (pass --file)"),
    };
    let home = opts
        .environ
        .iter()
        .find(|(k, _)| k == "HOME")
        .map(|(_, v)| v.clone());
    let fail = |e: ProfileError| match e {
        ProfileError::Usage(m) => outcome(String::new(), format!("cli-profile: {m}\n"), 2),
        ProfileError::Os(m) => outcome(String::new(), format!("{m}\n"), 1),
    };
    let data = match Profiles::load(&file) {
        Ok(d) => d,
        Err(e) => return fail(e),
    };
    let roots = match roots(opts, home.as_deref()) {
        Ok(r) => r,
        Err(e) => return outcome(String::new(), format!("cli-profile: {e}\n"), 1),
    };
    let mut ctx = Ctx {
        data,
        roots,
        home,
        opts,
    };
    match verb(&mut ctx, index, &sub, tail, &file) {
        Ok((out, code)) => outcome(out, String::new(), code),
        Err(e) => fail(e),
    }
}
