//! Read a checkout's `origin` remote without mistaking a git failure for none (#4734).
//!
//! Why: [`get_origin_url`] is plain git plumbing, but it lived in
//! `daemon::managed_routes::inproject`, which the `daemon` feature gates, while
//! the always-on `core::remote_mode` calls it — so a plain
//! `--no-default-features` build failed to compile (#9776). `inproject`
//! re-exports it, so every existing path still resolves.
//! What: [`get_origin_url`] and its guard `ensure_repo_rooted_at`.
//! Test: `get_origin_url_returns_none_for_non_git`,
//! `get_origin_url_errors_when_discovery_escapes_to_a_parent_repo` (in
//! `inproject`'s tests).

use std::path::{Path, PathBuf};

use crate::core::bounded_proc::BoundedError;

/// Confirm git reads the repository rooted at `path`, when one is rooted there.
///
/// Why: `git config --get` answers from whatever repository DISCOVERY finds,
/// and discovery walks straight past a `.git` it cannot read — which hides two
/// faults the exit code cannot express (#4734). A `.git` directory at mode 000
/// with no repo above it exits **1 with empty stderr**, identical to "no origin
/// remote"; the same `.git` nested inside another repo exits **0 with the
/// PARENT repo's origin**, which would have the daemon provision a managed
/// clone of the wrong repository. Neither shows up in the exit code or in
/// stderr, so the exit-code split alone cannot catch them and no amount of
/// stderr matching would either.
/// What: `path/.git` existing means a repository is rooted at `path`, so git's
/// own `rev-parse --show-toplevel` must name `path` back. A failure to answer,
/// or an answer naming a different directory, is `Err`. When `path/.git` does
/// NOT exist the check is skipped, which keeps the two legitimate cases
/// working: `path` is not in a repo at all (the caller's read exits 1, a true
/// `Ok(None)`), or `path` is a subdirectory of a repo, where discovering the
/// enclosing repo is exactly what callers want. `--show-toplevel` rather than
/// the git dir because a linked worktree's git dir lives under the main
/// checkout while its toplevel is the worktree itself — and tm creates linked
/// worktrees, so that case is load-bearing.
/// Test: `get_origin_url_errors_when_the_git_dir_is_unreadable`,
/// `get_origin_url_errors_when_discovery_escapes_to_a_parent_repo`,
/// `get_origin_url_reads_a_linked_worktree`.
fn ensure_repo_rooted_at(path: &Path) -> Result<(), String> {
    if !path.join(".git").exists() {
        return Ok(());
    }

    let mut cmd = trusty_common::git::command_in(path);
    cmd.args(["rev-parse", "--show-toplevel"]);
    // #12689: bounded; a timeout is `Err`, and in a doctor row `Unknown`.
    let out = crate::core::doctor_bounded::run_git_probe(cmd)
        .map_err(|e| probe_error("rev-parse --show-toplevel", path, &e))?;

    if !out.status.success() {
        return Err(format!(
            "'{}' has a .git entry but git cannot read a repository there: {}",
            path.display(),
            out.stderr.trim()
        ));
    }

    let toplevel = PathBuf::from(out.stdout.trim());
    let rooted_here = std::fs::canonicalize(&toplevel)
        .ok()
        .zip(std::fs::canonicalize(path).ok())
        .is_some_and(|(found, want)| found == want);
    if !rooted_here {
        return Err(format!(
            "'{}' has a .git entry but git resolved the repository to '{}'; refusing to \
             answer with another repository's remote",
            path.display(),
            toplevel.display()
        ));
    }
    Ok(())
}

/// The error a failed origin `git` read surfaces, naming the call (#12689).
///
/// Why: `tm launch` prints this string as its refusal; a timeout must name the
/// `git` call that hung and its budget, so the operator knows what to probe.
/// What: `` `git <call>` in '<path>' `` then, for a timeout, "did not answer
/// within <n> s and was killed", else the [`BoundedError`] text.
/// Test: `a_timed_out_origin_read_names_the_git_call_and_budget_12689`.
fn probe_error(call: &str, path: &Path, e: &BoundedError) -> String {
    match e {
        BoundedError::TimedOut => format!(
            "`git {call}` in '{}' did not answer within {} s and was killed (#12689)",
            path.display(),
            crate::core::doctor_bounded::git_probe_budget().as_secs()
        ),
        other => format!("`git {call}` in '{}' {other}", path.display()),
    }
}

