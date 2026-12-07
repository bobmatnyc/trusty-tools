//! The command lines of `task_progress.py`, `task_tokens.py`, `track_gh.py`
//! and `task_ingest.py`, as `trusty-architect-tasks <verb>` (#12292).
//!
//! Why: the poller runs these four scripts; each verb takes the script's
//! arguments and prints its stdout with its exit code, so the cutover swaps
//! one path. The other four scripts of the slice (`task_budget.py`,
//! `task_events.py`, `task_movement.py`, `track_events.py`) have no command
//! line to port.
//! What: [`run`] dispatches `task-progress`, `task-tokens`, `track-gh` and
//! `task-ingest`. Every verb writes only under the trial store
//! `<checkout>/local/cache/shadow/` ([`ShadowRoot`]) until the poller flip
//! (#12292 item 3); a `--db` outside it is refused with exit 2. Live files
//! (the IL log, the inbox, `tasks.db`, the dashboard store, transcripts) are
//! read only. `task-progress` pulses a trial ledger (`shadow/il`, copied
//! from the live `state.json` on every run) and never starts
//! `il_dashboard_sync`. `track-gh` stops with exit 1 before any write when
//! the live `tasks.db` cannot be read.
//! Watched repos, gh config dirs and the checkouts root come from the rig
//! table and `local/architect.json`, never constants.
//! Test: `cli_writes_only_under_the_shadow_dir`, `cli_refuses_a_live_db`,
//! `cli_task_progress_prints_the_script_lines`, `cli_usage_errors_exit_2`,
//! `cli_track_gh_fails_closed_on_an_unreadable_live_db` (tests/tasks_track_cli.rs).
// #12292: W3d1, the script entry points.

use std::path::{Path, PathBuf};

use super::progress::py_epoch;
use super::progress_run::{self, Sources};
use super::shadow::ShadowRoot;
use super::token_ledger::TokenLedger;
use super::track_gh::{Status, sweep, write_status};
use super::{gh_run, shadow};
use crate::Clock;
use crate::writers::{Outcome, no_checkout, outcome};

/// What a verb reads from the process.
pub struct Deps<'a> {
    /// Wall time.
    pub clock: &'a dyn Clock,
    /// The process environment.
    pub env: &'a dyn Fn(&str) -> Option<String>,
    /// The Architect checkout at or above the working directory.
    pub checkout: Option<&'a Path>,
    /// `$HOME`.
    pub home: Option<PathBuf>,
    /// This binary, for `task-ingest --hook`'s detached run.
    pub exe: Option<PathBuf>,
    /// Standard input (the hook payload).
    pub stdin: &'a mut dyn std::io::Read,
}

const USAGE: &str = "usage: trusty-architect-tasks {task-progress,task-tokens,track-gh,task-ingest,factory-tasks,task-tag,task-pulse,task-steer,task-reconcile,goal-reconcile,work-driver,dashboard-feed,board-feed} ...\n";

/// tm's claude-config dir, relative to the config dir.
pub(crate) const CLAUDE_CONFIG_REL: &str = ".trusty-tools/trusty-mpm/claude-config";

/// The tm config dir: [`crate::install_paths::config_dir`] over `$HOME`.
///
/// Why: the scripts' `~/.trusty-tools/...` and `~/.trusty-mpm` defaults move
/// with `TRUSTY_MPM_CONFIG_DIR` and `install.toml`, as they do for tm
/// (path-literal gate, #11821).
/// What: `$HOME` when neither override is set; `Err` when `$HOME` is unset or
/// empty, or when the config dir does not resolve (a relative env value, a
/// broken `install.toml`).
/// Test: `cli_defaults_follow_the_config_dir`.
pub(crate) fn config_base(deps: &Deps<'_>) -> Result<PathBuf, String> {
    // #12292: resolve through install_paths, never a bare home join.
    let home = deps
        .home
        .as_deref()
        .filter(|h| !h.as_os_str().is_empty())
        .ok_or("HOME is not set")?;
    crate::install_paths::config_dir(home, deps.env)
        .map(|r| r.path)
        .map_err(|e| e.to_string())
}

