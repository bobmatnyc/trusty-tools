//! The `brief-id.py` command line over [`super`] (#12028 P1e).
//!
//! Why: four skills call `brief-id.py next | assign | find | list | check`;
//! the port is their drop-in once the replay gate passes.
//! What: [`run`] parses argv as the script's argparse does (a required
//! subcommand) and prints what `main()` prints: the next brief or request
//! id, `ID\tassigned` or `ID\tkept` and the path (a `ValueError` from
//! `assign` is its message alone, exit 1), the registry path of an id (`B`
//! and `MB` forms of one number match) and its `request:` / `brief:` link,
//! the registry rows (`\t-> ID` for a linked row), or the problems and their
//! count (exit 1 when any). Any other exception ends the run with its
//! traceback's last line on stderr and exit 1.
//! Test: the `brief-id` recordings in `tests/replay_writers.rs`,
//! `shipped_brief_id_assigns_in_the_working_directory`,
//! `assign_value_errors_print_the_message_alone`.

use std::path::Path;

use super::{
    Paths, allocate, allocate_request, assign_kind, check, field, id_like, number, read_registry,
};
use crate::Clock;
use crate::argparse::{HELP, Nargs, Opt, Pos};
use crate::argparse_sub::{self, Cli, Cmd, Sub};
use crate::pyjson_load::PyValue;
use crate::pyval::{get, py_str, truthy, type_name};
use crate::writers::{Outcome, outcome};

const fn plain(name: &'static str, usage: &'static str, help: &'static str) -> Sub {
    Sub {
        name,
        opts: &[HELP],
        pos: &[],
        usage,
        help,
    }
}

/// `--request`, a `store_true` flag of `next` and `assign`.
const REQUEST: Opt = Opt {
    long: "--request",
    short: None,
    value: false,
};

// #12294: the 2b2096bf06 freeze adds `next --request` and `assign --request --link ID`.
const NEXT_OPTS: [Opt; 2] = [HELP, REQUEST];

const ASSIGN_OPTS: [Opt; 4] = [
    HELP,
    Opt {
        long: "--project",
        short: None,
        value: true,
    },
    REQUEST,
    Opt {
        long: "--link",
        short: None,
        value: true,
    },
];

const ASSIGN_USAGE: &str =
    "usage: brief-id.py assign [-h] [--project PROJECT] [--request] [--link LINK]
                          path
";

const SUBS: [Sub; 5] = [
    Sub {
        name: "next",
        opts: &NEXT_OPTS,
        pos: &[],
        usage: "usage: brief-id.py next [-h] [--request]\n",
        help: "usage: brief-id.py next [-h] [--request]\n\noptions:\n  -h, --help  show this help message and exit\n  --request\n",
    },
    Sub {
        name: "assign",
        opts: &ASSIGN_OPTS,
        pos: &[Pos {
            name: "path",
            nargs: Nargs::One,
            choices: &[],
            required: true,
        }],
        usage: ASSIGN_USAGE,
        help: "usage: brief-id.py assign [-h] [--project PROJECT] [--request] [--link LINK]
                          path

positional arguments:
  path

options:
  -h, --help         show this help message and exit
  --project PROJECT
  --request          issue an MR request id instead of an MB brief id
  --link LINK        id of the other side (brief for a request, request for a
                     brief)
",
    },
    Sub {
        name: "find",
        opts: &[HELP],
        pos: &[Pos {
            name: "id",
            nargs: Nargs::One,
            choices: &[],
            required: true,
        }],
        usage: "usage: brief-id.py find [-h] id\n",
        help: "usage: brief-id.py find [-h] id\n\npositional arguments:\n  id\n\noptions:\n  -h, --help  show this help message and exit\n",
    },
    plain(
        "list",
        "usage: brief-id.py list [-h]\n",
        "usage: brief-id.py list [-h]\n\noptions:\n  -h, --help  show this help message and exit\n",
    ),
    plain(
        "check",
        "usage: brief-id.py check [-h]\n",
        "usage: brief-id.py check [-h]\n\noptions:\n  -h, --help  show this help message and exit\n",
    ),
];

