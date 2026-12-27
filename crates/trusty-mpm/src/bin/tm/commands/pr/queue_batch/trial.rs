//! Trial merges that leave the repository untouched (#14240).
//!
//! Why: `git merge-tree --write-tree` and `git fetch` both write objects, and
//! a fetch also writes refs and `FETCH_HEAD`.
//! What: [`Scratch`] is a bare repository in a temporary directory. It borrows
//! the checkout's objects through `objects/info/alternates`, which git only
//! reads, and takes every write itself. Dropping it removes the directory, on
//! an error too. A batch build ([`super::rollup`]) makes its commits there as
//! well; only [`Scratch::export`] and [`create_branch`] write to the checkout.
//! Test: `git_*` in `tests.rs`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context as _, anyhow, bail, ensure};
use trusty_mpm::core::bounded_proc::run_bounded;

use super::CALL_LIMIT;
use super::input::is_full_sha;
use super::select::{Merged, Repo};

/// A disposable repository beside the checkout.
pub(super) struct Scratch {
    dir: tempfile::TempDir,
    base: String,
}

/// `git <args>` in `dir`, with no inherited repository redirect.
fn git(dir: &Path, args: &[&str]) -> Command {
    let mut cmd = trusty_common::git::command();
    cmd.args(["--no-optional-locks", "-C"]).arg(dir).args(args);
    trusty_common::git::remove_redirects(&mut cmd);
    cmd.env("GIT_TERMINAL_PROMPT", "0").stdin(Stdio::null());
    cmd
}

/// [`git`] in the bare repository `dir` itself, named with `--git-dir`.
///
/// #14240: `trusty_common::git` sets `safe.bareRepository=explicit`, so git
/// refuses a bare repository that only `-C` points at.
/// Test: `git_trial_merges`.
fn git_bare(dir: &Path, args: &[&str]) -> Command {
    git(dir, &[&["--git-dir=."][..], args].concat())
}

/// Run `cmd`: its exit code, stdout, and a message naming a failure.
///
/// #14240: past [`CALL_LIMIT`] git and its helpers are killed as one process
/// group, and the call is an error.
/// Test: `git_a_stalled_fetch_ends_and_leaves_no_child`.
fn run(cmd: Command, what: &str) -> anyhow::Result<(Option<i32>, String, String)> {
    run_within(cmd, &format!("git {what}"), CALL_LIMIT)
}

