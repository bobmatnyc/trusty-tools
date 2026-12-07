//! Parity of the commit hooks port (#12282) against goldens the frozen Python
//! wrote (`tests/fixtures/commit_hooks/gen.py`). Each case runs the shipped
//! binary in a temporary git repo built as the generator builds it; git,
//! `sqlite3` and (for the worker) `python3` must be on PATH.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use trusty_architect::commit_hooks::{il_note, task_ref};

const BIN: &str = env!("CARGO_BIN_EXE_trusty-architect-commit-hooks");

fn fixture(p: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/commit_hooks")
        .join(p)
}

fn expected() -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(fixture("expected.json")).expect("golden"))
        .expect("golden JSON")
}

fn cases() -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(fixture("cases.json")).expect("cases"))
        .expect("cases JSON")
}

/// The generator's git environment: no user or system config, fixed identity and dates.
fn git_env(cmd: &mut Command) -> &mut Command {
    cmd.env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env("GIT_AUTHOR_DATE", "2026-11-16T12:00:00Z")
        .env("GIT_COMMITTER_DATE", "2026-11-16T12:00:00Z")
}

fn git(repo: &Path, args: &[&str]) -> Output {
    let out = git_env(Command::new("git").args(args).current_dir(repo))
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

fn sqlite(db: &Path, script: &str) -> String {
    let mut child = Command::new("sqlite3")
        .args(["-batch", "-noheader", "-separator", "|"])
        .arg(db)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("sqlite3 runs");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(script.as_bytes())
        .expect("write sql");
    let out = child.wait_with_output().expect("sqlite3 exits");
    assert!(out.status.success(), "sqlite3 failed");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("mkdir");
    for e in std::fs::read_dir(from).expect("read fixture dir") {
        let e = e.expect("entry");
        std::fs::copy(e.path(), to.join(e.file_name())).expect("copy");
    }
}

/// `make_repo(case)` of the generator.
fn make_repo(case: &serde_json::Value) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    git(repo, &["init", "-q"]);
    copy_dir(&fixture("il"), &repo.join("local/il/.trusty-mpm/datg"));
    if !case["no_db"].as_bool().unwrap_or(false) {
        std::fs::create_dir_all(repo.join("local/cache")).expect("mkdir");
        sqlite(
            &repo.join("local/cache/tasks.db"),
            &std::fs::read_to_string(fixture("msgs.sql")).expect("sql"),
        );
    }
    if let Some(prior) = case["prior"].as_str() {
        git(
            repo,
            &["commit", "-q", "--no-verify", "--allow-empty", "-m", prior],
        );
    }
    dir
}

#[test]
fn commit_msg_matches_python_goldens() {
    let want = expected();
    for (case, exp) in cases()["commit_msg"]
        .as_array()
        .expect("cases")
        .iter()
        .zip(want["commit_msg"].as_array().expect("golden"))
    {
        let name = case["name"].as_str().expect("name");
        let dir = make_repo(case);
        let msg = dir.path().join("MSG");
        std::fs::write(&msg, case["msg"].as_str().expect("msg")).expect("write msg");
        let out = git_env(
            Command::new(BIN)
                .arg("--repo")
                .arg(dir.path())
                .arg("commit-msg")
                .arg(&msg),
        )
        .output()
        .expect("bin runs");
        assert_eq!(
            i64::from(out.status.code().unwrap_or(-1)),
            exp["rc"].as_i64().expect("rc"),
            "case {name}"
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stderr),
            exp["stderr"].as_str().expect("stderr"),
            "case {name}"
        );
        assert_eq!(
            std::fs::read_to_string(&msg).expect("msg"),
            exp["msg"].as_str().expect("msg"),
            "case {name}"
        );
    }
}