/// The trial store of a checkout: `<checkout>/local/cache/shadow`.
pub fn shadow_of(checkout: &Path) -> ShadowRoot {
    ShadowRoot::new(&checkout.join("local").join("cache"))
}

/// `--db PATH`: accepted only when it names the trial store's `tasks.db`.
pub(crate) fn shadow_db(shadow: &ShadowRoot, db: Option<&str>) -> Result<PathBuf, String> {
    let Some(db) = db else {
        return Ok(shadow.tasks_db());
    };
    let p = PathBuf::from(db);
    std::fs::create_dir_all(shadow.dir()).map_err(|e| format!("OSError: {e}"))?;
    let canon = |d: &Path| std::fs::canonicalize(d).ok();
    let same_dir = p
        .parent()
        .and_then(canon)
        .is_some_and(|d| Some(d) == canon(shadow.dir()));
    if same_dir && p.file_name() == shadow.tasks_db().file_name() {
        Ok(shadow.tasks_db())
    } else {
        // #12292 item 3: no writer reaches a live store before the poller flip.
        Err(format!(
            "refusing --db {db}: writes go only to {} until the poller flip",
            shadow.tasks_db().display()
        ))
    }
}

/// Why: `trusty-architect-tasks <verb> [args]`, the four script entry points.
/// What: see the module doc. No checkout: exit 1 before anything is read.
/// Test: `cli_writes_only_under_the_shadow_dir`, `cli_usage_errors_exit_2`.
pub fn run(argv: &[String], deps: &mut Deps<'_>) -> Outcome {
    let verb = argv.first().map(String::as_str).unwrap_or_default();
    let prog = match verb {
        "task-progress" => "task_progress.py",
        "task-tokens" => "task_tokens.py",
        "track-gh" => "track_gh.py",
        "task-ingest" => "task_ingest.py",
        // #12293: the W3d2 verbs.
        "factory-tasks" => "factory_tasks.py",
        "task-tag" => "task_tag.py",
        "task-pulse" => "task_pulse.py",
        // #12471: the W3d3 verbs.
        "task-steer" => "task_steer.py",
        "task-reconcile" => "task_reconcile.py",
        "goal-reconcile" => "goal_reconcile.py",
        "work-driver" => "work_driver.py",
        // #12299: W4b slice 5, the dashboard feeds.
        "dashboard-feed" => "dashboard_feed.py",
        "board-feed" => "board_feed.py",
        _ => return outcome(String::new(), USAGE.to_owned(), 2),
    };
    let Some(checkout) = deps.checkout else {
        return no_checkout(prog, "");
    };
    let shadow = shadow_of(checkout);
    let args = &argv[1..];
    match verb {
        "task-progress" => task_progress(args, checkout, &shadow, deps),
        "task-tokens" => task_tokens(args, &shadow, deps),
        "track-gh" => track_gh(args, checkout, &shadow, deps),
        "factory-tasks" | "task-tag" | "task-pulse" => {
            super::cli_w3d2::run(verb, args, checkout, &shadow, deps)
        }
        "task-steer" | "task-reconcile" | "goal-reconcile" | "work-driver" => {
            super::cli_w3d3::run(verb, args, checkout, &shadow, deps)
        }
        "dashboard-feed" | "board-feed" => {
            super::cli_feeds::run(verb, args, checkout, &shadow, deps)
        }
        _ => super::cli_ingest::run(args, checkout, &shadow, deps),
    }
}

/// An argparse-style usage error: exit 2.
pub(crate) fn usage_error(usage: &str, prog: &str, msg: &str) -> Outcome {
    outcome(String::new(), format!("{usage}\n{prog}: error: {msg}\n"), 2)
}

/// `--opt value` or `--opt=value` at `args[*i]`.
pub(crate) fn value(args: &[String], i: &mut usize, opt: &str) -> Option<Result<String, String>> {
    let a = &args[*i];
    if let Some(v) = a.strip_prefix(&format!("{opt}=")) {
        return Some(Ok(v.to_owned()));
    }
    if a != opt {
        return None;
    }
    *i += 1;
    Some(
        args.get(*i)
            .filter(|v| !v.starts_with("--"))
            .cloned()
            .ok_or_else(|| format!("argument {opt}: expected one argument")),
    )
}