const TOP_USAGE: &str = "usage: brief-id.py [-h] {next,assign,find,list,check} ...\n";

const CLI: Cli = Cli {
    prog: "brief-id.py",
    usage: TOP_USAGE,
    help: "usage: brief-id.py [-h] {next,assign,find,list,check} ...

brief-id.py: durable brief ids (brief MB + 4 base-34 digits, request MR + 4
base-34, never reused; old MB-hex and legacy B ids still read). Library:
scripts/brief_ids.py.

positional arguments:
  {next,assign,find,list,check}

options:
  -h, --help            show this help message and exit
",
    top: &[HELP],
    dest: "cmd",
    names: &["next", "assign", "find", "list", "check"],
    required: true,
    subs: &SUBS,
};

/// Runs the script's command line on `args`, with `REPO` at `paths.repo`.
///
/// Why: one body for the shipped binary and the replay entry point (D6a).
/// What: parse, then the subcommand; `clock` stamps a new registry row.
/// Test: the `brief-id` recordings in `tests/replay_writers.rs`.
pub fn run(args: &[String], paths: &Paths, cwd: &Path, clock: &dyn Clock) -> Outcome {
    let a = match argparse_sub::parse(&CLI, args, &|_, _, _| Ok(())) {
        Cmd::Run(i, a) => (i, a),
        Cmd::Help(text) => return outcome(text.into(), String::new(), 0),
        Cmd::Error(e) => return outcome(String::new(), e, 2),
        Cmd::None => return outcome(String::new(), String::new(), 0),
    };
    let one = |a: &crate::argparse::Args| {
        a.pos[0]
            .as_ref()
            .and_then(|v| v.first())
            .cloned()
            .unwrap_or_default()
    };
    let result = match a.0 {
        0 if a.1.flags[1] => allocate_request(paths).map(|id| (format!("{id}\n"), 0)),
        0 => allocate(paths).map(|id| (format!("{id}\n"), 0)),
        1 => {
            let path = one(&a.1);
            let project = a.1.values[1].clone().unwrap_or_else(|| "architect".into());
            let (request, link_to) = (a.1.flags[2], a.1.values[3].as_deref());
            match assign_kind(&path, &project, request, link_to, paths, cwd, clock) {
                Ok((id, created)) => {
                    let verb = if created { "assigned" } else { "kept" };
                    Ok((format!("{id}\t{verb}\t{path}\n"), 0))
                }
                // #12294: `brief-id.py:33-37` prints a caught ValueError as `str(e)`.
                Err(e) => return outcome(String::new(), format!("{}\n", value_error(&e)), 1),
            }
        }
        2 => return find(&one(&a.1), paths),
        3 => list(paths).map(|o| (o, 0)),
        _ => check(paths, cwd).map(|probs| {
            let mut o: String = probs.iter().map(|p| format!("{p}\n")).collect();
            o += &format!("{} problem(s)\n", probs.len());
            (o, i32::from(!probs.is_empty()))
        }),
    };
    match result {
        Ok((o, code)) => outcome(o, String::new(), code),
        Err(e) => outcome(String::new(), format!("{e}\n"), 1),
    }
}

/// The `ValueError` classes `except ValueError` catches, as the traceback names them.
const VALUE_ERRORS: [&str; 3] = [
    "ValueError",
    "json.decoder.JSONDecodeError",
    "UnicodeDecodeError",
];

/// What `print(e, file=sys.stderr)` prints for an `assign` error.
///
/// Why: the script catches `ValueError` (and its subclasses) from `assign`
/// and prints `str(e)`; any other exception still ends in a traceback.
/// What: `Class: message` with a `ValueError` class becomes `message`; any
/// other line is returned unchanged.
/// Test: `assign_value_errors_print_the_message_alone`.
// #12294: `assign_kind` and `LinkError::last_line` carry the `ValueError: ` prefix.
pub(crate) fn value_error(line: &str) -> &str {
    match line.split_once(": ") {
        Some((class, msg)) if VALUE_ERRORS.contains(&class) => msg,
        _ => line,
    }
}