#[test]
fn il_note_matches_python() {
    let want = expected();
    for (case, exp) in cases()["il_note"]
        .as_array()
        .expect("cases")
        .iter()
        .zip(want["il_note"].as_array().expect("golden"))
    {
        let paths: Vec<String> = case["paths"]
            .as_array()
            .expect("paths")
            .iter()
            .map(|p| p.as_str().expect("p").to_owned())
            .collect();
        assert_eq!(
            il_note(case["sha"].as_str().expect("sha"), &paths),
            exp.as_str().expect("note")
        );
    }
    assert_eq!(
        task_ref("x (zz-T5n@1116)"),
        Some(("zz-T5n".to_owned(), Some("1116".to_owned())))
    );
}

#[test]
fn post_commit_worker_matches_python_golden() {
    let want = &expected()["worker"];
    let dir = make_repo(&serde_json::json!({}));
    let repo = dir.path();
    std::fs::write(repo.join("a.txt"), "a").expect("write");
    std::fs::create_dir_all(repo.join("dir")).expect("mkdir");
    std::fs::write(repo.join("dir/b.txt"), "b").expect("write");
    git(repo, &["add", "a.txt", "dir/b.txt"]);
    git(
        repo,
        &[
            "commit",
            "-q",
            "--no-verify",
            "-m",
            "feat: worker (zz-Tab@1116)",
        ],
    );
    let sha = String::from_utf8_lossy(&git(repo, &["rev-parse", "HEAD"]).stdout)
        .trim()
        .to_owned();
    let scripts = tempfile::tempdir().expect("tempdir");
    copy_dir(&fixture("scripts"), scripts.path());
    let out = git_env(
        Command::new(BIN)
            .arg("--repo")
            .arg(repo)
            .arg("--scripts")
            .arg(scripts.path())
            .arg("post-commit-worker"),
    )
    .current_dir(repo)
    .output()
    .expect("bin runs");
    assert_eq!(
        i64::from(out.status.code().unwrap_or(-1)),
        want["rc"].as_i64().expect("rc")
    );
    let rows = sqlite(
        &repo.join("local/cache/tasks.db"),
        "SELECT ts, kind, real, task, session, msg_id, ref, src FROM events;\n",
    );
    let golden: Vec<String> = want["events"]
        .as_array()
        .expect("events")
        .iter()
        .map(|r| {
            let cols: Vec<String> = r
                .as_array()
                .expect("row")
                .iter()
                .map(|c| match c {
                    serde_json::Value::Null => String::new(),
                    serde_json::Value::String(s) if s == "<SHA>" => sha.clone(),
                    serde_json::Value::String(s) => s.clone(),
                    other => other.to_string(),
                })
                .collect();
            cols.join("|")
        })
        .collect();
    assert_eq!(rows.lines().collect::<Vec<_>>(), golden);
    let real = repo.canonicalize().expect("realpath");
    let calls = std::fs::read_to_string(repo.join("datg-calls.jsonl")).expect("datg ran");
    let calls = calls
        .replace(&real.to_string_lossy().into_owned(), "<REPO>")
        .replace(&repo.to_string_lossy().into_owned(), "<REPO>")
        .replace(&sha[..9], "<SHA9>");
    assert_eq!(calls, want["datg_calls"].as_str().expect("calls"));
    assert_eq!(
        std::fs::read_to_string(repo.join("progress-calls.txt")).expect("progress ran"),
        want["progress"].as_str().expect("progress")
    );
}

#[test]
fn install_matches_python_golden() {
    let want = &expected()["install"];
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().canonicalize().expect("realpath");
    git(&repo, &["init", "-q"]);
    // The wrapper names the ledger's example id (code `zz`), as the golden does.
    copy_dir(&fixture("il"), &repo.join("local/il/.trusty-mpm/datg"));
    let out = Command::new(BIN)
        .arg("--repo")
        .arg(&repo)
        .args(["install", "--python"])
        .output()
        .expect("bin runs");
    assert!(out.status.success());
    let r = repo.to_string_lossy().into_owned();
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).replace(&r, "<REPO>"),
        want["stdout"].as_str().expect("stdout")
    );
    for name in ["commit-msg", "post-commit"] {
        let p = repo.join(".git/hooks").join(name);
        assert_eq!(
            std::fs::read_to_string(&p)
                .expect("hook")
                .replace(&r, "<REPO>"),
            want[name].as_str().expect("text"),
            "{name}"
        );
        use std::os::unix::fs::PermissionsExt as _;
        let exec = std::fs::metadata(&p).expect("meta").permissions().mode() & 0o111 == 0o111;
        assert_eq!(
            exec,
            want[format!("{name}-exec")].as_bool().expect("exec"),
            "{name}"
        );
    }
}

