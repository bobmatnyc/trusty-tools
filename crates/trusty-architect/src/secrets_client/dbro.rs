//! `db-ro.py`: a read-only Postgres query whose credential never reaches the
//! caller (#12295 W3f-1).
//!
//! Why: the Architect checks a project database without reading its secret
//! (the script's brief); the port is the drop-in for its command line.
//! What: [`run`] parses argv as the script's `argparse` does (everything
//! after the first `--` is `exec`'s command), refuses a bad statement or
//! env-var name before any source is read, reads the connection string
//! ([`super::dbro_source`]), and runs one verb. `query` sends
//! `BEGIN READ ONLY; SET LOCAL statement_timeout; <stmt>; ROLLBACK` to
//! `psql --csv` with the credential only in `PG*` variables and
//! `default_transaction_read_only=on` in `PGOPTIONS`, so the server refuses
//! a write even if the guard missed one. `whereis` opens no connection.
//! `exec` proves read-only with `SHOW default_transaction_read_only` first,
//! then runs the child with the read-only URL in one env var. Every
//! captured byte is scrubbed of the URL, its credentials and the password.
//! A refusal prints `db-ro: <text>`, exit 2.
//!
//! Departures (`// #12295` at each site): the `secrets` source runs
//! `ARCHITECT_SECRET_CMD` instead of the Keychain (SECURITY, see
//! [`super`]); an OS error other than not-found, and a `neonctl` list of an
//! unexpected shape, refuse with exit 2 where the script raised a traceback
//! (exit 1). Known gap: a `--limit` / `--timeout` past `i64` is a usage
//! error (Python's `int` is unbounded).
//! Test: `dbro_goldens_replay_against_the_port`, `dbro_cli_goldens_replay`,
//! `tests/dbro_fail_closed.rs`.

use std::path::Path;
use std::time::Duration;

use super::dbro_guard::{check_env_name, check_statement, csv_rows};
use super::dbro_source::{read_source, run as run_proc, whereis};
use super::dbro_url::{
    Parts, RO_OPTION, STATEMENT_TIMEOUT_MS, child_env, exec_url, parse_url, quote, scrub,
    secret_values,
};
use super::{Call, Options, Reply};
use crate::argparse::{HELP, Nargs, Opt, Parsed, Pos, error, invalid_choice, parse_known_required};
use crate::poller::pyfmt::py_int;
use crate::pyjson_load::PyValue;
use crate::pystr::{py_repr, strip};
use crate::spec_drift::Outcome;

/// A refusal or client failure: fixed text, key names and endpoint ids only.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct DbRoError(pub String);

impl DbRoError {
    pub(crate) fn new(m: &str) -> Self {
        Self(m.to_owned())
    }
}

const PROG: &str = "db-ro.py";
const DEFAULT_LIMIT: i64 = 200;
const EXEC_TIMEOUT_S: i64 = 600;
const SOURCES: [&str; 3] = ["neon", "secrets", "vercel"];
const USAGE: &str = "usage: db-ro.py [-h] --source {neon,secrets,vercel}
                [--project-path PROJECT_PATH] [--key KEY] [--env ENV]
                [--git-branch GIT_BRANCH] [--neon-project NEON_PROJECT]
                [--neon-profile NEON_PROFILE] [--branch BRANCH] [--role ROLE]
                [--database DATABASE] [--limit LIMIT] [--json]
                [--env-var ENV_VAR] [--cwd CWD] [--timeout TIMEOUT]
                {whereis,query,exec} [sql]
";
const HELP_BODY: &str = "
Read-only Postgres query; the credential never reaches the caller.

positional arguments:
  {whereis,query,exec}
  sql

options:
  -h, --help            show this help message and exit
  --source {neon,secrets,vercel}
  --project-path PROJECT_PATH
  --key KEY
  --env ENV
  --git-branch GIT_BRANCH
                        vercel source: pass --git-branch to `vercel env pull`
                        (branch-scoped Preview values)
  --neon-project NEON_PROJECT
  --neon-profile NEON_PROFILE
  --branch BRANCH
  --role ROLE
  --database DATABASE
  --limit LIMIT
  --json
  --env-var ENV_VAR
  --cwd CWD
  --timeout TIMEOUT
