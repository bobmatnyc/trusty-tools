//! `trusty-architect-tasks task-ingest`: `task_ingest.py main` (#12292).
//!
//! Why: split from [`super::cli`] to keep each file under the 500-SLOC cap.
//! What: `--hook` (reads the Stop payload, starts `task-ingest --path ...`
//! detached, prints nothing, exits 0), `--path P [P..]`, `--sweep [--days
//! N]`, `--backfill [DAYS]`, `--backfill-usage [DAYS]`, `--reattribute DAYS`,
//! `--stats`, `--db` (the trial `tasks.db` only), `--projects`. The store is
//! the trial store's; the resolver reads the live dashboard store, IL
//! ledgers and tm sessions read-only. A failure prints
//! `task_ingest: <error>` and exits 0 for `--hook`, `--path` and `--sweep`
//! (background callers), else 1. A sweep goes past a file that fails,
//! prints `task_ingest: <path>: <error>` for it and exits 1 (#12292).
//! `--sweep` and `--backfill` write progress to stderr as they read: the
//! fresh file count, then `task_ingest: sweep N/M files, K rows, Xs` every
//! 50 files or 5 s (#12497); stdout does not change.
//! Test: `cli_writes_only_under_the_shadow_dir`, `cli_refuses_a_live_db`,
//! `cli_sweep_reports_a_failing_file_and_ingests_the_rest`,
//! `cli_sweep_prints_progress_on_stderr_only`.
// #12292: W3d1, the task_ingest entry point.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;

use super::cli::{CLAUDE_CONFIG_REL, Deps, config_base, shadow_db, usage_error, value};
use super::dash_ctx::{Ctx, DashDocs, enc, tm_workspaces};
use super::ingest::{HORIZON_DAYS, Ingest};
use super::ingest_db::{Db, Lock};
use super::resolve::Resolver;
use super::shadow::ShadowRoot;
use crate::dashboard::store::Format;
use crate::pyjson_load::{PyInt, PyValue};
use crate::tasks::store_read::list_docs;
use crate::tasks::timeline::{Timeline, repo_datg_dirs};
use crate::writers::{Outcome, outcome};

const USAGE: &str = "usage: task_ingest.py [-h] [--hook] [--path PATH [PATH ...]] [--sweep] [--backfill [BACKFILL]] [--backfill-usage [BACKFILL_USAGE]] [--reattribute REATTRIBUTE] [--stats] [--days DAYS] [--db DB] [--projects PROJECTS]";

/// The parsed command line.
#[derive(Debug, Default)]
struct Args {
    hook: bool,
    path: Vec<String>,
    sweep: bool,
    backfill: Option<i64>,
    backfill_usage: Option<i64>,
    reattribute: Option<i64>,
    stats: bool,
    days: i64,
    db: Option<String>,
    projects: Option<String>,
}

fn int(opt: &str, v: &str) -> Result<i64, String> {
    v.trim()
        .parse()
        .map_err(|_| format!("argument {opt}: invalid int value: '{v}'"))
}

/// An optional `nargs="?"` value: the next argument unless it is an option.
fn optional(args: &[String], i: &mut usize, opt: &str) -> Result<i64, String> {
    if let Some(v) = args[*i].strip_prefix(&format!("{opt}=")) {
        return int(opt, v);
    }
    match args.get(*i + 1) {
        Some(v) if !v.starts_with('-') || v.parse::<i64>().is_ok() => {
            *i += 1;
            int(opt, v)
        }
        _ => Ok(HORIZON_DAYS),
    }
}

fn parse(args: &[String]) -> Result<Option<Args>, String> {
    let mut a = Args {
        days: 2,
        ..Args::default()
    };
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "-h" | "--help" => return Ok(None),
            "--hook" => a.hook = true,
            "--sweep" => a.sweep = true,
            "--stats" => a.stats = true,
            "--path" => {
                let n = args[i + 1..]
                    .iter()
                    .take_while(|v| !v.starts_with('-'))
                    .count();
                if n == 0 {
                    return Err("argument --path: expected at least one argument".into());
                }
                a.path = args[i + 1..=i + n].to_vec();
                i += n;
            }
            _ if arg == "--backfill" || arg.starts_with("--backfill=") => {
                a.backfill = Some(optional(args, &mut i, "--backfill")?);
            }
            _ if arg == "--backfill-usage" || arg.starts_with("--backfill-usage=") => {
                a.backfill_usage = Some(optional(args, &mut i, "--backfill-usage")?);
            }
            _ => {
                let mut hit = false;
                for opt in ["--reattribute", "--days", "--db", "--projects"] {
                    if let Some(v) = value(args, &mut i, opt) {
                        let v = v?;
                        match opt {
                            "--reattribute" => a.reattribute = Some(int(opt, &v)?),
                            "--days" => a.days = int(opt, &v)?,
                            "--db" => a.db = Some(v),
                            _ => a.projects = Some(v),
                        }
                        hit = true;
                        break;
                    }
                }
                if !hit {
                    return Err(format!("unrecognized arguments: {}", args[i..].join(" ")));
                }
            }
        }
        i += 1;
    }
    Ok(Some(a))
}