#[test]
fn shipped_commit_hooks_install_and_commit_msg() {
    let dir = make_repo(&serde_json::json!({}));
    let repo = dir.path();
    let out = Command::new(BIN)
        .arg("--repo")
        .arg(repo)
        .arg("install")
        .output()
        .expect("bin runs");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let hook = std::fs::read_to_string(repo.join(".git/hooks/commit-msg")).expect("hook");
    assert!(
        hook.contains(BIN) && hook.ends_with(" commit-msg \"$@\"\n"),
        "{hook}"
    );
    let refused = git_env(
        Command::new("git")
            .args(["commit", "-q", "--allow-empty", "-m", "no task"])
            .current_dir(repo),
    )
    .output()
    .expect("git");
    assert!(
        !refused.status.success(),
        "a message with no task id is refused"
    );
    assert!(
        String::from_utf8_lossy(&refused.stderr)
            .contains("commit rejected: the message has no task id")
    );
    git(
        repo,
        &["commit", "-q", "--allow-empty", "-m", "feat: y (zz-Tab)"],
    );
    let body =
        String::from_utf8_lossy(&git(repo, &["log", "-1", "--format=%B"]).stdout).into_owned();
    assert_eq!(
        body.trim_end(),
        "feat: y (zz-Tab@1116)\n\nTask: zz-Tab@1116\nTokens: msgs=2 out=350 since=task-start"
    );
    let usage = Command::new(BIN)
        .arg("--repo")
        .arg(repo)
        .arg("bogus")
        .output()
        .expect("bin runs");
    assert_eq!(usage.status.code(), Some(2));
}

// Failure arms of every persisted write (#12282): the stamped message and
// the installed wrappers refuse; the trailers warn and let the commit
// through; the worker's `commit` event, ledger note (datg.py) and progress
// run each report an error, the later steps still run, and the exit is 1.

/// A repo with one task commit and a scripts dir whose `datg.py` and
/// `task_progress.py` exit with the given codes (0 logs like the fixture).
fn worker_repo(datg_rc: i32, progress_rc: i32) -> (tempfile::TempDir, tempfile::TempDir) {
    let dir = make_repo(&serde_json::json!({}));
    std::fs::write(dir.path().join("a.txt"), "a").expect("write");
    git(dir.path(), &["add", "a.txt"]);
    git(
        dir.path(),
        &["commit", "-q", "--no-verify", "-m", "feat: w (zz-Tab@1116)"],
    );
    let scripts = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        scripts.path().join("datg.py"),
        format!("import sys\nopen('datg-calls.jsonl', 'a').write('x\\n')\nsys.exit({datg_rc})\n"),
    )
    .expect("datg");
    std::fs::write(
        scripts.path().join("task_progress.py"),
        format!(
            "import sys\nopen('progress-calls.txt', 'a').write('ran\\n')\nsys.exit({progress_rc})\n"
        ),
    )
    .expect("progress");
    (dir, scripts)
}

fn run_worker(repo: &Path, scripts: &Path) -> Output {
    git_env(
        Command::new(BIN)
            .arg("--repo")
            .arg(repo)
            .arg("--scripts")
            .arg(scripts)
            .arg("post-commit-worker"),
    )
    .current_dir(repo)
    .output()
    .expect("bin runs")
}

/// A directory where tasks.db should be: sqlite3 cannot open it.
fn break_tasks_db(repo: &Path) {
    std::fs::remove_file(repo.join("local/cache/tasks.db")).expect("rm db");
    std::fs::create_dir(repo.join("local/cache/tasks.db")).expect("mkdir db");
}

