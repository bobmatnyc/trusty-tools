//! `tm launch` and bare `tm` in a bare repository git cannot read (#14431).
//!
//! Why: git says "not a git repository" for a bare repository whose `HEAD` is
//! damaged. `tm launch` took that for a plain folder and ran `git init` there
//! before the owner check, so the check saw a healthy repository without an
//! owner: the session ran without the owner policy and without a notice.
//! What: each case runs the built `tm` under a scratch `$HOME` and repos root
//! against the #10459 stub daemon, with a fake `claude` and a logging fake
//! `tmux` first on `PATH`. A refused start must leave the folder as it was,
//! byte for byte, register nothing and create no tmux session. The doctor row
//! is read before and after through the public `run_doctor`. No real daemon,
//! tmux server or Keychain is reached.
//! Test: this file IS the test; run with
//! `cargo test -p trusty-mpm --test env_serial launch_damaged_bare_14431::`.

use std::path::{Path, PathBuf};

use trusty_mpm::core::doctor::{CheckStatus, DoctorCheck};
use trusty_mpm::daemon::doctor::run_doctor;

use crate::architect_version_refusal_10459::StubDaemon;
use crate::common::damaged_bare::{GIT_ERROR, MISSING, bare, bare_without, damaged_bare, tree};
use crate::common::{stage_repo_content, tm_command_in};
use crate::owner_config_8988::EnvGuard;

/// Env vars that would move a path, a tmux server or the sandbox switch away
/// from what this test sets.
const SCRUBBED: [&str; 6] = [
    "TRUSTY_MPM_CONFIG_DIR",
    "TRUSTY_MPM_WORKSPACE_ROOT",
    "TRUSTY_SANDBOX",
    "CLAUDE_CONFIG_DIR",
    "TM_WORKSPACE_TMUX",
    "TM_CLAUDE_SANDBOX",
];

/// `tm launch <dir>` with and without `--detach`.
const LAUNCHES: [&[&str]; 2] = [&["launch"], &["launch", "--detach"]];

/// The notice of a launch whose owner git cannot tell, with no owner file.
const NOTICE: &str = "no owner config exists, so no owner policy is missed";

/// A canonical scratch root under `/tmp` with `home/`, `repos/`, `work/` and
/// `bin/` holding the fakes; `tmux.log` gets each tmux argv.
struct Scratch {
    _guard: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    repos: PathBuf,
}

/// What one `tm` run did.
struct Run {
    ok: bool,
    stdout: String,
    stderr: String,
    /// The calls that register a session.
    registered: usize,
    /// Every tmux argv, one per line.
    tmux: String,
}

