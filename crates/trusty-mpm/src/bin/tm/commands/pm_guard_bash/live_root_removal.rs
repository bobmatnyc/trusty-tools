//! `tm hook --pm-guard` — never remove a live session's root (#12224).
//!
//! Why: on 2026-11-29 a merged-branch cleanup ran `git worktree remove` on
//! `.worktrees/ta`, the project root of the live session tm-ta. The PM was
//! exempt from every worktree-removal rule, and `version-control`'s ADR-0057
//! re-checks asked only who was dispatched into the tree, never which session
//! or tmux pane stood in it.
//! What: [`evaluate_live_root_removal`] finds what a command would delete — the
//! target of a `git worktree remove`, with or without `--force`, and each
//! `rm`/`rmdir`/`unlink`/`find -delete` target that is an existing checkout (a
//! directory holding `.git`) — and refuses when the census names a live
//! session root or a live pane's directory at or under it. It binds every
//! caller, the PM and the Architect included. A census that could not be taken
//! refuses ([`removal_refusal`]'s fail-closed arm), and so does a removal the
//! shell-group walk cannot place (#9127). The census is taken only
//! when the command names such a target, so ordinary commands pay nothing.
//!
//! Residual, stated rather than hidden: the target is read from the command
//! text with `cd` tracking, as the sibling worktree and delete rules read it. A
//! removal inside a script file the command only runs (`bash cleanup.sh`) — the
//! shape of the 2026-11-29 incident — is invisible to any text rule.
//!
//! Test: `live_root_removal_tests.rs`; end to end,
//! `pm_guard_refuses_removing_a_live_sessions_root_12224`.

use std::path::{Path, PathBuf};

use trusty_mpm::session_manager::live_roots::{Census, live_roots, removal_refusal};

use super::super::destructive_delete::{DELETE_VERBS, delete_targets, verb_name};
use super::super::main_checkout::git_verb_targets_with_tail;
use super::super::shell_groups;
use super::super::{
    DeleteTarget, PathEnv, evaluate_destructive_delete_command, resolve_target_path,
    split_shell_segments, unresolved_target,
};
use super::{is_worktree_remove, removal_target_path};
use crate::commands::hook_rewrite::first_command_token;
use trusty_mpm::core::guard_policy::{self, GuardPolicy};

/// [`evaluate_live_root_removal`] against the real census: this user's session
/// store and tmux servers.
///
/// Test: `pm_guard_refuses_removing_a_live_sessions_root_12224`.
fn live_root_removal_deny(command: &str, cwd: &Path) -> Option<String> {
    let framework_root = trusty_mpm::core::config_base::framework_root_dir();
    evaluate_live_root_removal(command, cwd, &|| live_roots(framework_root.as_deref()))
}

/// The guard's two delete rules, in order (#12224, #4031).
///
/// Why: the live-root rule must run before the destructive-root denylist, or
/// an `rm -rf` of a live `.worktrees/` entry is refused without naming who
/// holds it. One call site in `pm_guard` keeps that file under its SLOC cap.
/// What: the live-root refusal under [`guard_policy::LIVE_ROOT_REMOVAL`]; else
/// the denylist's class under [`guard_policy::DESTRUCTIVE_DELETE`], with the
/// worktree class waived for the Architect (#8878 D5), unchanged.
/// Test: `pm_guard_refuses_removing_a_live_sessions_root_12224`,
/// `pm_guard_denies_destructive_delete_of_a_worktree_root`.
pub(crate) fn delete_refusal(
    command: &str,
    cwd: &Path,
    is_architect: bool,
) -> Option<(&'static GuardPolicy, String)> {
    if let Some(reason) = live_root_removal_deny(command, cwd) {
        return Some((&guard_policy::LIVE_ROOT_REMOVAL, reason));
    }
    let class = evaluate_destructive_delete_command(command, cwd)?;
    if class == DeleteTarget::Worktree && is_architect {
        return None;
    }
    Some((
        &guard_policy::DESTRUCTIVE_DELETE,
        class.reason().to_string(),
    ))
}