#[test]
fn worker_runs_every_step_after_the_event_write_fails() {
    let (dir, scripts) = worker_repo(0, 0);
    let repo = dir.path();
    break_tasks_db(repo);
    let out = run_worker(repo, scripts.path());
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(err.contains("post-commit event failed"), "{err}");
    assert!(!err.contains("skipped"), "{err}");
    assert!(
        repo.join("datg-calls.jsonl").exists(),
        "the ledger note still runs after a failed event write"
    );
    assert!(
        repo.join("progress-calls.txt").exists(),
        "task_progress.py still runs after a failed event write"
    );
}

#[test]
fn worker_runs_task_progress_after_the_ledger_update_fails() {
    let (dir, scripts) = worker_repo(1, 0);
    let out = run_worker(dir.path(), scripts.path());
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(err.contains("post-commit IL update failed"), "{err}");
    assert!(
        dir.path().join("progress-calls.txt").exists(),
        "task_progress.py still runs after a failed ledger update"
    );
}

#[test]
fn worker_reports_every_failed_step_and_exits_1() {
    let (dir, scripts) = worker_repo(1, 3);
    break_tasks_db(dir.path());
    let out = run_worker(dir.path(), scripts.path());
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    for step in ["event", "IL update", "task progress"] {
        assert!(err.contains(&format!("post-commit {step} failed")), "{err}");
    }
}

#[test]
fn worker_exits_0_when_every_step_succeeds() {
    let (dir, scripts) = worker_repo(0, 0);
    let out = run_worker(dir.path(), scripts.path());
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert!(err.is_empty(), "{err}");
    assert!(dir.path().join("datg-calls.jsonl").exists());
    assert!(dir.path().join("progress-calls.txt").exists());
}

// #12282: `post-commit` gives the detached worker an append log for its
// failure lines (the script sent them to DEVNULL).

fn run_post_commit(repo: &Path, scripts: &Path) -> Output {
    git_env(
        Command::new(BIN)
            .arg("--repo")
            .arg(repo)
            .arg("--scripts")
            .arg(scripts)
            .arg("post-commit"),
    )
    .current_dir(repo)
    .output()
    .expect("bin runs")
}

fn worker_log(repo: &Path) -> PathBuf {
    repo.join("local/cache/post-commit-worker.log")
}

/// Polls `done` every 50 ms for at most 20 s; the worker is detached.
fn wait_until(done: impl Fn() -> bool) -> bool {
    for _ in 0..400 {
        if done() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    done()
}

#[test]
fn post_commit_logs_a_failed_worker_step() {
    let (dir, scripts) = worker_repo(1, 0);
    let log = worker_log(dir.path());
    std::fs::write(&log, "torn").expect("seed a torn tail");
    let out = run_post_commit(dir.path(), scripts.path());
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let read = || std::fs::read_to_string(&log).unwrap_or_default();
    assert!(
        wait_until(|| read().contains("IL update failed")),
        "no failure line in the worker log: {:?}",
        read()
    );
    let text = read();
    assert!(
        text.starts_with("torn\npost-commit IL update failed: datg.py exited with"),
        "{text:?}"
    );
    assert!(text.ends_with('\n'), "{text:?}");
}

#[test]
fn post_commit_logs_nothing_when_the_worker_succeeds() {
    let (dir, scripts) = worker_repo(0, 0);
    let log = worker_log(dir.path());
    std::fs::write(&log, "earlier\n").expect("seed");
    let out = run_post_commit(dir.path(), scripts.path());
    assert_eq!(out.status.code(), Some(0));
    assert!(wait_until(|| dir
        .path()
        .join("progress-calls.txt")
        .exists()));
    std::thread::sleep(std::time::Duration::from_millis(500)); // the worker exits
    assert_eq!(std::fs::read_to_string(&log).expect("log"), "earlier\n");
}

#[test]
fn post_commit_fails_when_the_worker_log_cannot_be_opened() {
    let (dir, scripts) = worker_repo(0, 0);
    std::fs::create_dir(worker_log(dir.path())).expect("a dir where the log goes");
    let out = run_post_commit(dir.path(), scripts.path());
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(
        err.starts_with("post-commit: cannot open the worker log"),
        "{err}"
    );
}

/// A message file in a directory the hook cannot write.
fn locked_msg(repo: &Path, text: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let d = repo.join("locked");
    std::fs::create_dir(&d).expect("mkdir");
    let msg = d.join("MSG");
    std::fs::write(&msg, text).expect("write msg");
    std::fs::set_permissions(&msg, std::fs::Permissions::from_mode(0o444)).expect("chmod msg");
    std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o555)).expect("chmod dir");
    msg
}