impl Scratch {
    fn new() -> Self {
        let guard = tempfile::Builder::new()
            .prefix("tm-test-14431-")
            .tempdir_in("/tmp")
            .expect("scratch");
        let root = guard.path().canonicalize().expect("canonical");
        let home = root.join("home");
        let repos = root.join("repos");
        let bin = root.join("bin");
        for dir in [&home, &repos, &bin, &root.join("work")] {
            std::fs::create_dir_all(dir).expect("mkdir");
        }
        // #14431: a start that passes the git step composes the PM
        // instructions next; the scratch `$HOME` needs content for that.
        stage_repo_content(&home);
        // See #10248
        trusty_common::exec_stub::write_executable(
            &bin.join("claude"),
            "#!/bin/sh\n[ \"$1\" = --version ] && { echo '2.1.400 (Claude Code)'; exit 0; }\nexit 9\n",
        )
        .expect("fake claude");
        // `--detach` reads the pane id; every other read answers nothing.
        let tmux = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\ncase \"$*\" in\n  *has-session*) exit 1;;\n  \
             *'-p #{{pane_id}}') echo '%42';;\nesac\nexit 0\n",
            root.join("tmux.log").display()
        );
        trusty_common::exec_stub::write_executable(&bin.join("tmux"), tmux).expect("fake tmux");
        Self {
            _guard: guard,
            root,
            home,
            repos,
        }
    }

    /// Give the host one owner file, for an owner this test's folder has not.
    fn with_owner_config(self) -> Self {
        let owner = self.repos.join("acme");
        std::fs::create_dir_all(&owner).expect("owner dir");
        std::fs::write(
            owner.join(".trusty-mpm-owner.toml"),
            "[mcp]\ndeny = [\"heygen\"]\n",
        )
        .expect("owner file");
        self
    }

    /// Put a file where the repos root goes: it cannot be listed, so an owner
    /// file cannot be ruled out.
    fn with_unlistable_repos_root(self) -> Self {
        std::fs::remove_dir(&self.repos).expect("rmdir repos");
        std::fs::write(&self.repos, "not a directory").expect("repos file");
        self
    }

    /// `work/<name>`, outside the repos root.
    fn work(&self, name: &str) -> PathBuf {
        self.root.join("work").join(name)
    }

    /// Run `tm --url <stub> <args>` in `cwd` with `extra_env` set.
    fn tm(&self, cwd: &Path, args: &[&str], extra_env: &[(&str, &str)]) -> Run {
        let sock = self.root.join("sock");
        let log = self.root.join("tmux.log");
        // A second run in one scratch root starts with its own stub and log.
        let _ = std::fs::remove_dir_all(&sock);
        let _ = std::fs::remove_file(&log);
        std::fs::create_dir_all(&sock).expect("sock dir");
        let daemon = StubDaemon::start(&sock);
        let path = format!(
            "{}:{}",
            self.root.join("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut cmd = tm_command_in(&self.home);
        for key in SCRUBBED {
            cmd.env_remove(key);
        }
        let out = cmd
            .arg("--url")
            .arg(&daemon.url)
            .args(args)
            .current_dir(cwd)
            .stdin(std::process::Stdio::null())
            .env("TRUSTY_MPM_REPOS_ROOT", &self.repos)
            .env("TRUSTY_MPM_SOCKET", &daemon.socket)
            .env("PATH", path)
            .env("TM_DISABLE_SPAWN_DISCLAIM", "1")
            // #5784: the scratch-home tmux gate; every tmux call hits the fake.
            .env("TRUSTY_MPM_ALLOW_HOST_STATE", "1")
            .envs(extra_env.iter().copied())
            .output()
            .expect("spawn tm");
        Run {
            ok: out.status.success(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            registered: daemon
                .calls()
                .iter()
                .filter(|c| *c == "mpm.sessions.register" || *c == "mpm.sessions.connect")
                .count(),
            tmux: std::fs::read_to_string(&log).unwrap_or_default(),
        }
    }

    /// Run `tm <launch args> <dir>`.
    fn launch(&self, args: &[&str], dir: &Path) -> Run {
        let dir = dir.to_str().expect("utf-8 scratch path");
        let mut argv = args.to_vec();
        argv.push(dir);
        self.tm(&self.root, &argv, &[])
    }

    /// The `owner_config` row `tm doctor` gives for `dir`.
    async fn doctor_row(&self, dir: &Path) -> DoctorCheck {
        trusty_mpm::daemon::doctor_launchd_process_type::override_launch_agents_dir(
            self.home.join("no-launch-agents"),
        );
        let _env = EnvGuard::install(&self.home, &self.repos);
        run_doctor(Some(dir), Some(&self.repos), &[], None)
            .await
            .checks
            .into_iter()
            .find(|c| c.name == "owner_config")
            .expect("tm doctor has an owner_config row")
    }
}

/// `run` failed with the git error and the reason a policy could be missed,
/// and left `dir` as it was, no registration and no tmux session.
fn assert_refused(what: &str, run: &Run, at_risk: &str, dir: &Path, before: &Tree) {
    // First the folder: on the unfixed tm this names the `.git` it created.
    let new: Vec<PathBuf> = tree(dir)
        .into_iter()
        .filter(|entry| !before.contains(entry))
        .map(|(path, _)| path)
        .collect();
    assert_eq!(
        new,
        Vec::<PathBuf>::new(),
        "{what} wrote in the folder; stderr: {}",
        run.stderr
    );
    assert_eq!(&tree(dir), before, "{what} removed a file");
    assert!(!run.ok, "{what} must fail; stderr: {}", run.stderr);
    for needle in [GIT_ERROR, "owner launch policy refused", at_risk] {
        assert!(run.stderr.contains(needle), "{what}: {}", run.stderr);
    }
    assert_eq!(run.registered, 0, "{what} registered a session");
    assert!(!run.tmux.contains("new-session"), "{what}: {}", run.tmux);
}

/// A [`tree`] listing.
type Tree = Vec<(PathBuf, Option<Vec<u8>>)>;

/// `run` started one session.
fn assert_started(what: &str, run: &Run) {
    assert!(run.ok, "{what} must start; stderr: {}", run.stderr);
    assert_eq!(run.registered, 1, "{what}: {}", run.stderr);
    assert!(run.tmux.contains("new-session"), "{what}: {}", run.tmux);
    assert!(run.tmux.contains("--launch-spec"), "{what}: {}", run.tmux);
}

/// Point 1: with an owner config on the host, a launch in a damaged bare
/// repository fails with the git error and changes nothing. The folder below
/// the repository's root is in the same repository.
#[test]
fn a_launch_in_a_damaged_bare_repository_is_refused_before_any_write_14431() {
    let s = Scratch::new().with_owner_config();
    let repo = damaged_bare(&s.work("tool.git"));
    let before = tree(&repo);
    for dir in [repo.clone(), repo.join("refs")] {
        for args in LAUNCHES {
            let what = format!("tm {args:?} in {}", dir.display());
            let run = s.launch(args, &dir);
            assert_refused(&what, &run, ".trusty-mpm-owner.toml exists", &repo, &before);
        }
    }
}

/// Point 1, Fail-Open Check: a repos root that cannot be listed does not rule
/// an owner config out, so the launch is refused the same way.
#[test]
fn a_launch_in_a_damaged_bare_repository_is_refused_when_the_repos_root_is_unreadable_14431() {
    let s = Scratch::new().with_unlistable_repos_root();
    let repo = damaged_bare(&s.work("tool.git"));
    let before = tree(&repo);
    for args in LAUNCHES {
        let run = s.launch(args, &repo);
        assert_refused(&format!("tm {args:?}"), &run, "cannot read", &repo, &before);
    }
}

/// Point 2: with no owner config there is no policy to miss, so the launch
/// goes ahead, says so, and still creates no repository.
#[test]
fn a_launch_in_a_damaged_bare_repository_starts_with_a_notice_without_an_owner_config_14431() {
    for args in LAUNCHES {
        let s = Scratch::new();
        let repo = damaged_bare(&s.work("tool.git"));
        let run = s.launch(args, &repo);
        let what = format!("tm {args:?}");
        assert!(
            !repo.join(".git").exists(),
            "{what} ran git init; stderr: {}",
            run.stderr
        );
        assert_started(&what, &run);
        for needle in [NOTICE, GIT_ERROR] {
            assert!(run.stderr.contains(needle), "{what}: {}", run.stderr);
        }
        if args.contains(&"--detach") {
            assert!(run.stdout.contains("pane=%42"), "{what}: {}", run.stdout);
        }
    }
}

/// Point 3: bare `tm` in a pane that names a managed session the daemon does
/// not know is the other start that reaches the `git init`.
#[test]
fn bare_tm_in_a_damaged_bare_repository_follows_the_launch_rule_14431() {
    let pane = [(
        "TM_MANAGED_SESSION_ID",
        "14431000-0000-4000-8000-000000000000",
    )];

    let s = Scratch::new().with_owner_config();
    let repo = damaged_bare(&s.work("tool.git"));
    let before = tree(&repo);
    let run = s.tm(&repo, &[], &pane);
    assert_refused(
        "bare tm",
        &run,
        ".trusty-mpm-owner.toml exists",
        &repo,
        &before,
    );

    let s = Scratch::new();
    let repo = damaged_bare(&s.work("tool.git"));
    let run = s.tm(&repo, &[], &pane);
    assert!(
        !repo.join(".git").exists(),
        "bare tm ran git init; stderr: {}",
        run.stderr
    );
    assert_started("bare tm", &run);
    assert!(run.stderr.contains(NOTICE), "{}", run.stderr);
}

/// Point 4: a folder that is no repository keeps its `git init`, also when an
/// owner config exists, and a readable bare repository keeps having none.
#[test]
fn a_plain_folder_still_gets_its_git_init_14431() {
    let s = Scratch::new().with_owner_config();
    let empty = s.work("empty");
    let ordinary = s.work("ordinary");
    for dir in [&empty, &ordinary] {
        std::fs::create_dir_all(dir).expect("mkdir");
    }
    std::fs::write(ordinary.join("notes.txt"), "notes\n").expect("notes");
    for dir in [&empty, &ordinary] {
        let run = s.launch(&["launch", "--detach"], dir);
        assert_started(&dir.display().to_string(), &run);
        assert!(dir.join(".git").is_dir(), "{}", run.stderr);
        assert!(
            run.stderr.contains("tm: initialized git in"),
            "{}",
            run.stderr
        );
    }

    let healthy = bare(&s.work("healthy.git"));
    let run = s.launch(&["launch", "--detach"], &healthy);
    assert_started("a healthy bare repository", &run);
    assert!(!healthy.join(".git").exists(), "{}", run.stderr);
}

/// Point 5: `tm doctor` gives one answer before and after the launch, and it
/// is what the launch does.
#[tokio::test]
async fn tm_doctor_agrees_with_the_launch_before_and_after_it_14431() {
    let s = Scratch::new().with_owner_config();
    let repo = damaged_bare(&s.work("tool.git"));
    let before = s.doctor_row(&repo).await;
    assert_eq!(before.status, CheckStatus::Fail, "{}", before.message);
    assert!(before.message.contains("refused"), "{}", before.message);
    assert!(before.message.contains(GIT_ERROR), "{}", before.message);
    let run = s.launch(&["launch", "--detach"], &repo);
    let after = s.doctor_row(&repo).await;
    assert_eq!(after.message, before.message, "launch: {}", run.stderr);
    assert_eq!(after.status, before.status);
    assert!(!run.ok, "doctor said refused; stderr: {}", run.stderr);

    let s = Scratch::new();
    let repo = damaged_bare(&s.work("tool.git"));
    let before = s.doctor_row(&repo).await;
    assert_eq!(before.status, CheckStatus::Warn, "{}", before.message);
    assert!(before.message.contains("notice"), "{}", before.message);
    let run = s.launch(&["launch", "--detach"], &repo);
    let after = s.doctor_row(&repo).await;
    assert_eq!(after.message, before.message, "launch: {}", run.stderr);
    assert_eq!(after.status, before.status);
    assert!(run.ok, "doctor said it starts; stderr: {}", run.stderr);
    assert!(run.stderr.contains(NOTICE), "{}", run.stderr);
}

/// Points 1 and 5 for a repository that lost files instead of having a broken
/// `HEAD`: `tm doctor` says the launch is refused, and the launch is.
#[tokio::test]
async fn a_launch_in_a_bare_repository_with_missing_parts_is_refused_14431() {
    let s = Scratch::new().with_owner_config();
    for missing in MISSING {
        let repo = bare_without(&s.work(&format!("no-{}.git", missing.join("-"))), missing);
        let before = tree(&repo);
        let row = s.doctor_row(&repo).await;
        assert_eq!(
            row.status,
            CheckStatus::Fail,
            "{missing:?}: {}",
            row.message
        );
        assert!(row.message.contains(GIT_ERROR), "{}", row.message);
        let run = s.launch(&["launch", "--detach"], &repo);
        assert_refused(
            &format!("tm launch without {missing:?}"),
            &run,
            ".trusty-mpm-owner.toml exists",
            &repo,
            &before,
        );
        let after = s.doctor_row(&repo).await;
        assert_eq!(after.message, row.message);
    }
}

/// Point 2 for missing parts: with no owner config the launch starts with the
/// notice and creates no repository.
#[test]
fn a_launch_in_a_bare_repository_with_missing_parts_starts_with_a_notice_14431() {
    for missing in &MISSING[..3] {
        let s = Scratch::new();
        let repo = bare_without(&s.work("tool.git"), missing);
        let run = s.launch(&["launch", "--detach"], &repo);
        let what = format!("tm launch without {missing:?}");
        assert!(!repo.join(".git").exists(), "{what} ran git init");
        assert_started(&what, &run);
        for needle in [NOTICE, GIT_ERROR] {
            assert!(run.stderr.contains(needle), "{what}: {}", run.stderr);
        }
    }
}

/// Point 3 for missing parts: bare `tm` follows the launch.
#[test]
fn bare_tm_in_a_bare_repository_with_missing_parts_is_refused_14431() {
    let s = Scratch::new().with_owner_config();
    let repo = bare_without(&s.work("tool.git"), &["HEAD"]);
    let before = tree(&repo);
    let id = "14431000-0000-4000-8000-000000000001";
    let run = s.tm(&repo, &[], &[("TM_MANAGED_SESSION_ID", id)]);
    assert_refused(
        "bare tm",
        &run,
        ".trusty-mpm-owner.toml exists",
        &repo,
        &before,
    );
}

/// Point 4: names a bare repository uses do not make an ordinary folder one.
#[test]
fn a_folder_with_names_of_a_bare_repository_still_gets_its_git_init_14431() {
    let s = Scratch::new().with_owner_config();
    let dir = s.work("ordinary");
    std::fs::create_dir_all(dir.join("refs")).expect("refs");
    std::fs::create_dir_all(dir.join("objects")).expect("objects");
    std::fs::write(dir.join("config"), "[core]\nname = demo\n").expect("config");
    let run = s.launch(&["launch", "--detach"], &dir);
    assert_started("an ordinary folder", &run);
    assert!(dir.join(".git").is_dir(), "{}", run.stderr);
}
