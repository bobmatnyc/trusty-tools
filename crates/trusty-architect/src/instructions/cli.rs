//! `instructions.py`'s command line: global `--root` / `--dir`, one verb, its options (#12283).
//!
//! Why: the Architect's skills call the script by verb; the port answers
//! the same verbs with the same output and exit codes (0 ok, 1 not found or
//! findings, 2 refused or invalid, 3 version conflict).
//! What: [`run`] parses argv, builds the [`Ctx`] and dispatches. JSON writes
//! answer one `json.dumps` line, reads answer text. A bad command line
//! prints `instructions: error: <what>` and exits 2 (the prototype prints
//! argparse's usage text, not reproduced).
//! Test: `instructions_steps_match_python_goldens`, `instructions_cli_refuses_a_bad_command_line`.

use std::io::Read;

use super::{
    Ctx, InstructionsError, Options, Outcome, R, action, amend, intake, read, record, refuse,
};
use crate::pyjson_load::{PyValue, loads};
use crate::pyval::dumps;

/// One verb's parsed arguments.
#[derive(Default)]
struct Args {
    pos: Vec<String>,
    vals: Vec<(String, String)>,
    flags: Vec<String>,
}

impl Args {
    fn val(&self, k: &str) -> Option<&str> {
        self.vals
            .iter()
            .rev()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.as_str())
    }
    fn flag(&self, k: &str) -> bool {
        self.flags.iter().any(|f| f == k)
    }
    fn pos(&self, i: usize) -> &str {
        self.pos.get(i).map_or("", String::as_str)
    }
}

type Names = &'static [&'static str];

/// (positional count, value options, flags, required options).
type Shape = (std::ops::RangeInclusive<usize>, Names, Names, Names);

/// The [`Shape`] of each verb.
fn shape(verb: &str) -> Option<Shape> {
    Some(match verb {
        "next" | "intake" => (0..=0, &[], &[], &[]),
        "create" => (0..=0, &["--json"], &["--dry-run"], &["--json"]),
        "amend" | "supersede" => (1..=1, &["--json"], &[], &["--json"]),
        "reclassify" => (
            1..=1,
            &["--task-ref", "--note"],
            &[],
            &["--task-ref", "--note"],
        ),
        "show" | "verify" => (1..=1, &[], &[], &[]),
        "digest" => (0..=0, &["--scope", "--max-tokens"], &[], &[]),
        "check" => (0..=0, &[], &["--write"], &[]),
        "apply-action" => (1..=1, &["--text", "--reply"], &[], &[]),
        "adr-link" => (2..=2, &["--project"], &[], &[]),
        "dispose" => (
            0..=usize::MAX,
            &["--through", "--note", "--as", "--q", "--d", "--t"],
            &[],
            &[],
        ),
        "migrate" => (0..=0, &["--limit"], &["--dry-run"], &[]),
        _ => return None,
    })
}

fn parse(args: &[String]) -> Result<(Option<String>, Option<String>, String, Args), String> {
    let (mut root, mut dir, mut i) = (None, None, 0);
    while let Some(a) = args.get(i).filter(|a| a.starts_with("--")) {
        let (name, inline) = a
            .split_once('=')
            .map_or((a.as_str(), None), |(n, v)| (n, Some(v.to_owned())));
        let slot = match name {
            "--root" => &mut root,
            "--dir" => &mut dir,
            _ => return Err(format!("unrecognized arguments: {a}")),
        };
        let v = match inline {
            Some(v) => v,
            None => {
                i += 1;
                args.get(i)
                    .cloned()
                    .ok_or_else(|| format!("argument {name}: expected one argument"))?
            }
        };
        *slot = Some(v);
        i += 1;
    }
    let verb = args
        .get(i)
        .cloned()
        .ok_or("the following arguments are required: verb")?;
    let (npos, vals, flags, required) =
        shape(&verb).ok_or_else(|| format!("argument verb: invalid choice: '{verb}'"))?;
    let mut out = Args::default();
    let mut rest = args[i + 1..].iter();
    while let Some(a) = rest.next() {
        let (name, inline) = a
            .split_once('=')
            .map_or((a.as_str(), None), |(n, v)| (n, Some(v.to_owned())));
        if vals.contains(&name) {
            let v = match inline {
                Some(v) => v,
                None => rest
                    .next()
                    .cloned()
                    .ok_or_else(|| format!("argument {name}: expected one argument"))?,
            };
            out.vals.push((name.to_owned(), v));
        } else if flags.contains(&a.as_str()) {
            out.flags.push(a.clone());
        } else if a.starts_with("--") && a.len() > 2 {
            return Err(format!("unrecognized arguments: {a}"));
        } else {
            out.pos.push(a.clone());
        }
    }
    if !npos.contains(&out.pos.len()) {
        return Err(format!(
            "{verb}: expected {npos:?} positional arguments, got {}",
            out.pos.len()
        ));
    }
    if let Some(r) = required.iter().find(|r| out.val(r).is_none()) {
        return Err(format!("the following arguments are required: {r}"));
    }
    if let Some(c) = out
        .val("--as")
        .filter(|c| !["qa", "decision", "task", "throwaway"].contains(c))
    {
        return Err(format!(
            "argument --as: invalid choice: '{c}' (choose from qa, decision, task, throwaway)"
        ));
    }
    Ok((root, dir, verb, out))
}

