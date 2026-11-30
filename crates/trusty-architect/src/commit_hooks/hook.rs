//! `commit_msg`, `post_commit` and `post_commit_worker` of `commit_hooks.py`.
//!
//! Why: every Architect commit names its task, carries `Task:` and
//! `Tokens:` trailers, and leaves an event and a ledger note behind.
//! What: [`commit_msg`] rejects a message with no task id (merges and
//! reverts exempt) or with an `id@MMDD` that matches no task, stamps a bare
//! id with its date, and appends the trailers with `git interpret-trailers`.
//! [`post_commit`] detaches [`post_commit_worker`], which records the
//! `commit` event, runs `datg.py update --note` with the changed paths and
//! then `task_progress.py`. #12282: a trailer write that fails lets the
//! commit through with a warning naming the missing trailers, as the script
//! does; a worker step that fails is an error on stderr, the later steps
//! still run, and the worker exits 1.
//! Edges: `datg.py` and `task_progress.py` run from the checkout's
//! `scripts/` as the script runs them (their ports are W3e and W3d1).
//! Test: `commit_msg_matches_python_goldens`, `post_commit_worker_runs_its_steps`,
//! `commit_msg_warns_when_the_trailers_cannot_be_written`,
//! `worker_runs_every_step_after_the_event_write_fails`.
// #12282: the W2b commit hooks port.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::ledger::il_task_dates;
use super::refs::{exempt_subject, has_tokens_line, stamp, task_ref};
use super::tasks_db::{record_commit, tokens_line};
use super::{HookOutcome, Paths, checked, il_note};
use crate::process::run_bounded;
use crate::pystr::strip;

const GIT_TIMEOUT: Duration = Duration::from_secs(5);

/// `subprocess.run(["git", ...], cwd=repo, timeout=5).stdout`, or `None`.
fn git(repo: &Path, args: &[&str]) -> Option<String> {
    let mut cmd = Command::new("git");
    cmd.args(args).current_dir(repo);
    run_bounded(cmd, GIT_TIMEOUT)
        .ok()
        .map(|d| String::from_utf8_lossy(&d.stdout).into_owned())
}

/// A git read the worker writes from; a non-zero exit is an error (#12282).
fn git_checked(repo: &Path, args: &[&str]) -> Result<String, String> {
    let mut cmd = Command::new("git");
    cmd.args(args).current_dir(repo);
    let done = checked(&format!("git {}", args[0]), run_bounded(cmd, GIT_TIMEOUT))?;
    Ok(String::from_utf8_lossy(&done.stdout).into_owned())
}

/// `last_commit_ts(tid, repo)`: committer time of the newest commit whose
/// message holds `Task: <tid>`.
fn last_commit_ts(stamped: &str, repo: &Path) -> Option<f64> {
    let grep = format!("--grep=Task: {stamped}");
    let out = git(
        repo,
        &["log", "-1", "--format=%ct", "--fixed-strings", &grep],
    )?;
    strip(&out).parse::<f64>().ok()
}

fn reject(msg: String) -> HookOutcome {
    HookOutcome {
        code: 1,
        stderr: msg,
    }
}