";

const fn val(long: &'static str) -> Opt {
    Opt {
        long,
        short: None,
        value: true,
    }
}

const OPTS: [Opt; 16] = [
    HELP,
    val("--source"),
    val("--project-path"),
    val("--key"),
    val("--env"),
    val("--git-branch"),
    val("--neon-project"),
    val("--neon-profile"),
    val("--branch"),
    val("--role"),
    val("--database"),
    val("--limit"),
    Opt {
        long: "--json",
        short: None,
        value: false,
    },
    val("--env-var"),
    val("--cwd"),
    val("--timeout"),
];
const POS: [Pos; 2] = [
    Pos {
        name: "verb",
        nargs: Nargs::One,
        choices: &["whereis", "query", "exec"],
        required: true,
    },
    Pos {
        name: "sql",
        nargs: Nargs::Optional,
        choices: &[],
        required: false,
    },
];

/// The parsed command line (`argparse.Namespace`).
pub(crate) struct A {
    pub(crate) verb: String,
    pub(crate) sql: String,
    pub(crate) source: String,
    pub(crate) project_path: String,
    pub(crate) key: String,
    pub(crate) env: String,
    pub(crate) git_branch: Option<String>,
    pub(crate) neon_project: Option<String>,
    pub(crate) neon_profile: Option<String>,
    pub(crate) branch: Option<String>,
    pub(crate) role: Option<String>,
    pub(crate) database: Option<String>,
    pub(crate) limit: i64,
    pub(crate) json: bool,
    pub(crate) env_var: Option<String>,
    pub(crate) cwd: Option<String>,
    pub(crate) timeout: i64,
}

fn parse(argv: &[String], opts: &Options<'_>) -> Result<A, Outcome> {
    let check = |i: usize, v: &str| match i {
        1 if !SOURCES.contains(&v) => Err(invalid_choice("--source", v, &SOURCES)),
        11 | 15 if py_int(v).is_none() => Err(format!(
            "argument {}: invalid int value: {}",
            OPTS[i].long,
            py_repr(v)
        )),
        _ => Ok(()),
    };
    let a = match parse_known_required(argv, &OPTS, &POS, &[1], &check) {
        Parsed::Run(a) if !a.extras.is_empty() => {
            let msg = format!("unrecognized arguments: {}", a.extras.join(" "));
            return Err(done(String::new(), error(USAGE, PROG, &msg), 2));
        }
        Parsed::Run(a) => a,
        Parsed::Help => return Err(done(format!("{USAGE}{HELP_BODY}"), String::new(), 0)),
        Parsed::Error(e) => return Err(done(String::new(), error(USAGE, PROG, &e), 2)),
    };
    let v = |i: usize| a.values[i].clone();
    let first = |i: usize| a.pos[i].as_ref().and_then(|p| p.first().cloned());
    let int = |i: usize, d: i64| v(i).and_then(|x| py_int(&x)).unwrap_or(d);
    Ok(A {
        verb: first(0).unwrap_or_default(),
        sql: first(1).unwrap_or_default(),
        source: v(1).unwrap_or_default(),
        project_path: v(2).unwrap_or_else(|| opts.cwd.to_string_lossy().into_owned()),
        key: v(3).unwrap_or_default(),
        env: v(4).unwrap_or_else(|| "production".to_owned()),
        git_branch: v(5),
        neon_project: v(6),
        neon_profile: v(7),
        branch: v(8),
        role: v(9),
        database: v(10),
        limit: int(11, DEFAULT_LIMIT),
        json: a.flags[12],
        env_var: v(13),
        cwd: v(14),
        timeout: int(15, EXEC_TIMEOUT_S),
    })
}

fn done(stdout: String, stderr: String, code: i32) -> Outcome {
    Outcome {
        stdout,
        stderr,
        code,
    }
}

fn last_line(err: &str) -> String {
    let lines: Vec<&str> = crate::pystr::splitlines(err)
        .into_iter()
        .map(strip)
        .filter(|l| !l.is_empty())
        .collect();
    lines
        .last()
        .map_or_else(|| "no output".to_owned(), |l| l.chars().take(300).collect())
}

