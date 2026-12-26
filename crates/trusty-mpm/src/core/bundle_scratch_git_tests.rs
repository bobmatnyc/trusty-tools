//! #14174: the scratch-git guards every bundled agent receives.
//!
//! Why: an agent's scratch script went on after its clone failed. Its later
//! git commands ran in the real worktree, pushed unreviewed commits and wrote
//! a test identity into the shared config.
//! What: each deployed agent's composed body states the three guards in one
//! rule, and an example script written by that rule stops at a failed clone.
//! Test: this file.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use trusty_agents_common::agents::skill_root::compose_agent_for_deploy;

use super::*;

/// The example scratch script, written by the rule. `$1` is the repository to
/// clone and `$2` the clone's absolute path.
const GUARDED_SCRIPT: &str = r#"set -euo pipefail
export GIT_ALLOW_PROTOCOL=file
export GIT_AUTHOR_NAME=scratch GIT_AUTHOR_EMAIL=scratch@test.invalid
export GIT_COMMITTER_NAME=scratch GIT_COMMITTER_EMAIL=scratch@test.invalid
git clone -q "file://$1" "$2"
git -C "$2" commit -q --allow-empty -m scratch
git -C "$2" push -q origin HEAD:refs/heads/scratch
"#;

/// The same work without the guards, as the #14174 script did it.
const UNGUARDED_SCRIPT: &str = r#"git clone -q "file://$1" "$2"
cd "$2"
git config user.name t
git config user.email t@test.invalid
git commit -q --allow-empty -m scratch
git push -q origin HEAD:refs/heads/scratch
"#;

/// A stand-in calling repository with one commit, pushed to a local bare
/// `origin`, all under one temp root.
struct Caller {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    repo: PathBuf,
    remote: PathBuf,
}

impl Caller {
    fn new() -> Self {
        let tmp = crate::test_support::hermetic_temp_dir();
        let root = std::fs::canonicalize(tmp.path()).expect("canonical temp root");
        let caller = Self {
            repo: root.join("caller"),
            remote: root.join("remote.git"),
            _tmp: tmp,
            root,
        };
        for dir in [&caller.repo, &caller.remote] {
            std::fs::create_dir(dir).expect("repository dir");
        }
        caller.git(&caller.remote, &["init", "-q", "--bare", "-b", "main"]);
        caller.git(&caller.repo, &["init", "-q", "-b", "main"]);
        let url = format!("file://{}", caller.remote.display());
        caller.git(&caller.repo, &["remote", "add", "origin", &url]);
        caller.git(
            &caller.repo,
            &["commit", "-q", "--allow-empty", "-m", "seed"],
        );
        caller.git(&caller.repo, &["push", "-q", "origin", "main"]);
        // The unguarded script must never start inside a real repository.
        let top = caller.git(&caller.repo, &["rev-parse", "--show-toplevel"]);
        assert_eq!(Path::new(top.trim()), caller.repo);
        caller
    }

    /// `program` in `cwd` with a cleared environment that reaches neither a
    /// network remote nor any git config outside the temp root.
    fn command(&self, program: &str, cwd: &Path) -> Command {
        let mut command = Command::new(program);
        command
            .current_dir(cwd)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").expect("PATH"))
            .env("HOME", &self.root)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_CEILING_DIRECTORIES", &self.root)
            .env("GIT_ALLOW_PROTOCOL", "file")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_AUTHOR_NAME", "caller")
            .env("GIT_AUTHOR_EMAIL", "caller@test.invalid")
            .env("GIT_COMMITTER_NAME", "caller")
            .env("GIT_COMMITTER_EMAIL", "caller@test.invalid");
        command
    }

    /// Stdout of a git command that must succeed.
    fn git(&self, cwd: &Path, args: &[&str]) -> String {
        let out = self.command("git", cwd).args(args).output().expect("git");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).expect("utf-8")
    }

    /// Runs `script` from the calling repository against `source`; returns its
    /// output and git's own trace of every git command it started.
    fn run(&self, script: &str, source: &Path) -> (Output, String) {
        let trace = self.root.join("trace");
        let out = self
            .command("bash", &self.repo)
            .env("GIT_TRACE", &trace)
            .args(["-c", script, "scratch"])
            .arg(source)
            .arg(self.root.join("clone"))
            .output()
            .expect("bash");
        let trace = std::fs::read_to_string(&trace).expect("git trace");
        (out, trace)
    }

    /// Refs, `HEAD` and config bytes of the calling repository and its remote.
    fn state(&self) -> Vec<(String, String, Vec<u8>)> {
        [
            (&self.repo, self.repo.join(".git/config")),
            (&self.remote, self.remote.join("config")),
        ]
        .into_iter()
        .map(|(dir, config)| {
            (
                self.git(dir, &["for-each-ref"]),
                self.git(dir, &["rev-parse", "HEAD"]),
                std::fs::read(config).expect("config"),
            )
        })
        .collect()
    }
}