/// `commit_msg(path, repo, db, il_dir)`.
///
/// Why: a commit names its task and carries the `Task:`/`Tokens:` trailers.
/// What: exit 1 on a missing or unknown task id or an unwritable stamped
/// message; a trailer write that fails exits 0 with a stderr warning naming
/// both trailers, as the script lets the commit through.
/// Test: `commit_msg_matches_python_goldens`,
/// `commit_msg_refuses_when_the_stamped_message_cannot_be_written`,
/// `commit_msg_warns_when_the_trailers_cannot_be_written`.
pub(crate) fn commit_msg(path: &Path, paths: &Paths) -> HookOutcome {
    let msg = match crate::pyjson_file::read_text(path) {
        Ok(m) => m,
        Err(
            crate::pyjson_file::LoadError::NotFound(e) | crate::pyjson_file::LoadError::Other(e),
        ) => {
            return reject(format!("commit hook: cannot read the message: {e}\n"));
        }
    };
    if exempt_subject(&msg) || paths.repo.join(".git").join("MERGE_HEAD").exists() {
        return HookOutcome::ok();
    }
    let Some((tid, mut date)) = task_ref(&msg) else {
        let e = &paths.example_id;
        return reject(format!(
            "commit rejected: the message has no task id (e.g. {e}, or a PM id like xx-T12). Add it to the subject, e.g. `... ({e})`.\n"
        ));
    };
    let dates = il_task_dates(&tid, &paths.il_dir);
    if let (Some(d), true) = (&date, dates.known) {
        let matches = dates.live.as_ref() == Some(d) || dates.archived.contains(d);
        if !matches {
            let live = dates.live.as_deref().unwrap_or("-");
            let arch = if dates.archived.is_empty() {
                "-".to_owned()
            } else {
                dates.archived.join(", ")
            };
            return reject(format!(
                "commit rejected: {tid}@{d} matches no live or archived task of that id (live: {live}, archived: {arch}).\n"
            ));
        }
    }
    let mut msg = msg;
    if date.is_none() && dates.known {
        date = dates
            .live
            .clone()
            .or_else(|| dates.archived.first().cloned());
        if let Some(d) = &date {
            msg = stamp(&msg, &tid, d);
            if std::fs::write(path, &msg).is_err() {
                return reject("commit hook: cannot write the stamped message\n".to_owned());
            }
        }
    }
    let stamped = date
        .as_ref()
        .map_or_else(|| tid.clone(), |d| format!("{tid}@{d}"));
    if has_tokens_line(&msg) {
        return HookOutcome::ok(); // amend or reword: trailers already there
    }
    let tokens = tokens_line(&tid, last_commit_ts(&stamped, &paths.repo), &paths.db);
    let task_t = format!("Task: {stamped}");
    let tokens_t = format!("Tokens: {tokens}");
    let mut cmd = Command::new("git");
    cmd.args([
        "interpret-trailers",
        "--in-place",
        "--trailer",
        &task_t,
        "--trailer",
        &tokens_t,
    ])
    .arg(path)
    .current_dir(&paths.repo);
    // #12282: as the script, a trailer write never blocks the commit; the
    // failure is a warning naming the missing trailers, not a silent pass.
    match checked("git interpret-trailers", run_bounded(cmd, GIT_TIMEOUT)) {
        Ok(_) => HookOutcome::ok(),
        Err(e) => HookOutcome {
            code: 0,
            stderr: format!(
                "commit hook: warning: the commit has no `{task_t}` and no `{tokens_t}` trailer: {e}\n"
            ),
        },
    }
}

/// The steps of the post-commit worker, behind a seam for tests.
pub(crate) trait WorkerSteps {
    /// `record_event`: one `commit` event; `ct` is the commit's `%ct` text.
    fn record_event(&mut self, ct: &str, task: &str, src: &str, sha: &str) -> Result<(), String>;
    /// `run_il_update(tid, note)`.
    fn il_update(&mut self, tid: &str, note: &str) -> Result<(), String>;
    /// The `task_progress.py` run.
    fn task_progress(&mut self) -> Result<(), String>;
}

/// The production steps: `tasks.db` and the checkout's scripts.
pub(crate) struct RealSteps<'a>(pub(crate) &'a Paths);

impl WorkerSteps for RealSteps<'_> {
    fn record_event(&mut self, ct: &str, task: &str, src: &str, sha: &str) -> Result<(), String> {
        let ts: f64 = ct
            .parse()
            .map_err(|_| format!("could not convert string to float: '{ct}'"))?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        record_commit(&self.0.db, ts, task, src, sha, now).map(|_| ())
    }

    fn il_update(&mut self, tid: &str, note: &str) -> Result<(), String> {
        let mut cmd = Command::new("python3");
        cmd.arg(self.0.scripts.join("datg.py"))
            .arg("--project")
            .arg(self.0.repo.join("local").join("il"));
        cmd.args(["update", tid, "--note", note])
            .current_dir(&self.0.repo);
        checked("datg.py", run_bounded(cmd, Duration::from_secs(30))).map(|_| ())
    }

    fn task_progress(&mut self) -> Result<(), String> {
        let mut cmd = Command::new("python3");
        cmd.arg("-I")
            .arg(self.0.scripts.join("task_progress.py"))
            .current_dir(&self.0.repo);
        // The commit moves the task's progress.
        checked(
            "task_progress.py",
            run_bounded(cmd, Duration::from_secs(60)),
        )
        .map(|_| ())
    }
}