/// Why: `task_ingest.py main(argv)` plus its `__main__` exit rule.
/// What: see the module doc.
/// Test: `cli_writes_only_under_the_shadow_dir`.
pub(crate) fn run(
    args: &[String],
    checkout: &Path,
    shadow: &ShadowRoot,
    deps: &mut Deps<'_>,
) -> Outcome {
    let a = match parse(args) {
        Ok(Some(a)) => a,
        Ok(None) => return outcome(format!("{USAGE}\n"), String::new(), 0),
        Err(e) => return usage_error(USAGE, "task_ingest.py", &e),
    };
    if a.hook {
        return hook(deps);
    }
    if let Err(e) = shadow_db(shadow, a.db.as_deref()) {
        return outcome(String::new(), format!("{e}\n"), 2);
    }
    let background = !a.path.is_empty() || a.sweep;
    match main(&a, checkout, shadow, deps) {
        Ok((out, failed)) if failed.is_empty() => outcome(out, String::new(), 0),
        // #12292: a sweep that skipped a failing file still exits non-zero.
        Ok((out, failed)) => {
            let err: String = failed
                .iter()
                .map(|(p, e)| format!("task_ingest: {}: {e}\n", p.display()))
                .collect();
            outcome(out, err, 1)
        }
        Err(e) => outcome(
            String::new(),
            format!("task_ingest: {e}\n"),
            if background { 0 } else { 1 },
        ),
    }
}

/// `run_hook(stdin)`: never fails, never prints.
fn hook(deps: &mut Deps<'_>) -> Outcome {
    let mut text = String::new();
    let _ = deps.stdin.read_to_string(&mut text);
    let d: Value =
        serde_json::from_str(if text.is_empty() { "{}" } else { &text }).unwrap_or(Value::Null);
    let paths: Vec<&str> = ["transcript_path", "agent_transcript_path"]
        .iter()
        .filter_map(|k| d.get(*k).and_then(Value::as_str))
        .filter(|p| p.ends_with(".jsonl"))
        .collect();
    if let (false, Some(exe)) = (paths.is_empty(), deps.exe.as_ref()) {
        use std::os::unix::process::CommandExt as _;
        use std::process::{Command, Stdio};
        let _ = Command::new(exe)
            .args(["task-ingest", "--path"])
            .args(&paths)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn();
    }
    outcome(String::new(), String::new(), 0)
}

/// The run's stdout, and the files a sweep could not ingest.
type Ran = (String, Vec<(PathBuf, String)>);

fn main(a: &Args, checkout: &Path, shadow: &ShadowRoot, deps: &Deps<'_>) -> Result<Ran, String> {
    let db = Db::connect(shadow)?;
    if a.stats {
        return Ingest::stats(&db).map(|s| (format!("{s}\n"), Vec::new()));
    }
    let patient = a.backfill.is_some() || a.reattribute.is_some() || a.backfill_usage.is_some();
    let wait = Duration::from_secs(if patient { 600 } else { 2 });
    let lock_path = PathBuf::from(format!("{}.lock", db.path().display()));
    let Some(_lock) = Lock::acquire(&lock_path, wait)? else {
        return Ok((String::new(), Vec::new())); // another ingest runs; the sweep picks the file up
    };
    let now = deps.clock.now_unix();
    let mut ing = Ingest::new(db, resolver(checkout, deps)?, now, HORIZON_DAYS);
    let projects = match a.projects.clone() {
        Some(p) => PathBuf::from(p),
        None => claude_projects(deps)?,
    };
    let t0 = std::time::Instant::now();
    let mut n = 0;
    let mut out = String::new();
    let mut failed = Vec::new();
    if !a.path.is_empty() {
        for p in &a.path {
            for q in Ingest::siblings(Path::new(p)) {
                n += ing.file(&q)?;
            }
        }
    } else if let Some(days) = a.backfill {
        // #12497: progress on stderr; stdout stays the script's.
        let swept = ing.sweep(&projects, days, true, &mut std::io::stderr());
        (n, failed) = (swept.rows, swept.failed);
    } else if let Some(days) = a.backfill_usage {
        n = ing.backfill_usage(days)?;
    } else if a.sweep {
        let swept = ing.sweep(&projects, a.days, false, &mut std::io::stderr());
        (n, failed) = (swept.rows, swept.failed);
    }
    if let Some(days) = a.reattribute {
        out.push_str(&format!("reattributed {}\n", ing.reattribute(days)?));
    }
    ing.settle()?;
    if patient {
        out.push_str(&format!(
            "ingested {n} messages in {:.1}s\n",
            t0.elapsed().as_secs_f64()
        ));
    }
    Ok((out, failed))
}

