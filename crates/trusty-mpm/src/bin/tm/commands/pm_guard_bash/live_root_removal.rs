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
//! #12231: a delete target is judged in every directory a `cd` branch may
//! leave, and a recursive delete whose target the guard cannot expand is
//! refused for every caller ([`rm_targets`]).
//!
//! Residual, stated rather than hidden: the target is read from the command
//! text with `cd` tracking, as the sibling worktree and delete rules read it. A
//! removal inside a script file the command only runs (`bash cleanup.sh`) — the
//! shape of the 2026-11-29 incident — is invisible to any text rule.
//!
//! Test: `live_root_removal_tests.rs`; end to end,
//! `pm_guard_refuses_removing_a_live_sessions_root_12224`.

#[path = "live_root_removal_rm.rs"]
mod rm_targets;
#[path = "live_root_removal_vars.rs"]
mod vars;
// #13814: a wildcard delete under a shared temp root; `pm_guard_min` runs it too.
#[path = "shared_temp_wildcard.rs"]
pub(crate) mod shared_temp_wildcard;

use std::path::{Path, PathBuf};

use trusty_mpm::session_manager::live_roots::{Census, removal_refusal};

use super::super::main_checkout::cd_tracking::cd_destination;
use super::super::main_checkout::git_verb_targets_with_tail;
use super::super::shell_groups::{self, Step};
use super::super::shell_lex;
use super::super::{DeleteTarget, PathEnv, evaluate_destructive_delete_command, unresolved_target};
use super::{is_worktree_remove, removal_target_path};
use crate::commands::hook_rewrite::first_command_token;
use trusty_mpm::core::guard_policy::{self, GuardPolicy};

/// [`evaluate_live_root_removal`] against the real census: this user's session
/// store and tmux servers.
///
/// Test: `pm_guard_refuses_removing_a_live_sessions_root_12224`.
fn live_root_removal_deny(command: &str, cwd: &Path) -> Option<String> {
    // #13887: the census reads the session store and tmux, off the text clock.
    evaluate_live_root_removal(
        command,
        cwd,
        &crate::commands::pm_guard_bash::io_islands::live_roots,
    )
}