/// Refuse a command that would delete a live session's root or a live pane's
/// working directory.
///
/// Why: see the module doc. `census` is a parameter so tests supply a fixed
/// one and production supplies `live_roots`.
/// What: `None` when the command deletes no candidate, or when the census names
/// nothing at or under any candidate; otherwise the deny reason, which names
/// every holder found, or quotes why the census could not be taken. A
/// `git worktree remove` target that does not resolve to a literal path
/// refuses before the census is taken.
/// Test: `refuses_worktree_remove_of_a_live_sessions_root_naming_it_12224`,
/// `refuses_worktree_remove_of_a_live_panes_cwd_naming_it_12224`,
/// `refuses_with_and_without_force_12224`,
/// `refuses_a_live_root_named_second_after_and_12224`,
/// `refuses_a_live_root_reached_through_a_cd_branch_12224`,
/// `refuses_a_variable_removal_target_12224`,
/// `refuses_rm_of_a_live_root_naming_it_12224`,
/// `an_unanswerable_census_refuses_12224`,
/// `allows_removals_no_live_root_uses_12224`.
pub(crate) fn evaluate_live_root_removal(
    command: &str,
    cwd: &Path,
    census: &dyn Fn() -> Census,
) -> Option<String> {
    // #9127: a removal the shell-group walk cannot place has no knowable
    // target, so it refuses for every caller rather than guessing one.
    if let Some(reason) = shell_groups::unplaced_git_verb_reason(command, is_worktree_remove) {
        return Some(reason);
    }
    let candidates = match candidate_targets(command, cwd, &PathEnv::from_process()) {
        Ok(candidates) => candidates,
        Err(reason) => return Some(reason),
    };
    if candidates.is_empty() {
        return None;
    }
    let census = census();
    let detail = candidates
        .iter()
        .find_map(|target| removal_refusal(target, &census))?;
    Some(format!(
        "Removal denied — {detail} A directory a live tm session uses as its project root, or \
         a live tmux pane's working directory, is never removed by any caller, with or without \
         `--force`. End that session or move that pane first, or report this path and refusal \
         to the PM and stop. `rm -rf` on the directory is not the workaround."
    ))
}

/// The directories `command` would delete that could be a live root.
///
/// What: every `git worktree remove` target, in every segment and every
/// directory a skippable `cd` may leave (#9146) — that verb only ever names a
/// checkout. A delete verb's target only when it is an existing directory
/// holding a `.git` entry: a file or a plain directory is no project root,
/// and leaving them out keeps the census off ordinary cleanup. `Err` with the
/// refusal when a `git worktree remove` target holds a character outside
/// [`SAFE_TARGET_SET`], or resolves through an expansion the guard cannot
/// perform, or runs in a `cd`/`git -C` directory whose part beyond the real
/// cwd holds such a character.
/// Test: `refuses_a_live_root_named_second_after_and_12224`,
/// `refuses_a_live_root_named_second_after_semicolon_12224`,
/// `refuses_a_live_root_reached_through_a_cd_branch_12224`,
/// `refuses_a_variable_removal_target_12224`,
/// `refuses_a_command_substitution_removal_target_12224`,
/// `refuses_a_glob_removal_target_12224`,
/// `refuses_a_glob_or_brace_in_any_component_12224`,
/// `refuses_a_star_target_12224`, `refuses_a_question_mark_target_12224`,
/// `refuses_a_bracket_target_12224`, `refuses_a_brace_target_12224`,
/// `refuses_a_paren_target_12224`, `refuses_a_pipe_target_12224`,
/// `refuses_a_quoted_dollar_target_12224`,
/// `refuses_an_unlisted_hash_target_12224`,
/// `judges_plain_literal_targets_through_the_census_12224`,
/// `refuses_a_glob_cd_directory_12224`,
/// `refuses_a_group_dash_c_directory_12224`,
/// `judges_a_plain_cd_parent_through_the_census_12224`.
fn candidate_targets(command: &str, cwd: &Path, env: &PathEnv) -> Result<Vec<PathBuf>, String> {
    let mut out = Vec::new();
    // #12224 critic r5: every removal, not only the first one in the command.
    for (_, dir, tail) in git_verb_targets_with_tail(command, cwd, env, is_worktree_remove) {
        let Some((token, target)) = removal_target_path(&tail, &dir) else {
            continue;
        };
        // #12224: fail closed. A deny-list of shell characters kept missing
        // one (`*?[`, then `{`, then zsh `(`/`|`), so only a plain literal
        // path reaches the census.
        if !is_plain_literal_path(&token) {
            return Err(non_literal_removal_reason(&token));
        }
        // #12224 critic r5: a `cd "$x"` before the removal leaves `$x` in the
        // resolved directory even when the token itself is plain.
        if let Some(unresolved) = unresolved_target(&target) {
            return Err(unresolved_removal_reason(&token, &unresolved.token));
        }
        // #12224 delta critic: `cd .wor* && git worktree remove ta` keeps the
        // glob in the directory. Judge what the command adds to the real cwd.
        let added = beyond_cwd(&dir, cwd);
        if !is_plain_literal_path(&added) {
            return Err(non_literal_directory_reason(&token, &added));
        }
        if !out.contains(&target) {
            out.push(target);
        }
    }
    out.extend(
        delete_verb_targets(command, cwd, env)
            .into_iter()
            .filter(|p| p.is_dir() && p.join(".git").exists()),
    );
    Ok(out)
}