const PROGRESS_USAGE: &str = "usage: task_progress.py [-h] [--since SINCE] [--dry-run] [--no-sync]";

fn task_progress(
    args: &[String],
    checkout: &Path,
    shadow: &ShadowRoot,
    deps: &Deps<'_>,
) -> Outcome {
    let (mut since, mut dry) = (None, false);
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => return outcome(format!("{PROGRESS_USAGE}\n"), String::new(), 0),
            "--dry-run" => dry = true,
            "--no-sync" => {} // #12292: no il_dashboard_sync is ever started.
            _ => match value(args, &mut i, "--since") {
                Some(Ok(v)) => since = Some(v),
                Some(Err(e)) => return usage_error(PROGRESS_USAGE, "task_progress.py", &e),
                None => {
                    let msg = format!("unrecognized arguments: {}", args[i..].join(" "));
                    return usage_error(PROGRESS_USAGE, "task_progress.py", &msg);
                }
            },
        }
        i += 1;
    }
    let since = match since.as_deref() {
        Some("today") => Some(local_midnight(deps.clock.now_unix())),
        Some(s) => py_epoch(s),
        None => None,
    };
    let env = |k: &str| (deps.env)(k);
    let live = crate::il::resolve(&crate::il::Where {
        project: checkout.join("local").join("il"),
        session: None,
        state_dir: env("DATG_STATE_DIR").map(Into::into),
        env_session: env("DATG_SESSION"),
        tmux_pane: env("TMUX_PANE"),
    });
    let res = live
        .map_err(|e| format!("DatgError: {e}"))
        .and_then(|live| {
            seed_ledger(shadow, &live.state)?;
            let src = Sources {
                repo: checkout.to_path_buf(),
                inbox: checkout.join("inbox"),
                il_log: live.log,
                tasks_db: checkout.join("local").join("cache").join("tasks.db"),
            };
            let session = env("DATG_SESSION").unwrap_or_default();
            progress_run::run(shadow, &src, since, dry, deps.clock, &session)
        });
    match res {
        Ok(moved) => {
            let out: String = moved
                .iter()
                .map(|(tid, (old, new, n))| {
                    let old = old.map_or_else(|| "-".to_owned(), |o| o.to_string());
                    format!("{tid}: {old} -> {new} ({n} events)\n")
                })
                .collect();
            outcome(out, String::new(), 0)
        }
        // The script never breaks the poller or a commit: exit 0.
        Err(e) => outcome(String::new(), format!("task_progress: {e}\n"), 0),
    }
}

/// Why: every run pulses a fresh copy of the live ledger (Architect ruling
/// 01:52Z, #12292), never one seeded once and drifting from it.
/// What: copies the live `state.json` (read only) to a temp file in
/// `shadow/il`, then renames it over the trial `state.json`; a failed copy
/// removes the temp file and leaves the previous trial ledger as it was.
/// An absent live ledger copies nothing.
/// Test: `cli_task_progress_recopies_the_live_ledger_every_run`.
pub(crate) fn seed_ledger(shadow: &ShadowRoot, live_state: &Path) -> Result<(), String> {
    // #12292: re-copied on every run, atomically (temp file, then rename).
    if !live_state.exists() {
        return Ok(());
    }
    let dir = shadow.progress_il();
    std::fs::create_dir_all(&dir).map_err(|e| format!("OSError: {e}"))?;
    let tmp = dir.join(format!(".state.json.{}.tmp", std::process::id()));
    let copied = std::fs::copy(live_state, &tmp)
        .and_then(|_| std::fs::File::open(&tmp)?.sync_all())
        .and_then(|()| std::fs::rename(&tmp, dir.join("state.json")));
    copied.map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("OSError: {e}")
    })
}

/// `time.mktime(localtime()[:3] + (0, 0, 0, 0, 0, -1))`.
fn local_midnight(now: f64) -> f64 {
    use chrono::{Local, TimeZone as _};
    let today = Local
        .timestamp_opt(now.floor() as i64, 0)
        .single()
        .map(|d| d.date_naive());
    today
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .and_then(|m| Local.from_local_datetime(&m).earliest())
        .map_or(now, |m| m.timestamp() as f64)
}