/// The guard's delete rules, in order (#12224, #13814, #4031).
///
/// Why: the live-root rule must run before the destructive-root denylist, or
/// an `rm -rf` of a live `.worktrees/` entry is refused without naming who
/// holds it. One call site in `pm_guard` keeps that file under its SLOC cap.
/// What: the live-root refusal under [`guard_policy::LIVE_ROOT_REMOVAL`]; else
/// a shared-temp wildcard delete (#13814); else the denylist's class. Both
/// deny under [`guard_policy::DESTRUCTIVE_DELETE`], with the worktree class
/// waived for the Architect (#8878 D5), unchanged.
/// Test: `pm_guard_refuses_removing_a_live_sessions_root_12224`,
/// `pm_guard_denies_destructive_delete_of_a_worktree_root`,
/// `pm_guard_refuses_a_wildcard_delete_under_a_shared_temp_root_13814`.
pub(crate) fn delete_refusal(
    command: &str,
    cwd: &Path,
    is_architect: bool,
) -> Option<(&'static GuardPolicy, String)> {
    // #13887: the rule's text work counts on the deadline's text clock.
    let _text = crate::commands::pm_guard_text_clock::stretch();
    if let Some(reason) = live_root_removal_deny(command, cwd) {
        return Some((&guard_policy::LIVE_ROOT_REMOVAL, reason));
    }
    // #13814: a wildcard under `/tmp` or `/var/folders/*/*/T/` reaches other
    // sessions' files; refused for every caller, after the live-root rule.
    if let Some(reason) = shared_temp_wildcard::shared_temp_wildcard_refusal(command, cwd) {
        return Some((&guard_policy::DESTRUCTIVE_DELETE, reason));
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
/// `git worktree remove` outside the accepted form ([`accepted_form`]) — a
/// non-literal or `..` operand, or more than one `-C` — refuses before the
/// census is taken.
/// Test: `refuses_worktree_remove_of_a_live_sessions_root_naming_it_12224`,
/// `refuses_worktree_remove_of_a_live_panes_cwd_naming_it_12224`,
/// `refuses_with_and_without_force_12224`,
/// `refuses_a_live_root_named_second_after_and_12224`,
/// `refuses_a_live_root_reached_through_a_cd_branch_12224`,
/// `refuses_a_variable_removal_target_12224`,
/// `refuses_rm_of_a_live_root_naming_it_12224`,
/// `an_unanswerable_census_refuses_12224`,
/// `allows_removals_no_live_root_uses_12224`,
/// `refuses_a_recursive_delete_through_an_unresolved_expansion_12231`.
pub(crate) fn evaluate_live_root_removal(
    command: &str,
    cwd: &Path,
    census: &dyn Fn() -> Census,
) -> Option<String> {
    evaluate_live_root_removal_in(command, cwd, &PathEnv::from_process(), census)
}

/// [`evaluate_live_root_removal`] with the environment as data, so a test can
/// pin `$TMPDIR`, `$TMP` and `$HOME` (#12231, see [`PathEnv`]).
fn evaluate_live_root_removal_in(
    command: &str,
    cwd: &Path,
    env: &PathEnv,
    census: &dyn Fn() -> Census,
) -> Option<String> {
    // #9127: a removal the shell-group walk cannot place has no knowable
    // target, so it refuses for every caller rather than guessing one.
    if let Some(reason) = shell_groups::unplaced_git_verb_reason(command, is_worktree_remove) {
        return Some(reason);
    }
    // #12224 DIRECT-AC3: the raw operands, before anything resolves them.
    if let Some(reason) = raw_operand_refusal(command) {
        return Some(reason);
    }
    let candidates = match candidate_targets(command, cwd, env) {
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
/// perform, and when a recursive delete does the same (#12231,
/// [`rm_targets::delete_verb_targets`]). The `cd` and `git -C` directories of
/// a `git worktree remove` are judged raw, earlier, by [`raw_operand_refusal`].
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
/// `refuses_a_recursive_delete_of_a_live_root_through_a_cd_branch_12231`.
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
        if !out.contains(&target) {
            out.push(target);
        }
    }
    // #12231: every directory a `cd` branch may leave, and a recursive delete
    // through an unresolved expansion refuses.
    for target in rm_targets::delete_verb_targets(command, cwd, env)? {
        // #13887: disk reads, off the text clock.
        let checkout = crate::commands::pm_guard_text_clock::outside(|| {
            target.is_dir() && target.join(".git").exists()
        });
        if checkout && !out.contains(&target) {
            out.push(target);
        }
    }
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
         the removal is refused for every caller. Write the worktree path out in full. {}",
        accepted_form()
    )
}

/// The refusal for a `git worktree remove` target the guard cannot resolve.
fn unresolved_removal_reason(token: &str, expansion: &str) -> String {
    format!(
        "Removal denied — `git worktree remove {token}` names its target through the \
         unresolved shell expansion `{expansion}`. The guard cannot tell whether that path is a \
         live tm session's project root or a live tmux pane's working directory, so it refuses \
         the removal for every caller. Write the worktree path out in full. {}",
        accepted_form()
    )
}

/// The one form of `git worktree remove` the live-root rule judges, named by
/// every refusal of this rule that is not a census verdict (#12224).
fn accepted_form() -> String {
    format!(
        "Accepted form: one `git worktree remove <path>` per command, run from the repository \
         root with a plain relative path (or the absolute path written out); the path and \
         every `cd` or `git -C` directory hold nothing but {SAFE_TARGET_SET}, with at most \
         one `-C` and no `..` component."
    )
}

/// Whether `token` has a `..` path component.
fn has_parent_component(token: &str) -> bool {
    token.split('/').any(|c| c == "..")
}

/// The refusal for a raw operand outside the accepted form; `what` quotes the
/// operand as written and `why` says what is wrong with it.
fn operand_refusal(what: &str, why: &str) -> String {
    format!(
        "Removal denied — {what} {why}. The guard judges a worktree removal against live tm \
         sessions and tmux panes only in the accepted form, so the removal is refused for every \
         caller. {}",
        accepted_form()
    )
}

/// Why `operand`, a raw `cd` or `-C` directory or a removal target, is outside
/// the accepted form; `None` when it is a plain literal path with no `..`.
fn raw_operand_fault(operand: &str) -> Option<&'static str> {
    if !is_plain_literal_path(operand) {
        Some("is not a plain literal path")
    } else if has_parent_component(operand) {
        Some("holds a `..` component")
    } else {
        None
    }
}