/// `load_json(arg)`: stdin for `-`, inline JSON, else a file path.
fn load_json(arg: &str, stdin: &mut dyn Read) -> R<PyValue> {
    let mut body = if arg == "-" {
        let mut b = String::new();
        stdin
            .read_to_string(&mut b)
            .map_err(|e| InstructionsError::Refused(format!("cannot read stdin: {e}")))?;
        b
    } else {
        arg.to_owned()
    };
    let t = body.trim_start_matches(crate::pystr::is_space);
    if !(t.starts_with('{') || t.starts_with('[')) {
        body = std::fs::read_to_string(arg)
            .map_err(|e| crate::dashboard::store::py::PyStoreError::os(arg, &e))?;
    }
    loads(&body).or_else(|e| refuse(format!("invalid JSON: {}", e.py_str())))
}

fn json(v: &PyValue) -> String {
    dumps(v, None, false)
}

fn dispatch(ctx: &Ctx, verb: &str, a: &Args, stdin: &mut dyn Read) -> R<(String, i32)> {
    let ok = |s: String| Ok((s, 0));
    let found = |finds: Vec<String>, clean: String| {
        let code = i32::from(!finds.is_empty());
        Ok((
            if finds.is_empty() {
                clean
            } else {
                finds.join("\n")
            },
            code,
        ))
    };
    match verb {
        "next" => ok(record::next_code(ctx)?),
        "create" => ok(json(&record::create(
            ctx,
            &load_json(a.val("--json").unwrap_or(""), stdin)?,
            a.flag("--dry-run"),
        )?)),
        "amend" => ok(json(&amend::amend(
            ctx,
            a.pos(0),
            &load_json(a.val("--json").unwrap_or(""), stdin)?,
        )?)),
        "supersede" => ok(json(&amend::supersede(
            ctx,
            a.pos(0),
            &load_json(a.val("--json").unwrap_or(""), stdin)?,
        )?)),
        "reclassify" => ok(json(&amend::reclassify(
            ctx,
            a.pos(0),
            a.val("--task-ref").unwrap_or(""),
            a.val("--note").unwrap_or(""),
        )?)),
        "show" => ok(read::show(ctx, a.pos(0))?),
        "digest" => {
            let max = match a.val("--max-tokens") {
                None => 2000,
                Some(v) => v.parse().or_else(|_| {
                    refuse(format!("argument --max-tokens: invalid int value: '{v}'"))
                })?,
            };
            ok(read::digest(
                ctx,
                a.val("--scope").filter(|v| !v.is_empty()),
                max,
            )?)
        }
        "verify" => {
            let doc = ctx.get(a.pos(0))?;
            let (finds, _) = read::verify_doc(ctx, a.pos(0), &doc.data);
            found(
                finds,
                format!("{}: every source verified or relayed", a.pos(0)),
            )
        }
        "check" => found(
            read::check(ctx, a.flag("--write"))?,
            "instructions: no findings".into(),
        ),
        "intake" => intake::report(ctx),
        "dispose" => {
            let cite = ["--q", "--d", "--t"]
                .iter()
                .filter_map(|k| a.val(k))
                .find(|v| !v.is_empty())
                .unwrap_or("");
            let n = intake::dispose(
                ctx,
                &a.pos,
                a.val("--through"),
                a.val("--note").unwrap_or(""),
                a.val("--as"),
                cite,
            )?;
            ok(format!("{{\"disposed\": {n}}}"))
        }
        "apply-action" => ok(json(&action::apply_action(
            ctx,
            a.pos(0),
            a.val("--text"),
            a.val("--reply"),
        )?)),
        "adr-link" => ok(json(&action::adr_link(
            ctx,
            a.pos(0),
            a.pos(1),
            a.val("--project").unwrap_or(""),
        )?)),
        // #12283: the one-off pilot backfill has no caller and is not ported.
        _ => refuse("migrate is not ported (the pilot backfill ran once); use the prototype"),
    }
}

/// Why: the drop-in for `python3 scripts/instructions.py ...`.
/// What: parse, build the context, run the verb; stdout, stderr and the exit code.
/// Test: `instructions_steps_match_python_goldens`, `instructions_cli_refuses_a_bad_command_line`.
pub fn run(args: &[String], stdin: &mut dyn Read, o: &Options<'_>) -> Outcome {
    let fail = |stderr: String, code| Outcome {
        stdout: String::new(),
        stderr,
        code,
    };
    let (root, dir, verb, a) = match parse(args) {
        Ok(p) => p,
        Err(e) => return fail(format!("instructions: error: {e}\n"), 2),
    };
    let result = Ctx::new(o, root.as_deref(), dir.as_deref())
        .and_then(|ctx| dispatch(&ctx, &verb, &a, stdin));
    match result {
        Ok((out, code)) => Outcome {
            stdout: format!("{out}\n"),
            stderr: String::new(),
            code,
        },
        Err(e) => fail(format!("instructions: {e}\n"), e.code()),
    }
}