/// Columns, rows (at most `limit`) and whether more were cut.
type Rows = (Vec<String>, Vec<Vec<String>>, bool);

fn run_query(url: &str, sql: &str, limit: usize, opts: &Options<'_>) -> Result<Rows, DbRoError> {
    let stmt = check_statement(sql)?;
    let parts = parse_url(url)?;
    let script = format!(
        "BEGIN READ ONLY;\nSET LOCAL statement_timeout = {STATEMENT_TIMEOUT_MS};\n{stmt};\nROLLBACK;\n"
    );
    let argv: Vec<String> = [
        "psql",
        "-X",
        "-q",
        "--csv",
        "-v",
        "ON_ERROR_STOP=1",
        "-f",
        "-",
    ]
    .map(str::to_owned)
    .to_vec();
    let vals = secret_values(url, &parts);
    let env = child_env(&parts, &opts.environ);
    let (code, out, err) = run_proc(opts, &argv, None, &env, Some(&script))?;
    let (out, err) = (scrub(&out, &vals), scrub(&err, &vals));
    if code != 0 {
        return Err(DbRoError(format!("psql failed: {}", last_line(&err))));
    }
    let mut recs = csv_rows(&out);
    if recs.is_empty() {
        return Ok((Vec::new(), Vec::new(), false));
    }
    let cols = recs.remove(0);
    let more = recs.len() > limit;
    recs.truncate(limit);
    Ok((cols, recs, more))
}

/// `verify_read_only`: one `psql` connection must `SHOW` the option `on`.
fn verify_read_only(ro_url: &str, opts: &Options<'_>) -> Result<(), DbRoError> {
    let parts = parse_url(ro_url)?;
    let mut env = child_env(&parts, &opts.environ);
    for (k, v) in &mut env {
        if k == "PGOPTIONS" {
            RO_OPTION.clone_into(v);
        }
    }
    let argv: Vec<String> = [
        "psql",
        "-X",
        "-q",
        "-At",
        "-c",
        "SHOW default_transaction_read_only",
    ]
    .map(str::to_owned)
    .to_vec();
    let (code, out, err) = run_proc(opts, &argv, None, &env, Some(""))?;
    if code != 0 {
        let err = scrub(&err, &secret_values(ro_url, &parts));
        return Err(DbRoError(format!(
            "read-only check failed to connect: {}",
            last_line(&err)
        )));
    }
    if strip(&out).to_lowercase() != "on" {
        return Err(DbRoError::new(
            "refused: default_transaction_read_only is not 'on' for this connection",
        ));
    }
    Ok(())
}

fn run_exec(url: &str, a: &A, cmd: &[String], opts: &Options<'_>) -> Result<Outcome, DbRoError> {
    check_env_name(a.env_var.as_deref())?;
    let Some(first) = cmd.first() else {
        return Err(DbRoError::new("exec needs a command after --"));
    };
    let cwd = opts.cwd.join(a.cwd.as_deref().unwrap_or_default());
    if !cwd.is_dir() {
        return Err(DbRoError::new("--cwd is not a directory"));
    }
    let ro_url = exec_url(url)?;
    verify_read_only(&ro_url, opts)?;
    let parts: Parts = parse_url(url)?;
    let mut vals = secret_values(url, &parts);
    vals.extend(secret_values(&ro_url, &parts));
    vals.push(quote(&parts.password));
    let name = a.env_var.clone().unwrap_or_default();
    let mut env: Vec<(String, String)> = opts
        .environ
        .iter()
        .filter(|(k, _)| *k != name)
        .cloned()
        .collect();
    env.push((name, ro_url));
    let timeout = u64::try_from(a.timeout).unwrap_or(0);
    let call = Call {
        argv: cmd,
        cwd: Some(Path::new(&cwd)),
        env: &env,
        input: None,
        null_stdin: false,
        group: false,
        timeout: Duration::from_secs(timeout),
    };
    match opts.proc.run(&call) {
        Reply::Done {
            code,
            stdout,
            stderr,
        } => {
            let rc = if code >= 0 { code } else { 128 - code };
            Ok(done(scrub(&stdout, &vals), scrub(&stderr, &vals), rc))
        }
        Reply::NotFound => Err(DbRoError(format!("{first} not found"))),
        Reply::TimedOut { .. } => Err(DbRoError(format!(
            "{first} timed out after {} s",
            a.timeout
        ))),
        // #12295: an OSError other than not-found refuses; the script raised a traceback.
        Reply::Failed(_) | Reply::NotExecutable => {
            Err(DbRoError(format!("{first} could not start")))
        }
    }
}