fn unlock(repo: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    let _ = std::fs::set_permissions(repo.join("locked"), std::fs::Permissions::from_mode(0o755));
}

fn commit_msg(repo: &Path, msg: &Path) -> Output {
    git_env(
        Command::new(BIN)
            .arg("--repo")
            .arg(repo)
            .arg("commit-msg")
            .arg(msg),
    )
    .output()
    .expect("bin runs")
}

#[test]
fn commit_msg_refuses_when_the_stamped_message_cannot_be_written() {
    let dir = make_repo(&serde_json::json!({}));
    let msg = locked_msg(dir.path(), "feat: x (zz-Tab)\n");
    let out = commit_msg(dir.path(), &msg);
    unlock(dir.path());
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "commit hook: cannot write the stamped message\n"
    );
}

#[test]
fn commit_msg_warns_when_the_trailers_cannot_be_written() {
    let dir = make_repo(&serde_json::json!({}));
    // Already dated: no stamp write, so the trailer write is the first one.
    let msg = locked_msg(dir.path(), "feat: x (zz-Tab@1116)\n");
    let out = commit_msg(dir.path(), &msg);
    unlock(dir.path());
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "the commit goes through: {err}");
    assert!(err.starts_with("commit hook: warning:"), "{err}");
    assert!(err.contains("`Task: zz-Tab@1116`"), "{err}");
    assert!(err.contains("`Tokens: "), "{err}");
    assert_eq!(
        std::fs::read_to_string(&msg).expect("msg"),
        "feat: x (zz-Tab@1116)\n"
    );
}

#[test]
fn install_fails_when_the_hooks_dir_is_missing() {
    let dir = tempfile::tempdir().expect("tempdir"); // no `git init`: no .git/hooks
    let out = Command::new(BIN)
        .arg("--repo")
        .arg(dir.path())
        .arg("install")
        .output()
        .expect("bin runs");
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).starts_with("install failed:"));
    assert!(out.stdout.is_empty(), "nothing reported installed");
}

#[test]
fn commit_hooks_binary_refuses_outside_a_checkout() {
    let dir = tempfile::tempdir().expect("tempdir");
    let out = Command::new(BIN)
        .arg("install")
        .current_dir(dir.path())
        .output()
        .expect("bin runs");
    assert_eq!(out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("no Architect checkout (ARCHITECT.md)"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!dir.path().join(".git").exists());
}

#[test]
fn commit_hooks_binary_defaults_into_the_checkout() {
    let dir = make_repo(&serde_json::json!({}));
    let repo = dir.path().canonicalize().expect("realpath");
    std::fs::write(repo.join("ARCHITECT.md"), "x\n").expect("marker");
    let sub = repo.join("docs");
    std::fs::create_dir(&sub).expect("mkdir");
    let out = Command::new(BIN)
        .arg("install")
        .current_dir(&sub)
        .output()
        .expect("bin runs");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let hook = std::fs::read_to_string(repo.join(".git/hooks/commit-msg")).expect("hook");
    assert!(
        hook.contains(&format!("--repo \"{}\"", repo.display())),
        "{hook}"
    );
}
