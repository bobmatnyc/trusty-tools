//! #14174: the scratch-git guards every bundled agent receives.
//!
//! Why: an agent's scratch script went on after its clone failed. Its later
//! git commands ran in the real worktree, pushed unreviewed commits and wrote
//! a test identity into the shared config.
//! What: each deployed agent's composed body states the three guards in one
//! rule, and an example script written by that rule, and the disposable-clone
//! recipe in `git-workflow`, stop at a failed clone.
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
        std::fs::write(caller.repo.join("work"), "committed").expect("work file");
        caller.git(&caller.repo, &["add", "work"]);
        caller.git(&caller.repo, &["commit", "-q", "-m", "seed"]);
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

    /// Runs `script` under `bash -x` from the calling repository against
    /// `source`. `bash -x` shows each command the shell starts; git's own trace
    /// misses a `git -C` that dies on a missing directory.
    fn run(&self, script: &str, source: &Path) -> Output {
        self.command("bash", &self.repo)
            .args(["-x", "-c", script, "scratch"])
            .arg(source)
            .arg(self.root.join("clone"))
            .output()
            .expect("bash")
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

/// The commands `bash -x` shows after `git clone`; panics if none started.
fn after_clone(out: &Output) -> Vec<String> {
    let stderr = String::from_utf8_lossy(&out.stderr);
    let mut commands = stderr.lines().filter_map(|line| line.strip_prefix("+ "));
    assert!(
        commands.any(|command| command.starts_with("git clone")),
        "no clone started: {stderr}"
    );
    commands.map(str::to_owned).collect()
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
/// source fails, starts no later command, and changes no ref or config byte
/// there or on the remote. With a good source the same script finishes, so the
/// stop comes from the failed clone.
/// Test: this test.
#[test]
fn guarded_scratch_script_stops_at_a_failed_clone_14174() {
    for forbidden in ["git config", "cd "] {
        assert!(!GUARDED_SCRIPT.contains(forbidden), "{forbidden}");
    }
    let caller = Caller::new();
    let before = caller.state();

    let out = caller.run(GUARDED_SCRIPT, &caller.root.join("missing.git"));
    assert!(!out.status.success(), "the failed clone must stop it");
    assert_eq!(after_clone(&out), Vec::<String>::new());
    assert_eq!(caller.state(), before);

    let source = caller.root.join("source.git");
    let from = format!("file://{}", caller.remote.display());
    let to = source.display().to_string();
    caller.git(&caller.root, &["clone", "-q", "--bare", &from, &to]);
    let out = caller.run(GUARDED_SCRIPT, &source);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    caller.git(&source, &["rev-parse", "--verify", "refs/heads/scratch"]);
    assert_eq!(caller.state(), before);
}

/// Why: the stop check above must be able to fail.
/// What: without its `set` line, the guarded script starts both later git
/// commands after the failed clone, and `after_clone` reports them.
/// Test: this test.
#[test]
fn scratch_script_without_the_set_line_does_not_stop_14174() {
    let script = GUARDED_SCRIPT.replace("set -euo pipefail\n", "");
    assert_ne!(script, GUARDED_SCRIPT);
    let caller = Caller::new();

    let later = after_clone(&caller.run(&script, &caller.root.join("missing.git")));
    let git: Vec<_> = later.iter().filter(|c| c.starts_with("git -C")).collect();
    assert_eq!(git.len(), 2, "commit and push must both start: {later:?}");
}

/// Why: the state checks above prove nothing if they cannot see the damage.
/// What: the unguarded script, with the same failed clone, goes on in the
/// stand-in repository: it commits there, pushes to its remote and rewrites
/// its config.
/// Test: this test.
#[test]
fn unguarded_scratch_script_changes_the_calling_repository_14174() {
    let caller = Caller::new();
    let before = caller.state();

    caller.run(UNGUARDED_SCRIPT, &caller.root.join("missing.git"));
    let after = caller.state();
    assert_ne!(after[0].0, before[0].0, "the caller's refs must move");
    assert_ne!(after[0].2, before[0].2, "the caller's config must change");
    assert!(after[1].0.contains("refs/heads/scratch"), "{}", after[1].0);
}

/// Why: #14174 — `BASE-AGENT.md` sends agents to the disposable-clone recipe,
/// whose failed clone let the revert run in the agent's own worktree.
/// What: the shipped recipe carries the guards and no `cd`. With a missing
/// source it starts nothing after the clone and keeps the caller's refs,
/// config and uncommitted edit. With a good source it reverts in the clone,
/// reaches the gate, and deletes the clone.
/// Test: this test.
#[test]
fn disposable_clone_recipe_stops_at_a_failed_clone_14174() {
    let recipe = skill_text("skills/git-workflow.md")
        .split_once("### Disposable Clone for Revert/Bisect Experiments")
        .and_then(|(_, section)| section.split_once("```bash\n"))
        .and_then(|(_, block)| block.split_once("```"))
        .map(|(recipe, _)| recipe)
        .expect("the recipe's bash block");
    let guards = "set -euo pipefail\nexport GIT_ALLOW_PROTOCOL=file\n";
    assert!(recipe.starts_with(guards), "{recipe}");
    assert!(!recipe.contains("cd "), "{recipe}");

    let caller = Caller::new();
    let work = caller.repo.join("work");
    std::fs::write(&work, "uncommitted").expect("edit");
    let before = caller.state();
    // `echo` stands in for the gate, so the test starts no build tool.
    let script = |source: &Path| {
        [
            ("<worktree>", source.display().to_string()),
            ("<scratch>", caller.root.display().to_string()),
            ("<pre-fix-sha>", "HEAD".to_owned()),
            ("<paths>", "work".to_owned()),
            ("make -C", "echo".to_owned()),
        ]
        .iter()
        .fold(recipe.to_owned(), |script, (from, to)| {
            assert!(script.contains(from), "the recipe has no `{from}`");
            script.replace(from, to)
        })
    };
    let unchanged = || {
        assert_eq!(caller.state(), before);
        assert_eq!(std::fs::read(&work).expect("work file"), b"uncommitted");
    };

    let missing = caller.root.join("missing");
    let out = caller.run(&script(&missing), &missing);
    assert!(!out.status.success(), "the failed clone must stop it");
    assert_eq!(after_clone(&out), Vec::<String>::new());
    unchanged();

    let out = caller.run(&script(&caller.repo), &caller.repo);
    let later = after_clone(&out);
    assert!(out.status.success(), "{later:?}");
    for step in ["git -C", "echo"] {
        assert!(later.iter().any(|c| c.starts_with(step)), "{later:?}");
    }
    assert!(!caller.root.join("revert-clone").exists(), "clone kept");
    unchanged();
}