/// Why: #14174 — the guards protect a repository only if the agent gets them.
/// What: in the bytes a deploy writes for each agent, the #14174 bullet states
/// `set -euo pipefail`, `git -C` for `cd`, and the file-only protocol with the
/// identity in the environment.
/// Test: this test.
#[test]
fn every_composed_agent_states_the_scratch_git_guards_14174() {
    let stems = deployed_agent_stems();
    assert!(!stems.is_empty(), "no deployed agents found");
    for stem in &stems {
        let composed = compose_agent_for_deploy(stem, agent_assets_dir(), Path::new("/skills"))
            .unwrap_or_else(|e| panic!("compose_agent_for_deploy({stem}): {e}"));
        let rule = composed
            .split("\n- **")
            .find(|bullet| bullet.contains("(#14174)"))
            .unwrap_or_else(|| panic!("composed {stem} has no scratch-git rule (#14174)"));
        let rule = one_line(rule);
        for part in [
            "`set -euo pipefail`",
            "`git -C <absolute path>`",
            "never `cd`",
            "`export GIT_ALLOW_PROTOCOL=file`",
            "`GIT_AUTHOR_*`",
            "`GIT_COMMITTER_*`",
            "never `git config`",
        ] {
            assert!(rule.contains(part), "{stem}: rule lacks {part}: {rule}");
        }
    }
}

/// Why: #14174 — the script must stop at the failed clone, not go on in the
/// caller's repository.
/// What: from a stand-in repository, the guarded script with a missing clone
/// source fails, starts no later git command, and changes no ref or config
/// byte there or on the remote. With a good source the same script finishes,
/// so the stop comes from the failed clone.
/// Test: this test.
#[test]
fn guarded_scratch_script_stops_at_a_failed_clone_14174() {
    for forbidden in ["git config", "cd "] {
        assert!(!GUARDED_SCRIPT.contains(forbidden), "{forbidden}");
    }
    let caller = Caller::new();
    let before = caller.state();

    let (out, trace) = caller.run(GUARDED_SCRIPT, &caller.root.join("missing.git"));
    assert!(!out.status.success(), "the failed clone must stop it");
    assert!(trace.contains("git clone"), "{trace}");
    for later in ["git commit", "git push"] {
        assert!(!trace.contains(later), "`{later}` ran: {trace}");
    }
    assert_eq!(caller.state(), before);

    let source = caller.root.join("source.git");
    let from = format!("file://{}", caller.remote.display());
    let to = source.display().to_string();
    caller.git(&caller.root, &["clone", "-q", "--bare", &from, &to]);
    let (out, trace) = caller.run(GUARDED_SCRIPT, &source);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(trace.contains("git push"), "{trace}");
    caller.git(&source, &["rev-parse", "--verify", "refs/heads/scratch"]);
    assert_eq!(caller.state(), before);
}

/// Why: the test above proves nothing if its checks cannot see the damage.
/// What: the unguarded script, with the same failed clone, goes on in the
/// stand-in repository: it commits there, pushes to its remote and rewrites
/// its config, and the trace shows the later commands.
/// Test: this test.
#[test]
fn unguarded_scratch_script_changes_the_calling_repository_14174() {
    let caller = Caller::new();
    let before = caller.state();

    let (_, trace) = caller.run(UNGUARDED_SCRIPT, &caller.root.join("missing.git"));
    for later in ["git commit", "git push"] {
        assert!(trace.contains(later), "`{later}` did not run: {trace}");
    }
    let after = caller.state();
    assert_ne!(after[0].0, before[0].0, "the caller's refs must move");
    assert_ne!(after[0].2, before[0].2, "the caller's config must change");
    assert!(after[1].0.contains("refs/heads/scratch"), "{}", after[1].0);
}
