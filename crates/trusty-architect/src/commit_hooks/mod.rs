//! The Architect's commit hooks: a task id on every commit, its trailers, and
//! the ledger and event updates after it.
//!
//! Why: the owner asked that each commit update the ledger for the parts it
//! touches and carry the tracked token data and a task id (`commit_hooks.py`,
//! the hooks task); #12282 ports it, the Python stays until the cutover.
//! What: [`run`] is the `commit_hooks.py` command line (`commit-msg <file>`,
//! `post-commit`, `post-commit-worker`); [`install`] is
//! `install-commit-hooks.py`, writing the two `.git/hooks` wrappers;
//! [`task_ref`] is the id rule `track_gh.py` also reads; [`il_note`] the
//! ledger note. Paths come from the checkout ([`Paths::for_repo`]).
//! Test: `commit_msg_matches_python_goldens`, `install_matches_python_golden`,
//! `il_note_matches_python`, `post_commit_worker_runs_its_steps`.
// #12282: the W2b commit hooks port.

mod hook;
mod ledger;
mod refs;
pub(crate) mod tasks_db; // #12292: the tasks slice reuses the events schema

use std::path::{Path, PathBuf};
use std::process::Command;

pub use refs::task_ref;

/// The `NOTE_MAX` of the ledger note.
const NOTE_MAX: usize = 200;

/// The files a hook reads, all under one checkout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    /// The checkout (`REPO`).
    pub repo: PathBuf,
    /// `local/cache/tasks.db`.
    pub db: PathBuf,
    /// `local/il/.trusty-mpm/datg`.
    pub il_dir: PathBuf,
    /// `local/cache/post-commit-worker.log`: the detached worker's failure
    /// lines (#12282).
    pub worker_log: PathBuf,
    /// `scripts/` (where `datg.py` and `task_progress.py` live).
    pub scripts: PathBuf,
    /// The example id the refusal and the wrappers name: `<code>-T5n` with
    /// the ledger's code (the script names its own ledger's id). See #12277.
    pub example_id: String,
}

impl Paths {
    /// The script's layout under `repo`.
    pub fn for_repo(repo: &Path) -> Self {
        let il_dir = repo
            .join("local")
            .join("il")
            .join(".trusty-mpm")
            .join("datg");
        Self {
            repo: repo.to_path_buf(),
            db: repo.join("local").join("cache").join("tasks.db"),
            worker_log: repo
                .join("local")
                .join("cache")
                .join("post-commit-worker.log"),
            il_dir: il_dir.clone(),
            scripts: repo.join("scripts"),
            example_id: ledger::example_id(&il_dir),
        }
    }
}

/// A hook's exit code and the text it writes to stderr.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookOutcome {
    /// The exit code (0 lets the commit proceed).
    pub code: i32,
    /// The stderr text.
    pub stderr: String,
}

impl HookOutcome {
    fn ok() -> Self {
        Self {
            code: 0,
            stderr: String::new(),
        }
    }
}

/// A bounded run that must have started, finished and exited 0.
///
/// Why: every persisted write of the hooks runs a child (`git`, `sqlite3`,
/// `datg.py`, `task_progress.py`); a dropped result hid a failed write
/// (#12282).
/// What: `Ok` with the output on exit 0; otherwise `Err` naming `what`, the
/// exit status and the first 200 chars of the child's stderr.
/// Test: `worker_runs_task_progress_after_the_ledger_update_fails`.
pub(crate) fn checked(
    what: &str,
    run: Result<crate::process::Finished, crate::process::RunFailure>,
) -> Result<crate::process::Finished, String> {
    use crate::process::RunFailure;
    match run {
        Ok(done) if done.status.success() => Ok(done),
        Ok(done) => {
            let err = String::from_utf8_lossy(&done.stderr);
            let err: String = err.trim().chars().take(200).collect();
            Err(format!("{what} exited with {}: {err}", done.status))
        }
        Err(RunFailure::Spawn(e)) => Err(format!("{what} did not start: {e}")),
        Err(RunFailure::Timeout) => Err(format!("{what} timed out")),
        Err(RunFailure::Wait(e)) => Err(format!("{what} could not be waited on: {e}")),
    }
}

/// `il_note(sha, paths)`: `commit <sha9>: a, b +N more`, at most 200 chars.
pub fn il_note(sha: &str, paths: &[String]) -> String {
    let head = format!("commit {}: ", sha.chars().take(9).collect::<String>());
    let (hl, mut names) = (head.chars().count(), String::new());
    for (i, p) in paths.iter().enumerate() {
        let piece = if names.is_empty() {
            p.clone()
        } else {
            format!(", {p}")
        };
        if hl + names.chars().count() + piece.chars().count() > NOTE_MAX - 14 {
            names.push_str(&format!(" +{} more", paths.len() - i));
            break;
        }
        names.push_str(&piece);
    }
    format!("{head}{names}").chars().take(NOTE_MAX).collect()
}