/// `CLAUDE_PROJECTS`: `$CLAUDE_CONFIG_DIR/projects`, else the tm default
/// under the resolved config dir ([`config_base`]).
fn claude_projects(deps: &Deps<'_>) -> Result<PathBuf, String> {
    // #12292: the default follows install_paths (#11821).
    let dir = match (deps.env)("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty()) {
        Some(d) => PathBuf::from(d),
        None => config_base(deps)?.join(CLAUDE_CONFIG_REL),
    };
    Ok(dir.join("projects"))
}

/// A decoded Python JSON value as `serde_json`.
fn to_value(v: &PyValue) -> Value {
    match v {
        PyValue::Null => Value::Null,
        PyValue::Bool(b) => Value::Bool(*b),
        PyValue::Int(PyInt::Small(i)) => Value::from(*i),
        PyValue::Int(PyInt::Big(s)) => serde_json::from_str(s).unwrap_or(Value::Null),
        PyValue::Float(f) => serde_json::Number::from_f64(*f).map_or(Value::Null, Value::Number),
        PyValue::Str(s) => Value::String(s.clone()),
        PyValue::List(l) => Value::Array(l.iter().map(to_value).collect()),
        PyValue::Dict(d) => {
            Value::Object(d.iter().map(|(k, v)| (k.clone(), to_value(v))).collect())
        }
    }
}

/// `Resolver(ds.Store(ds.DEFAULT_ROOT), IL_DIR)`, every input read only.
fn resolver(checkout: &Path, deps: &Deps<'_>) -> Result<Resolver, String> {
    let env = |k: &str| (deps.env)(k);
    let format = match env("DASHBOARD_FORMAT").as_deref() {
        None | Some("" | "dir") => Format::Dir,
        Some("jsonl") => Format::Jsonl,
        Some(other) => return Err(format!("ValueError: DASHBOARD_FORMAT {other:?}")),
    };
    let root = checkout.join("local").join("owner-queue");
    let coll = |c: &str| -> Result<Vec<Value>, String> {
        Ok(list_docs(&root.to_string_lossy(), format, c)?
            .iter()
            .map(|d| serde_json::json!({"id": d.id, "data": to_value(&d.data)}))
            .collect())
    };
    let docs = DashDocs {
        items: coll("items")?,
        goals: coll("goals")?,
        sessions: coll("sessions")?,
    };
    let il_dir = checkout.join("local").join("il");
    let cfg = crate::architect_config::load(checkout, &env).map_err(|e| e.to_string())?;
    let repos_root = PathBuf::from(&cfg.projects_root);
    let arch = enc(&checkout.to_string_lossy());
    let dirs: BTreeMap<String, PathBuf> =
        repo_datg_dirs(&repos_root, &arch, &il_dir.join(".trusty-mpm").join("datg"));
    let tl = Timeline::load(&dirs)?;
    // #12292: the default tm root is `.trusty-mpm` under the resolved config dir (#11821).
    let tm_root = match env("TRUSTY_MPM_ROOT").filter(|r| !r.is_empty()) {
        Some(r) => PathBuf::from(r),
        None => config_base(deps)?.join(".trusty-mpm"),
    };
    let ctx = Ctx::new(&docs, &il_dir, tl);
    Ok(Resolver::new(
        ctx,
        &il_dir,
        &repos_root,
        tm_workspaces(&tm_root),
        &arch,
    ))
}