#[cfg(test)]
thread_local! {
    /// Every command this module started on this thread.
    pub(super) static STARTED: std::cell::RefCell<Vec<Vec<String>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// [`run`] for any program, named `what` in a message, with its own `limit`.
pub(super) fn run_within(
    cmd: Command,
    what: &str,
    limit: Duration,
) -> anyhow::Result<(Option<i32>, String, String)> {
    #[cfg(test)]
    STARTED.with_borrow_mut(|all| {
        let words = std::iter::once(cmd.get_program()).chain(cmd.get_args());
        all.push(words.map(|w| w.to_string_lossy().into_owned()).collect());
    });
    let out = run_bounded(cmd, limit).map_err(|e| anyhow!("`{what}` {e}"))?;
    ensure!(
        !out.stdout.contains(char::REPLACEMENT_CHARACTER),
        "`{what}` printed text that is not UTF-8"
    );
    let failure = format!("`{what}` failed ({}): {}", out.status, out.stderr.trim());
    Ok((out.status.code(), out.stdout, failure))
}

/// Run `cmd` and require exit 0.
fn ok(cmd: Command, what: &str) -> anyhow::Result<String> {
    let (code, stdout, failure) = run(cmd, what)?;
    ensure!(code == Some(0), "{failure}");
    Ok(stdout)
}

/// Who commits a batch.
pub(super) struct Identity {
    name: String,
    email: String,
}

impl Identity {
    /// The identity git uses in `checkout`, which must be a GitHub noreply one.
    ///
    /// Test: `build_refuses_an_address_that_is_not_noreply`.
    pub(super) fn of(checkout: &Path) -> anyhow::Result<Self> {
        let read = |key: &str| {
            let value = ok(git(checkout, &["config", "--get", key]), key);
            value.map(|v| v.trim().to_string())
        };
        let (name, email) = (read("user.name")?, read("user.email")?);
        ensure!(
            email.ends_with("@users.noreply.github.com"),
            "`user.email` is not a users.noreply.github.com address, and the commits would carry it"
        );
        Ok(Self { name, email })
    }
}

/// Is there a branch `name`, or one below it, in `checkout`?
pub(super) fn branch_exists(checkout: &Path, name: &str) -> anyhow::Result<bool> {
    let args = ["for-each-ref", "--format=%(refname)", name];
    Ok(!ok(git(checkout, &args), "for-each-ref")?.trim().is_empty())
}

/// Create the branch `name` at `commit`; git refuses when it exists.
///
/// Test: `build_never_moves_an_existing_branch`.
pub(super) fn create_branch(checkout: &Path, name: &str, commit: &str) -> anyhow::Result<()> {
    // The zero sha is git's "must not exist yet", checked under its own lock.
    let zero = "0".repeat(40);
    let args = ["update-ref", "--no-deref", name, commit, &zero];
    ok(git(checkout, &args), "update-ref").map(|_| ())
}

impl Scratch {
    /// Open a scratch repository on `checkout` and fetch `base` and `shas`.
    ///
    /// # Errors
    ///
    /// `checkout` is no git checkout or has no `origin`, the fetch fails, or a
    /// commit is still absent after it.
    ///
    /// Test: `run_prints_the_same_bytes_and_changes_nothing`,
    /// `git_a_commit_that_cannot_be_fetched_is_an_error`.
    pub(super) fn open(checkout: &Path, base: &str, shas: &[&str]) -> anyhow::Result<Self> {
        let url = ok(
            git(checkout, &["remote", "get-url", "origin"]),
            "remote get-url origin",
        )?;
        let scratch = Self::borrow(checkout, base)?;
        let mut args = vec!["fetch", "--quiet", "--no-tags", url.trim(), base];
        args.extend(shas);
        ok(git_bare(scratch.dir.path(), &args), "fetch")?;
        scratch.require(shas, "is absent after the fetch")?;
        Ok(scratch)
    }

    /// [`Scratch::open`] with the commits `checkout` already has, and no fetch.
    ///
    /// #14240: a replay reads nothing from GitHub, and `origin` is GitHub.
    ///
    /// # Errors
    ///
    /// `checkout` is no git checkout, or lacks a commit.
    ///
    /// Test: `replay_a_missing_commit_is_an_error`.
    pub(super) fn open_offline(checkout: &Path, base: &str, shas: &[&str]) -> anyhow::Result<Self> {
        let scratch = Self::borrow(checkout, base)?;
        scratch.require(
            shas,
            "is not in this checkout, and a replay fetches nothing",
        )?;
        Ok(scratch)
    }

    /// An empty scratch repository that reads the objects of `checkout`.
    fn borrow(checkout: &Path, base: &str) -> anyhow::Result<Self> {
        let objects = ok(
            git(
                checkout,
                &[
                    "rev-parse",
                    "--path-format=absolute",
                    "--git-path",
                    "objects",
                ],
            ),
            "rev-parse",
        )?;
        let dir = tempfile::tempdir().context("cannot create a scratch directory")?;
        // #14240: a user's template can bring an `info/attributes`.
        let init = git(dir.path(), &["init", "--quiet", "--bare", "--template="]);
        ok(Self::plain(init), "init")?;
        let info = dir.path().join("objects/info");
        std::fs::create_dir_all(&info)
            .and_then(|()| std::fs::write(info.join("alternates"), &objects))
            .context("cannot write the scratch alternates")?;
        Ok(Self {
            dir,
            base: base.to_string(),
        })
    }

    /// Every commit the merges need is here; `missing` says why one is not.
    fn require(&self, shas: &[&str], missing: &str) -> anyhow::Result<()> {
        for sha in std::iter::once(&self.base.as_str()).chain(shas) {
            self.git(&["cat-file", "-e", &format!("{sha}^{{commit}}")])
                .with_context(|| format!("commit {sha} {missing}"))?;
        }
        Ok(())
    }

    /// A command in the scratch repository, free of the user's configuration:
    /// a merge or diff setting there must not change the answer.
    fn command(&self, args: &[&str]) -> Command {
        Self::plain(git_bare(self.dir.path(), args))
    }

    /// `cmd` without the configuration, attributes and `GIT_*` variables of the
    /// user and the system.
    ///
    /// Why: `* merge=union` in a user's attributes turns a conflict into a clean
    /// merge. Git reads that file from its default place even with no global
    /// configuration, so `core.attributesFile` must name another one.
    /// Test: `git_user_attributes_and_templates_do_not_change_a_merge`.
    fn plain(mut cmd: Command) -> Command {
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("GIT_") {
                cmd.env_remove(name);
            }
        }
        cmd.env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "core.attributesFile")
            .env("GIT_CONFIG_VALUE_0", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0");
        cmd
    }

    fn git(&self, args: &[&str]) -> anyhow::Result<String> {
        ok(self.command(args), &args.join(" "))
    }

    /// Is `sha` on the base branch?
    ///
    /// Test: `git_reads_ancestry_and_changed_paths`.
    pub(super) fn is_on_base(&self, sha: &str) -> anyhow::Result<bool> {
        let args = ["merge-base", "--is-ancestor", sha, &self.base];
        let (code, _, failure) = run(self.command(&args), &args.join(" "))?;
        match code {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => bail!("{failure}"),
        }
    }

    /// A commit of `tree` on the one parent `parent`.
    pub(super) fn commit(
        &self,
        tree: &str,
        parent: &str,
        message: &str,
        who: &Identity,
    ) -> anyhow::Result<String> {
        let mut cmd = self.command(&["commit-tree", tree, "-p", parent, "-m", message]);
        for role in ["AUTHOR", "COMMITTER"] {
            cmd.env(format!("GIT_{role}_NAME"), &who.name)
                .env(format!("GIT_{role}_EMAIL"), &who.email)
                .env_remove(format!("GIT_{role}_DATE"));
        }
        let commit = ok(cmd, "commit-tree")?.trim().to_string();
        ensure!(is_full_sha(&commit), "`git commit-tree` named no commit");
        Ok(commit)
    }

    /// A clean checkout of `head` inside the scratch directory.
    ///
    /// Why: `test_gate.py plan` reads a checkout, and `git worktree add` would
    /// write to the user's repository.
    /// Test: `build_makes_one_commit_per_member_with_the_selected_trees`.
    pub(super) fn check_out(&self, head: &str) -> anyhow::Result<PathBuf> {
        let top = self.dir.path().join("checkout");
        std::fs::create_dir(&top).context("cannot create the plan checkout")?;
        let init = git(&top, &["init", "--quiet", "--template="]);
        ok(Self::plain(init), "init")?;
        let info = top.join(".git/objects/info");
        let objects = self.dir.path().join("objects");
        std::fs::create_dir_all(&info)
            .and_then(|()| {
                std::fs::write(info.join("alternates"), format!("{}\n", objects.display()))
            })
            .context("cannot write the plan checkout's alternates")?;
        let checkout = git(&top, &["checkout", "--quiet", "--detach", head]);
        ok(Self::plain(checkout), "checkout")?;
        Ok(top)
    }

    /// Copy `commit` and what it needs into `checkout`, with no ref for it.
    ///
    /// Test: `build_makes_one_commit_per_member_with_the_selected_trees`.
    pub(super) fn export(&self, checkout: &Path, commit: &str) -> anyhow::Result<()> {
        let name = "refs/heads/batch";
        self.git(&["update-ref", name, commit])?;
        let from = self.dir.path().to_string_lossy();
        let args = [
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-write-fetch-head",
            "--no-recurse-submodules",
            &from,
            name,
        ];
        ok(git(checkout, &args), "fetch").map(|_| ())
    }

    /// Remove the scratch directory, reporting a failure to do so.
    pub(super) fn close(self) -> anyhow::Result<()> {
        self.dir
            .close()
            .context("cannot remove the scratch repository")
    }
}