const TOKENS_USAGE: &str = "usage: task_tokens.py [-h] {scan,report} ...";

fn task_tokens(args: &[String], shadow: &ShadowRoot, deps: &Deps<'_>) -> Outcome {
    let verb = args.first().map(String::as_str);
    let (mut days, mut top) = (7.0_f64, 5_usize);
    match verb {
        Some("scan") if args.len() == 1 => {}
        Some("report") => {
            let mut i = 1;
            while i < args.len() {
                let bad = |m: &str| {
                    usage_error(
                        "usage: task_tokens.py report [-h] [--days DAYS] [--top TOP]",
                        "task_tokens.py report",
                        m,
                    )
                };
                if let Some(v) = value(args, &mut i, "--days") {
                    match v.and_then(|v| {
                        v.parse::<f64>()
                            .map_err(|_| format!("argument --days: invalid float value: '{v}'"))
                    }) {
                        Ok(d) => days = d,
                        Err(e) => return bad(&e),
                    }
                } else if let Some(v) = value(args, &mut i, "--top") {
                    match v.and_then(|v| {
                        v.parse::<usize>()
                            .map_err(|_| format!("argument --top: invalid int value: '{v}'"))
                    }) {
                        Ok(t) => top = t,
                        Err(e) => return bad(&e),
                    }
                } else {
                    return bad(&format!("unrecognized arguments: {}", args[i..].join(" ")));
                }
                i += 1;
            }
        }
        Some("-h" | "--help") => return outcome(format!("{TOKENS_USAGE}\n"), String::new(), 0),
        None => {
            return usage_error(
                TOKENS_USAGE,
                "task_tokens.py",
                "the following arguments are required: verb",
            );
        }
        Some(_) => {
            let msg = format!("unrecognized arguments: {}", args.join(" "));
            return usage_error(TOKENS_USAGE, "task_tokens.py", &msg);
        }
    }
    let t0 = std::time::Instant::now();
    // #12292: the default transcript base sits under the resolved config dir (#11821).
    let base = match (deps.env)("TRANSCRIPT_BASE").filter(|b| !b.is_empty()) {
        Some(b) => PathBuf::from(b),
        None => match config_base(deps) {
            Ok(dir) => dir.join(CLAUDE_CONFIG_REL).join("projects"),
            Err(e) => return outcome(String::new(), format!("task_tokens: {e}\n"), 1),
        },
    };
    let now = deps.clock.now_unix();
    let mut led = TokenLedger::new(&base, Some(shadow.clone()), Box::new(move || now));
    led.refresh(None);
    let mut err = String::new();
    if let Err(e) = led.try_save_shadow(true) {
        err = format!("task_tokens: cannot save state: {e}\n");
    }
    if verb == Some("scan") {
        let rows = led.rows_ordered().count();
        let out = format!(
            "files={} rows={rows} seconds={:.1}\n",
            led.files.len(),
            t0.elapsed().as_secs_f64()
        );
        return outcome(out, err, 0);
    }
    let share = led.session_share(days * 86400.0, Some(now));
    let tot: f64 = share.values().map(|v| v.0).sum();
    let un: f64 = share.values().map(|v| v.1).sum();
    let pct = |a: f64, b: f64| if b != 0.0 { 100.0 * a / b } else { 0.0 };
    let mut out = format!(
        "total_units={tot:.0} unattributed_units={un:.0} share={:.1}% sessions={}\n",
        pct(un, tot),
        share.len()
    );
    let mut ranked: Vec<(&String, &(f64, f64, i64))> = share.iter().collect();
    ranked.sort_by(|a, b| b.1.0.total_cmp(&a.1.0));
    for (s, v) in ranked.into_iter().take(top) {
        let short: String = s.chars().take(8).collect();
        out.push_str(&format!(
            "{short} units={:.0} unattributed={:.1}% turns={}\n",
            v.0,
            pct(v.1, v.0),
            v.2
        ));
    }
    outcome(out, err, 0)
}

const GH_USAGE: &str = "usage: track_gh.py [-h] [--repo REPO] [--db DB] [--dry-run]";