/// Read the `remote.origin.url` from a git repository at `path`.
///
/// Why: the in-project spawn path needs the remote URL to determine the
/// `owner/repo` identity and locate the matching base clone. Before #4734 this
/// returned a bare `Option`, so "this repo has no `origin` remote" and "git
/// could not answer at all" were the same value, and every caller read it as
/// the former — `tm launch` and the guided default told the operator a repo
/// they could not read had no remote, or was not a GitHub project, and sent
/// them to `tm connect` for a checkout that is fine.
/// What: guards with [`ensure_repo_rooted_at`], then runs
/// `git -C <path> config --get remote.origin.url` and keeps apart the outcomes
/// git distinguishes by exit code. Exit 0 yields `Ok(Some(url))`, or `Ok(None)`
/// when the configured value is empty. Exit 1 is git-config's "the key is not
/// set" answer, so it yields `Ok(None)` — both a plain non-git directory and a
/// repo with no `origin` land there, which is why this split changes no
/// existing caller's behaviour on a healthy machine (a multi-valued `origin`,
/// the one working setup that could have regressed into `Err`, exits 0).
/// Anything else — a spawn failure, or a fatal exit such as 128 for an
/// unreadable `.git/config`, a dangling gitdir pointer, or a `safe.directory`
/// ownership refusal — is `Err`, for the caller to fail closed on.
/// Test: `get_origin_url_returns_none_for_non_git`,
/// `get_origin_url_returns_none_for_repo_without_origin`,
/// `get_origin_url_handles_a_multi_valued_origin`,
/// `get_origin_url_reads_a_linked_worktree`,
/// `get_origin_url_errors_when_git_config_is_unreadable`,
/// `get_origin_url_errors_when_the_git_dir_is_unreadable`,
/// `get_origin_url_errors_when_discovery_escapes_to_a_parent_repo` (unit);
/// `try_inproject_spawn_errors_when_git_cannot_read_the_remote`
/// (`tests/inproject_git_failure.rs`).
pub fn get_origin_url(path: &Path) -> Result<Option<String>, String> {
    // #4734: the exit code alone cannot separate "no origin remote" from "git
    // never read the repo rooted here" — see `ensure_repo_rooted_at`.
    ensure_repo_rooted_at(path)?;
    read_origin(trusty_common::git::command_in(path), path)
}

/// [`get_origin_url`] for the git directory of a bare repository.
///
/// Why: git reads a bare repository only when the call names it. Without the
/// name it reports "no origin", which would pass for an unpinned project.
/// What: names `git_dir` in both calls. `git config` also reports "no origin"
/// for a directory that is no repository, so `rev-parse` must first confirm
/// that git reads one there; any failure is `Err`.
/// Test: `start_bare_shape_with_an_unproven_account_is_refused`,
/// `start_bare_shape_that_git_cannot_read_is_refused`.
pub(crate) fn origin_url_of_bare(git_dir: &Path) -> Result<Option<String>, String> {
    let named = || {
        let mut cmd = trusty_common::git::command_in(git_dir);
        cmd.arg("--git-dir=.");
        cmd
    };
    let mut cmd = named();
    cmd.args(["rev-parse", "--git-dir"]);
    let out = crate::core::doctor_bounded::run_git_probe(cmd)
        .map_err(|e| probe_error("rev-parse --git-dir", git_dir, &e))?;
    if !out.status.success() {
        return Err(format!(
            "git cannot read a repository in '{}': {}",
            git_dir.display(),
            out.stderr.trim()
        ));
    }
    read_origin(named(), git_dir)
}

/// The `origin` URL of the repository git finds from `dir`.
///
/// Why: [`get_origin_url`] requires a work tree where `.git` is, and a folder
/// whose `.git` is bare has none, though its origin is readable (#14431).
/// What: the plain read. The caller has already established that git reads the
/// nearest repository (`harness_root::try_harness_root_for`).
/// Test: `every_bare_layout_belongs_to_its_origin_owner_14431`.
pub(crate) fn origin_url_from(dir: &Path) -> Result<Option<String>, String> {
    let cmd = crate::session_manager::worktree_safety::git_command(dir, &[]);
    read_origin(cmd, dir)
}