impl Repo for Scratch {
    fn changed_paths(&self, head: &str) -> anyhow::Result<Vec<String>> {
        let range = format!("{}...{head}", self.base);
        let out = self.git(&["diff", "--name-only", "--no-renames", "-z", &range])?;
        Ok(nul_list(&out))
    }

    /// Exit 1 with a tree id on stdout is a conflict; git also exits 1 for a
    /// commit it cannot merge, and prints no tree then.
    ///
    /// Test: `git_trial_merges`, `git_a_failed_merge_is_an_error`.
    fn trial(&self, onto: &str, head: &str) -> anyhow::Result<Merged> {
        let args = [
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            "-z",
            onto,
            head,
        ];
        let (code, stdout, failure) = run(self.command(&args), &args.join(" "))?;
        let mut fields = nul_list(&stdout).into_iter();
        let tree = fields.next().filter(|t| is_full_sha(t));
        match (code, tree) {
            (Some(0), Some(tree)) => {
                let args = ["commit-tree", &tree, "-p", onto, "-p", head, "-m", "trial"];
                let mut cmd = self.command(&args);
                for who in ["AUTHOR", "COMMITTER"] {
                    cmd.env(format!("GIT_{who}_NAME"), "tm")
                        .env(format!("GIT_{who}_EMAIL"), "tm@localhost")
                        .env(format!("GIT_{who}_DATE"), "2000-01-01T00:00:00Z");
                }
                let commit = ok(cmd, "commit-tree")?.trim().to_string();
                ensure!(is_full_sha(&commit), "`git commit-tree` named no commit");
                Ok(Merged::Clean { commit, tree })
            }
            (Some(1), Some(_)) => Ok(Merged::Conflict(fields.collect())),
            _ => bail!("{failure}"),
        }
    }
}

/// The non-empty fields of a NUL-separated list.
fn nul_list(out: &str) -> Vec<String> {
    out.split('\0')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}