/// Judge the RAW operands of every `git worktree remove`, before any
/// resolution or normalization (#12224 delta critic, DIRECT-AC3).
///
/// Why: lexical normalization lets a `..` cancel a non-literal component, so
/// `cd "$X/.." && git worktree remove ta` resolved to a plain directory; and
/// git applies repeated `-C` flags cumulatively while the shared walk keeps
/// only the last one.
/// What: walks the command's steps in order. Each `cd` operand before a
/// removal, each `-C` operand of the removal and its target must be a plain
/// literal path with no `..`; a bare `cd` or `cd -` names no directory and is
/// refused; more than one `-C` is refused, not folded. Every `cd` before the
/// removal is judged, including one a subshell scoped away (fail closed).
/// Test: `refuses_a_cd_into_an_expansion_parent_12224`,
/// `refuses_a_dash_c_substitution_parent_12224`,
/// `refuses_a_repeated_dash_c_ending_at_dot_12224`,
/// `refuses_a_repeated_dash_c_with_a_glob_12224`,
/// `refuses_two_plain_dash_c_flags_12224`,
/// `refuses_a_parent_component_in_the_target_12224`,
/// `refuses_a_plain_cd_parent_12224`,
/// `judges_a_single_plain_dash_c_through_the_census_12224`.
fn raw_operand_refusal(command: &str) -> Option<String> {
    let mut cds: Vec<(String, Option<String>)> = Vec::new();
    for step in shell_groups::grouped_steps(command).steps {
        let Step::Command(text) = step else {
            continue;
        };
        let trimmed = text.trim();
        if first_command_token(trimmed).as_deref() == Some("cd") {
            cds.push((trimmed.to_string(), cd_destination(trimmed)));
            continue;
        }
        let Some((argv, _)) = shell_lex::git_subcommand_candidates(trimmed) else {
            continue;
        };
        let Some(at) = (0..argv.len()).find(|&i| is_worktree_remove(&argv[i], &argv[i + 1..]))
        else {
            continue;
        };
        if let Some(reason) = removal_operands_refusal(&cds, &argv, at) {
            return Some(reason);
        }
    }
    None
}

/// The refusal for one removal at `argv[at]`, given the `cd`s before it.
fn removal_operands_refusal(
    cds: &[(String, Option<String>)],
    argv: &[String],
    at: usize,
) -> Option<String> {
    for (segment, dest) in cds {
        match dest.as_deref() {
            None | Some("-") => {
                return Some(operand_refusal(
                    &format!("`{segment}` before `git worktree remove`"),
                    "changes to a directory the command does not name",
                ));
            }
            Some(dest) => {
                if let Some(why) = raw_operand_fault(dest) {
                    return Some(operand_refusal(
                        &format!("`cd {dest}` before `git worktree remove`"),
                        why,
                    ));
                }
            }
        }
    }
    let dash_c: Vec<Option<&String>> = (0..at)
        .filter(|&i| argv[i] == "-C")
        .map(|i| argv.get(i + 1).filter(|_| i + 1 < at))
        .collect();
    if dash_c.len() > 1 {
        return Some(operand_refusal(
            &format!("`{}`", argv[..at + 2].join(" ")),
            "carries more than one `-C`, which git applies cumulatively",
        ));
    }
    if let Some(op) = dash_c.first() {
        let op = op.map_or("", String::as_str);
        if let Some(why) = raw_operand_fault(op).or(op.is_empty().then_some("is empty")) {
            return Some(operand_refusal(
                &format!("the `git -C {op}` directory"),
                why,
            ));
        }
    }
    let target = argv[at + 2..]
        .iter()
        .find(|t| !t.starts_with('-') && !t.is_empty())?;
    // A non-literal target keeps the refusal `candidate_targets` gives it.
    (is_plain_literal_path(target) && has_parent_component(target)).then(|| {
        operand_refusal(
            &format!("`git worktree remove {target}`"),
            "holds a `..` component",
        )
    })
}

#[cfg(test)]
#[path = "live_root_removal_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "live_root_removal_replay_tests.rs"]
mod replay_tests;