/// `r0.get(k)` for `request` then `brief`: one `k: value` line per truthy link.
// #12294: `brief-id.py:46-49` prints the request / brief link after the path.
fn link_lines(r: &PyValue) -> String {
    ["request", "brief"]
        .iter()
        .filter_map(|k| get(r, k).filter(|v| truthy(v)).map(|v| (k, v)))
        .map(|(k, v)| format!("{k}: {}\n", py_str(v)))
        .collect()
}

/// `find`: the first registry row whose id equals the argument caselessly,
/// or (both being brief ids) has the same number, then its link lines.
fn find(want_raw: &str, paths: &Paths) -> Outcome {
    let fail = |e: String| outcome(String::new(), format!("{e}\n"), 1);
    let rows = match read_registry(&paths.registry()) {
        Ok(r) => r,
        Err(e) => return fail(e),
    };
    let want = want_raw.to_lowercase();
    let mut hit: Option<&PyValue> = None;
    for r in &rows {
        let id = match field(r, "id") {
            Ok(PyValue::Str(id)) => id,
            Ok(other) => {
                let t = type_name(other);
                return fail(format!(
                    "AttributeError: '{t}' object has no attribute 'lower'"
                ));
            }
            Err(e) => return fail(e),
        };
        let same = id.to_lowercase() == want;
        // #12294: the freeze reads `number(args.id)`, the id as typed; a bad id is a traceback.
        let by_number = !same
            && id_like(want_raw, false)
            && id_like(id, false)
            && match (number(id), number(want_raw)) {
                (Ok(x), Ok(y)) => x == y,
                (Err(e), _) | (_, Err(e)) => return fail(e),
            };
        if (same || by_number) && hit.is_none() {
            hit = Some(r);
        }
    }
    let Some(r) = hit else {
        return outcome(String::new(), format!("not found: {want_raw}\n"), 1);
    };
    let links = link_lines(r);
    match field(r, "path") {
        Ok(PyValue::Str(p)) if p.starts_with('/') => {
            outcome(format!("{p}\n{links}"), String::new(), 0)
        }
        Ok(PyValue::Str(p)) => {
            let repo = paths.repo.to_string_lossy();
            let sep = if repo.ends_with('/') { "" } else { "/" };
            outcome(format!("{repo}{sep}{p}\n{links}"), String::new(), 0)
        }
        Ok(other) => fail(format!(
            "TypeError: expected str, bytes or os.PathLike object, not {}",
            type_name(other)
        )),
        Err(e) => fail(e),
    }
}

/// `list`: one `id\tproject\tpath\ttitle` line per registry row, with
/// `\t-> ID` when the row records a `request` (else a `brief`) link.
fn list(paths: &Paths) -> Result<String, String> {
    let mut out = String::new();
    for r in read_registry(&paths.registry())? {
        let f = |k: &str| field(&r, k).map(py_str);
        // #12294: `r.get('request') or r.get('brief')`, the first truthy one.
        let link = ["request", "brief"]
            .iter()
            .find_map(|k| get(&r, k).filter(|v| truthy(v)))
            .map_or_else(String::new, |v| format!("\t-> {}", py_str(v)));
        out += &format!(
            "{}\t{}\t{}\t{}{link}\n",
            f("id")?,
            f("project")?,
            f("path")?,
            f("title")?
        );
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::value_error;

    #[test]
    fn assign_value_errors_print_the_message_alone() {
        assert_eq!(
            value_error("ValueError: not in registry: MB0zzz"),
            "not in registry: MB0zzz"
        );
        assert_eq!(
            value_error("json.decoder.JSONDecodeError: Expecting value: line 1 column 1 (char 0)"),
            "Expecting value: line 1 column 1 (char 0)"
        );
        let os = "FileNotFoundError: [Errno 2] No such file or directory: 'x.md'";
        assert_eq!(value_error(os), os);
        assert_eq!(
            value_error("RuntimeError: brief ids exhausted; ids never wrap"),
            "RuntimeError: brief ids exhausted; ids never wrap"
        );
    }
}