fn header(a: &A, p: &Parts) -> String {
    let key = if a.key.is_empty() { "-" } else { &a.key };
    let ep = p.endpoint.as_deref().unwrap_or("-");
    format!(
        "# source={} key={key} endpoint={ep} database={} role={}",
        a.source, p.database, p.user
    )
}

fn json_rows(cols: &[String], rows: &[Vec<String>]) -> PyValue {
    let objs = rows
        .iter()
        .map(|r| {
            let mut d: Vec<(String, PyValue)> = Vec::new();
            for (c, v) in cols.iter().zip(r) {
                match d.iter_mut().find(|(k, _)| k == c) {
                    Some(slot) => slot.1 = PyValue::Str(v.clone()),
                    None => d.push((c.clone(), PyValue::Str(v.clone()))),
                }
            }
            PyValue::Dict(d)
        })
        .collect();
    PyValue::List(objs)
}

fn verb(
    a: &A,
    cmd: &[String],
    opts: &Options<'_>,
    out: &mut String,
    err: &mut String,
) -> Result<i32, DbRoError> {
    if a.verb == "query" {
        check_statement(&a.sql)?;
    }
    if a.verb == "exec" {
        check_env_name(a.env_var.as_deref())?;
        if a.cwd.as_deref().is_none_or(str::is_empty) || cmd.is_empty() {
            return Err(DbRoError::new(
                "exec needs --cwd DIR and a command after --",
            ));
        }
    }
    let url = read_source(a, opts)?;
    let parts = parse_url(&url)?;
    if a.verb == "exec" {
        err.push_str(&header(a, &parts));
        err.push('\n');
        let o = run_exec(&url, a, cmd, opts)?;
        out.push_str(&o.stdout);
        err.push_str(&o.stderr);
        return Ok(o.code);
    }
    out.push_str(&header(a, &parts));
    out.push('\n');
    if a.verb == "whereis" {
        out.push_str(&crate::pyval::dumps(
            &whereis(&url, a, opts)?,
            Some(1),
            true,
        ));
        out.push('\n');
        return Ok(0);
    }
    let limit = usize::try_from(a.limit.max(1)).unwrap_or(usize::MAX);
    let (cols, rows, more) = run_query(&url, &a.sql, limit, opts)?;
    if a.json {
        out.push_str(&crate::pyval::dumps(
            &json_rows(&cols, &rows),
            Some(1),
            true,
        ));
        out.push('\n');
    } else {
        let head = (!cols.is_empty()).then_some(&cols);
        for r in head.into_iter().chain(rows.iter()) {
            out.push_str(&r.join("\t"));
            out.push('\n');
        }
    }
    if more {
        out.push_str(&format!("# truncated at {} rows\n", a.limit));
    }
    Ok(0)
}

/// Why: `main()` of `db-ro.py`; one body for the binary and the tests.
/// What: as the module doc says.
/// Test: `dbro_goldens_replay_against_the_port`, `dbro_cli_goldens_replay`.
pub fn run(args: &[String], opts: &Options<'_>) -> Outcome {
    let (argv, cmd) = match args.iter().position(|a| a == "--") {
        Some(i) => (&args[..i], &args[i + 1..]),
        None => (args, &[][..]),
    };
    let a = match parse(argv, opts) {
        Ok(a) => a,
        Err(o) => return o,
    };
    let (mut out, mut err) = (String::new(), String::new());
    match verb(&a, cmd, opts, &mut out, &mut err) {
        Ok(code) => done(out, err, code),
        Err(e) => {
            err.push_str(&format!("db-ro: {e}\n"));
            done(out, err, 2)
        }
    }
}