/// Appends `post-commit <what> failed: <e>` to the worker's error text.
fn failed(errors: &mut String, what: &str, e: &str) {
    errors.push_str(&format!("post-commit {what} failed: {e}\n"));
}

/// `post_commit_worker(repo)`.
///
/// Why: the commit's event row, ledger note and progress run must not drop
/// a failure silently, and one failed step must not cost the others.
/// What: runs every step the script ran, in its order: `git rev-parse` and
/// the `%ct` read, the `tasks.db` `commit` event, `git diff-tree`, the
/// `datg.py` ledger note and `task_progress.py`. Each failure adds a
/// `post-commit <step> failed: ...` line to stderr and the next step runs;
/// the exit is 1 when any step failed, else 0.
/// Test: `worker_runs_every_step_after_the_event_write_fails`,
/// `worker_runs_task_progress_after_the_ledger_update_fails`,
/// `worker_reports_every_failed_step_and_exits_1`,
/// `worker_exits_0_when_every_step_succeeds`.
pub(crate) fn post_commit_worker(paths: &Paths, steps: &mut dyn WorkerSteps) -> HookOutcome {
    let repo = &paths.repo;
    let Some(msg) = git(repo, &["log", "-1", "--format=%B"]) else {
        return HookOutcome {
            code: 0,
            stderr: "post-commit IL update skipped: git did not run\n".to_owned(),
        };
    };
    let Some((tid, date)) = task_ref(&msg) else {
        return HookOutcome::ok();
    };
    // #12282: every step runs as the script ran it; a failed one is an
    // error on stderr and makes the exit 1, never a skip.
    let mut errors = String::new();
    let (task, src) = match &date {
        Some(d) => (format!("{tid}@{d}"), "stamp"),
        None => (tid.clone(), "inferred"),
    };
    let sha = git_checked(repo, &["rev-parse", "HEAD"]).map(|s| strip(&s).to_owned());
    let event = sha.clone().and_then(|sha| {
        let ct = git_checked(repo, &["log", "-1", "--format=%ct", &sha])?;
        steps.record_event(strip(&ct), &task, src, &sha)
    });
    if let Err(e) = event {
        failed(&mut errors, "event", &e);
    }
    // The script goes on with an empty sha when `rev-parse` fails.
    let sha = sha.unwrap_or_default();
    let diff = [
        "diff-tree",
        "--no-commit-id",
        "--name-only",
        "-r",
        "--root",
        "HEAD",
    ];
    let names = git_checked(repo, &diff).unwrap_or_else(|e| {
        failed(&mut errors, "changed-paths read", &e);
        String::new()
    });
    let changed: Vec<String> = names.split_whitespace().map(str::to_owned).collect();
    if let Err(e) = steps.il_update(&tid, &il_note(&sha, &changed)) {
        failed(&mut errors, "IL update", &e);
    }
    if let Err(e) = steps.task_progress() {
        failed(&mut errors, "task progress", &e);
    }
    HookOutcome {
        code: i32::from(!errors.is_empty()),
        stderr: errors,
    }
}

/// `post_commit(repo)`: start the worker detached so the commit returns at once.
/// A worker that cannot start exits 1 naming the error (#12282).
// The worker outlives this process by design (start_new_session in the script).
#[allow(clippy::zombie_processes)]
pub(crate) fn post_commit(worker: &mut Command) -> HookOutcome {
    use std::os::unix::process::CommandExt as _;
    worker
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    match worker.spawn() {
        Ok(_) => HookOutcome::ok(),
        Err(e) => HookOutcome {
            code: 1,
            stderr: format!("post-commit: cannot start the worker: {e}\n"),
        },
    }
}