/// Run `config --get remote.origin.url` on `cmd`, a git call for `path`, and
/// read its exit code as [`get_origin_url`] documents.
fn read_origin(mut cmd: std::process::Command, path: &Path) -> Result<Option<String>, String> {
    cmd.args(["config", "--get", "remote.origin.url"]);
    // #12689: bounded; a timeout is `Err` (never "no origin"), and in a
    // doctor row `Unknown`.
    let out = crate::core::doctor_bounded::run_git_probe(cmd)
        .map_err(|e| probe_error("config --get remote.origin.url", path, &e))?;

    match out.status.code() {
        Some(0) => {
            let url = out.stdout.trim().to_string();
            Ok(if url.is_empty() { None } else { Some(url) })
        }
        Some(1) => Ok(None),
        Some(code) => Err(format!(
            "`git config --get remote.origin.url` failed in '{}' (exit {code}): {}",
            path.display(),
            out.stderr.trim()
        )),
        None => Err(format!(
            "`git config --get remote.origin.url` was killed by a signal in '{}'",
            path.display()
        )),
    }
}

/// The `owner/repo` the `origin` remote names, read through [`get_origin_url`].
///
/// Why (#12689): two doctor rows read the identity through
/// `trusty_common::github_path::derive_github_path`, whose `git` has no bound
/// and which maps every failure to "no origin". A hung `git` held the doctor's
/// runtime past its row, and an unreadable repository read as "not applicable".
/// What: `Ok(None)` for no `origin` or a non-GitHub URL; `Err` when git could
/// not answer (a timeout, or a `.git` git does not resolve to `path`), for the
/// caller to report as not known.
/// Test: `lag_is_unknown_when_the_git_dir_is_not_rooted_here_12689`,
/// `lag_kills_a_hung_git_at_its_budget_12689`.
pub fn origin_github_path(
    path: &Path,
) -> Result<Option<trusty_common::github_path::GithubPath>, String> {
    Ok(get_origin_url(path)?.and_then(|url| trusty_common::github_path::parse_github_path(&url)))
}

/// The URLs git will really use for `origin`, after `insteadOf` rewrites.
///
/// Why: `remote.origin.url` is the stored text; git fetches from the URL that
/// `url.<base>.insteadOf` rewrites it to, and pushes to `remote.origin.pushurl`
/// or the `pushInsteadOf` rewrite. Classifying the stored text mistook an https
/// origin that git reaches over ssh for a gh-pinnable one (#9160).
/// What: `git remote get-url origin` (fetch) or `git remote get-url --push
/// origin`; one URL per line, since `pushurl` may repeat. A git failure or an
/// empty answer is `Err` so the caller fails closed.
/// Test: `an_insteadof_ssh_rewrite_is_never_pinned`,
/// `a_push_url_rewritten_to_ssh_is_never_pinned_for_publish`,
/// `an_unreadable_origin_refuses_without_proving`.
pub(crate) fn effective_remote_urls(path: &Path, push: bool) -> Result<Vec<String>, String> {
    let mut cmd = trusty_common::git::command_in(path);
    cmd.args(["remote", "get-url"]);
    if push {
        cmd.arg("--push");
    }
    let out = cmd.arg("origin").output().map_err(|e| {
        format!(
            "could not run `git remote get-url` in '{}': {e}",
            path.display()
        )
    })?;
    if !out.status.success() {
        return Err(format!(
            "`git remote get-url{}` failed in '{}': {}",
            if push { " --push" } else { "" },
            path.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let urls: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect();
    if urls.is_empty() {
        return Err(format!(
            "git reported no URL for origin in '{}'",
            path.display()
        ));
    }
    Ok(urls)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #12689: a timed-out origin read names the `git` call and the 10 s
    /// non-doctor budget in the error `tm launch` prints.
    #[test]
    fn a_timed_out_origin_read_names_the_git_call_and_budget_12689() {
        let path = Path::new("/tmp/repo");
        for call in [
            "config --get remote.origin.url",
            "rev-parse --show-toplevel",
        ] {
            let msg = probe_error(call, path, &BoundedError::TimedOut);
            assert!(msg.contains(&format!("`git {call}`")), "{msg}");
            assert!(msg.contains("within 10 s"), "{msg}");
            assert!(msg.contains("/tmp/repo"), "{msg}");
        }
    }
}