/// The characters a `git worktree remove` target may hold and still be judged
/// by the live-root census, stated once for the check and the refusal (#12224).
///
/// Why: a target the shell would rewrite matches no live root as written and
/// then expands to one, and a list of characters to refuse kept missing one.
/// What: the safe set is ASCII letters and digits, `/`, `.`, `_`, `-`, `+` and
/// a space. Bash and zsh treat none of them as glob, brace, quote, variable or
/// history syntax, so the path the guard reads is the path the shell removes.
/// Everything else is refused, `~`, `@`, `,`, `:`, `=` and non-ASCII letters
/// included: `~` and a leading `=` expand, and the rest are left out because
/// they gain nothing an ordinary worktree path needs. Expanded variables such
/// as `$HOME` are refused too; the path must be written out in full.
/// Test: `refuses_an_unlisted_hash_target_12224`,
/// `judges_plain_literal_targets_through_the_census_12224`.
const SAFE_TARGET_SET: &str = "ASCII letters and digits, `/`, `.`, `_`, `-`, `+` and a space";

/// Whether every character of `token` is in [`SAFE_TARGET_SET`].
fn is_plain_literal_path(token: &str) -> bool {
    token
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | '+' | ' '))
}

/// The refusal for a target holding a character outside [`SAFE_TARGET_SET`].
fn non_literal_removal_reason(token: &str) -> String {
    format!(
        "Removal denied — `git worktree remove {token}` is not a plain literal path. The guard \
         judges a worktree-remove target against live tm sessions and tmux panes only when it \
         holds nothing but {SAFE_TARGET_SET}; any other character may be a shell expansion, so \
         the removal is refused for every caller. Write the worktree path out in full, one \
         `git worktree remove /abs/path` per tree."
    )
}

/// The components of `dir` past its longest common prefix with `cwd`, joined.
///
/// Why: the real cwd is not the command's to choose, so a repository path
/// holding `@` or `~` must not refuse every removal; only the part the command
/// itself adds through `cd` or `git -C` is judged.
fn beyond_cwd(dir: &Path, cwd: &Path) -> String {
    let shared = dir
        .components()
        .zip(cwd.components())
        .take_while(|(a, b)| a == b)
        .count();
    dir.components()
        .skip(shared)
        .collect::<PathBuf>()
        .to_string_lossy()
        .into_owned()
}

/// The refusal for a `cd` or `git -C` directory holding a character outside
/// [`SAFE_TARGET_SET`].
fn non_literal_directory_reason(token: &str, added: &str) -> String {
    format!(
        "Removal denied — `git worktree remove {token}` runs in a directory the command \
         reaches through `{added}`, which is not a plain literal path. The guard judges a \
         worktree removal against live tm sessions and tmux panes only when every directory \
         the command changes into holds nothing but {SAFE_TARGET_SET}; any other character \
         may be a shell expansion, so the removal is refused for every caller. Run from the \
         repository root with a plain relative path, one `git worktree remove <path>` per \
         tree."
    )
}

/// The refusal for a `git worktree remove` target the guard cannot resolve.
fn unresolved_removal_reason(token: &str, expansion: &str) -> String {
    format!(
        "Removal denied — `git worktree remove {token}` names its target through the \
         unresolved shell expansion `{expansion}`. The guard cannot tell whether that path is a \
         live tm session's project root or a live tmux pane's working directory, so it refuses \
         the removal for every caller. Write the worktree path out in full, one \
         `git worktree remove /abs/path` per tree."
    )
}

/// Every delete-verb target in `command`, resolved against a `cd`-tracked
/// directory, the way the destructive-delete rule resolves them.
fn delete_verb_targets(command: &str, cwd: &Path, env: &PathEnv) -> Vec<PathBuf> {
    let mut effective = cwd.to_path_buf();
    let mut out = Vec::new();
    for segment in split_shell_segments(command) {
        let trimmed = segment.trim();
        let Some(argv) = shlex::split(trimmed) else {
            continue;
        };
        if first_command_token(trimmed).as_deref() == Some("cd") {
            if let Some(dest) = argv.get(1) {
                effective = resolve_target_path(dest, &effective, env);
            }
            continue;
        }
        let Some(at) = argv
            .iter()
            .position(|tok| DELETE_VERBS.contains(&verb_name(tok)))
        else {
            continue;
        };
        for target in delete_targets(verb_name(&argv[at]), &argv[at + 1..]) {
            out.push(resolve_target_path(&target, &effective, env));
        }
    }
    out
}

#[cfg(test)]
#[path = "live_root_removal_tests.rs"]
mod tests;