fn track_gh(args: &[String], checkout: &Path, shadow: &ShadowRoot, deps: &Deps<'_>) -> Outcome {
    let (mut repos, mut db, mut dry) = (Vec::new(), None, false);
    let mut i = 0;
    while i < args.len() {
        if matches!(args[i].as_str(), "-h" | "--help") {
            return outcome(format!("{GH_USAGE}\n"), String::new(), 0);
        }
        if args[i] == "--dry-run" {
            dry = true;
        } else if let Some(v) = value(args, &mut i, "--repo") {
            match v {
                Ok(r) => repos.push(r),
                Err(e) => return usage_error(GH_USAGE, "track_gh.py", &e),
            }
        } else if let Some(v) = value(args, &mut i, "--db") {
            match v {
                Ok(d) => db = Some(d),
                Err(e) => return usage_error(GH_USAGE, "track_gh.py", &e),
            }
        } else {
            let msg = format!("unrecognized arguments: {}", args[i..].join(" "));
            return usage_error(GH_USAGE, "track_gh.py", &msg);
        }
        i += 1;
    }
    let env = |k: &str| (deps.env)(k);
    let rig = match crate::architect_config::load_rig(checkout, &env) {
        Ok(r) => r,
        Err(e) => return outcome(String::new(), format!("track_gh: {e}\n"), 1),
    };
    if repos.is_empty() {
        repos.clone_from(&rig.watched_repos);
    }
    let db_path = match shadow_db(shadow, db.as_deref()) {
        Ok(p) => p,
        Err(e) => return outcome(String::new(), format!("{e}\n"), 2),
    };
    let home = deps.home.as_ref().map(|h| h.to_string_lossy().into_owned());
    let gh_dirs: std::collections::BTreeMap<String, PathBuf> = repos
        .iter()
        .filter_map(|r| r.split('/').next())
        .filter_map(|o| {
            rig.gh_config_dir_for(o, home.as_deref())
                .map(|d| (o.to_owned(), PathBuf::from(d)))
        })
        .collect();
    // The sha map is read from the store the commit hooks write (read only).
    let known_db = if db.is_some() {
        db_path.clone()
    } else {
        checkout.join("local/cache/tasks.db")
    };
    // #12292: an unreadable live store stops the run; a row written without
    // its task would be kept for good (the UNIQUE key holds no task).
    let known = match gh_run::commit_tasks(&known_db) {
        Ok(k) => k,
        Err(e) => {
            let msg = format!("track_gh: {}: {e}\n", known_db.display());
            return outcome(String::new(), msg, 1);
        }
    };
    let now = deps.clock.now_unix();
    let mut err = String::new();
    let mut write_errors = Vec::new();
    let gh = std::ffi::OsString::from("gh");
    let (n, errs) = sweep(
        &repos,
        now,
        &known,
        |repo, a| {
            let r = gh_run::gh_json(&gh, repo, a, &gh_dirs);
            if let Err(e) = &r {
                err.push_str(&format!("track_gh: {repo}: {e}\n"));
            }
            r
        },
        |row| {
            let ev = shadow::EventRow {
                kind: row.kind,
                ts: row.ts,
                real: true,
                task: row.task.as_deref(),
                src: row.src,
                reference: &row.reference,
                msg_id: &row.msg_id,
                session: None,
            };
            // #12292 item 5: a failed write is reported, never counted as a duplicate.
            shadow::record(shadow, &ev, now).unwrap_or_else(|e| {
                write_errors.push(e);
                false
            })
        },
        dry,
    );
    let mut code = 0;
    for e in &write_errors {
        err.push_str(&format!("track_gh: write: {e}\n"));
        code = 1;
    }
    let out = format!(
        "track_gh: repos={} new_rows={n} errors={}\n",
        repos.len(),
        errs.len()
    );
    if !dry {
        let st = Status {
            ts: now,
            repos: repos.len(),
            rows: n,
            errors: &errs,
        };
        if let Err(e) = write_status(shadow, &st) {
            err.push_str(&format!("track_gh: track-gh.json: {e}\n"));
        }
    }
    outcome(out, err, code)
}