/// `main(argv)` of `commit_hooks.py`: `args` are the words after the options.
///
/// `worker` builds the command that runs `post-commit-worker` for this
/// checkout (the binary re-invoked with its own options).
pub fn run(args: &[String], paths: &Paths, worker: impl FnOnce() -> Command) -> HookOutcome {
    match (args.first().map(String::as_str), args.get(1)) {
        (Some("commit-msg"), Some(file)) => hook::commit_msg(Path::new(file), paths),
        (Some("post-commit"), _) => hook::post_commit(&mut worker(), &paths.worker_log),
        (Some("post-commit-worker"), _) => hook::post_commit_worker(paths, &mut hook::RealSteps(paths)),
        _ => HookOutcome {
            code: 2,
            stderr: "usage: trusty-architect-commit-hooks [--repo DIR] [--scripts DIR] commit-msg <file> | post-commit | install\n".to_owned(),
        },
    }
}

/// The text of one `.git/hooks` wrapper: `exec <exec> <name> "$@"`.
pub fn wrapper(tag: &str, logic: &str, exec: &str, name: &str) -> String {
    format!(
        "#!/bin/sh\n# trusty-architect commit hook wrapper ({tag}); logic in {logic}\nexec {exec} {name} \"$@\"\n"
    )
}

/// `install(repo)` of `install-commit-hooks.py`: write the `commit-msg` and
/// `post-commit` wrappers into `<repo>/.git/hooks`, add the execute bits,
/// and print `installed <path>` for each. Idempotent.
///
/// # Errors
/// The first write or permission change that fails.
pub fn install(
    repo: &Path,
    tag: &str,
    logic: &str,
    exec: &str,
    out: &mut dyn std::io::Write,
) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    let hooks = repo.join(".git").join("hooks");
    for name in ["commit-msg", "post-commit"] {
        let p = hooks.join(name);
        std::fs::write(&p, wrapper(tag, logic, exec, name))?;
        let mode = std::fs::metadata(&p)?.permissions().mode() | 0o111;
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode))?;
        writeln!(out, "installed {}", p.display())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake(Vec<String>);

    impl hook::WorkerSteps for Fake {
        fn record_event(
            &mut self,
            ct: &str,
            task: &str,
            src: &str,
            sha: &str,
        ) -> Result<(), String> {
            self.0
                .push(format!("event {ct} {task} {src} {}", sha.len()));
            Ok(())
        }
        fn il_update(&mut self, tid: &str, note: &str) -> Result<(), String> {
            self.0.push(format!(
                "il {tid} {}",
                note.split(": ").nth(1).unwrap_or("")
            ));
            Ok(())
        }
        fn task_progress(&mut self) -> Result<(), String> {
            self.0.push("progress".to_owned());
            Ok(())
        }
    }

    #[test]
    fn post_commit_fails_when_the_worker_cannot_start() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut cmd = Command::new("/nonexistent/trusty-architect-commit-hooks");
        let out = hook::post_commit(&mut cmd, &dir.path().join("w.log"));
        assert_eq!(out.code, 1);
        assert!(
            out.stderr
                .starts_with("post-commit: cannot start the worker:"),
            "{}",
            out.stderr
        );
    }

    fn git(repo: &Path, args: &[&str]) {
        let st = Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(repo)
            .env("GIT_COMMITTER_DATE", "2026-11-16T12:00:00Z")
            .env("GIT_AUTHOR_DATE", "2026-11-16T12:00:00Z")
            .status()
            .expect("git runs");
        assert!(st.success(), "git {args:?}");
    }

    // #12282: an unreadable commit message is an error, not a silent exit 0.
    #[test]
    fn worker_fails_when_the_commit_message_cannot_be_read() {
        let dir = tempfile::tempdir().expect("tempdir");
        git(dir.path(), &["init", "-q"]); // no commit: `git log` exits 128
        let mut fake = Fake(Vec::new());
        let out = hook::post_commit_worker(&Paths::for_repo(dir.path()), &mut fake);
        assert_eq!(out.code, 1, "{}", out.stderr);
        assert!(
            out.stderr
                .starts_with("post-commit commit message read failed: git log exited with"),
            "{}",
            out.stderr
        );
        assert!(fake.0.is_empty(), "no step runs without a message");
    }

    #[test]
    fn post_commit_worker_runs_its_steps() {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path();
        git(repo, &["init", "-q"]);
        std::fs::write(repo.join("a.txt"), "a").expect("write");
        std::fs::write(repo.join("b.txt"), "b").expect("write");
        git(repo, &["add", "a.txt", "b.txt"]);
        git(
            repo,
            &["commit", "-q", "--no-verify", "-m", "feat: x (zz-Tab@1116)"],
        );
        let mut fake = Fake(Vec::new());
        let out = hook::post_commit_worker(&Paths::for_repo(repo), &mut fake);
        assert_eq!(out, HookOutcome::ok());
        assert_eq!(
            fake.0,
            [
                "event 1794830400 zz-Tab@1116 stamp 40",
                "il zz-Tab a.txt, b.txt",
                "progress"
            ]
        );
        git(
            repo,
            &[
                "commit",
                "-q",
                "--no-verify",
                "--allow-empty",
                "-m",
                "no id here",
            ],
        );
        let mut none = Fake(Vec::new());
        hook::post_commit_worker(&Paths::for_repo(repo), &mut none);
        assert!(none.0.is_empty(), "a commit with no task id has no steps");
    }
}
