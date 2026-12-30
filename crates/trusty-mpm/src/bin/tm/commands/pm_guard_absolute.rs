//! The absolute rules over a call's command and write target, once per reading.
//!
//! Why: these rules bind the PM and every agent alike, so `pm_guard` runs them
//! ahead of its exemptions. #14108: each must judge every reading of a command,
//! so they stand in one function that [`deny_every_reading`] calls for each.
//! What: moved out of `pm_guard`, order and comments unchanged. A refusal is
//! printed and audited here; the caller stops on `true`.
//! Test: `tests/tm_hook_pm_guard.rs`, `tests/tm_hook_command_forms_14108.rs`.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::commands::pm_guard_architect_envfile::gate_secret_file_read;
use crate::commands::pm_guard_bash::plain_reading::{
    Reading, UNREADABLE_REASON, met_unread, readings,
};
use crate::commands::pm_guard_bash::worktree_remove::live_root_removal::delete_refusal;
use crate::commands::pm_guard_bash::{
    Questions, deny_linked_worktree_head_move, deny_main_checkout_head_move,
    docs_commit_deny_reason, evaluate_main_checkout_destructive_command,
    evaluate_main_checkout_head_switch, evaluate_read_only_dispatch_command,
    evaluate_secret_file_copy_command, evaluate_worktree_add, main_checkout_commits,
    unclassifiable_reason,
};
use crate::commands::pm_guard_deny_log::DenyContext;
use crate::commands::pm_guard_floor::ArchitectGate;
use crate::commands::pm_guard_protected_paths::{ProtectedEnv, evaluate as protected_paths};
use crate::commands::pm_guard_refusal::refuse;
use crate::commands::pm_guard_write_boundary;
use crate::commands::{pm_guard_stale_copy, pm_guard_trust_anchor};
use trusty_mpm::core::guard_policy;

/// What the absolute rules know of the caller.
pub(crate) struct Caller<'a> {
    pub(crate) url: &'a str,
    pub(crate) session_id: &'a str,
    pub(crate) hook_cwd: &'a Path,
    pub(crate) is_subagent: bool,
    pub(crate) architect: &'a ArchitectGate<'a>,
}

/// Whether an absolute rule refused `payload` in any reading; the refusal is
/// printed then. The call as written is judged first.
/// Test: `tests/tm_hook_command_forms_14108.rs`.
pub(crate) async fn deny_every_reading(
    caller: &Caller<'_>,
    payload: &Value,
    refused: &DenyContext<'_>,
) -> bool {
    let _ = met_unread();
    // #14108: one hook call's questions share their answers and their time.
    let mut questions = Questions::new(caller.url, caller.session_id);
    for reading in readings(payload) {
        // Held over the awaits below: `main` drives this future on one thread.
        let _form = reading.enter();
        if deny_reading(caller, &reading, refused, &mut questions).await {
            return true;
        }
    }
    // #14108: a string the rules opened may hide a program from them. Asked
    // last, so a rule that did read one names its own reason.
    if met_unread() {
        refuse(
            refused,
            &guard_policy::UNCLASSIFIABLE_COMMAND,
            UNREADABLE_REASON,
        )
        .await;
        return true;
    }
    false
}

/// [`deny_every_reading`] for one reading.
async fn deny_reading(
    caller: &Caller<'_>,
    reading: &Reading<'_>,
    refused: &DenyContext<'_>,
    questions: &mut Questions<'_>,
) -> bool {
    let Caller {
        url,
        session_id: _,
        hook_cwd,
        is_subagent: caller_is_subagent,
        architect,
    } = *caller;
    let payload: &Value = &reading.payload;
    let tool_name = refused.tool_name;
    let tool_input = payload.get("tool_input");
    if tool_name == "Bash" {
        let command = tool_input
            .and_then(|v| v.get("command"))
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        // ABSOLUTE guard (#6660) — FIRST, ahead of every Bash rule below and
        // ahead of Guard 4's subagent short-circuit, because it answers a
        // question those rules all presuppose: can the guard establish what
        // this command would run at all? Each rule below reads the command
        // through the shared segment splitter and skips what it cannot lex, so
        // a wrapper with unbalanced quoting, `$'…'` quoting the lexer mangles,
        // or nesting past the descent budget silently satisfied every one of
        // them. Placing the refusal here rather than inside each rule is what
        // keeps a rule added later from inheriting the same hole.
        // #10567: `$'…'` stays refused here; a decode must track bash quoting (df-D8r).
        if let Some(reason) = unclassifiable_reason(command) {
            refuse(refused, &guard_policy::UNCLASSIFIABLE_COMMAND, &reason).await; // #9001
            return true;
        }
        // #8439: a read-only dispatch runs only allowlisted read shapes. ABSOLUTE
        // and ahead of Guards 1/4, because the caller it binds is always an agent.
        // #8571: the payload's session id binds a read-only cp/rm to its scratchpad.
        if let Some(reason) = evaluate_read_only_dispatch_command(command, payload) {
            refuse(refused, &guard_policy::READ_ONLY_DISPATCH, &reason).await;
            return true;
        }
        // #7497 joins #3955 here: same placement, same reason. `evaluate_worktree_add`
        // runs the temp-root denylist and the `disk.max_usage_pct` threshold.
        if let Some(reason) = evaluate_worktree_add(command, hook_cwd) {
            refuse(refused, &guard_policy::WORKTREE_ADD, &reason).await;
            return true;
        }
        // ABSOLUTE guard (issue #4031) — the same placement, and for the same
        // structural reason, as the worktree-tmp guard directly above: an
        // agent with script drift can `rm -rf` another session's worktree, or
        // a filesystem root, just as easily as it could provision a worktree
        // under /tmp, so a rule reachable only after Guard 1/4 would be a
        // no-op for exactly the calling pattern (a dispatched agent) it exists
        // to catch. Unlike the sibling `evaluate_worktree_remove_command`
        // below (PM-exempt, agent-only), this denies EVERY caller — the PM
        // included — because none of its denylisted targets (a filesystem
        // root, the repo root, a `.git` directory, a worktree root) is ever
        // legitimate for anyone. See `pm_guard_bash::destructive_delete` for
        // the target-path classifier and what stays allowed (ordinary file
        // cleanup, `cargo clean`, `git clean -fd`, and — untouched by this
        // rule entirely — `git worktree remove` and `git branch -D`).
        // #8878: a root-class target already denied in the floor; D5 exempts
        // the Architect from the worktree class only.
        // #12224: the live-root rule runs first, for every caller, so a refusal
        // names the live session or pane holding the directory; `delete_refusal`
        // then applies this rule.
        if let Some((policy, reason)) = delete_refusal(command, hook_cwd, architect.is_architect())
        {
            refuse(refused, policy, &reason).await;
            return true;
        }
        // ABSOLUTE guard (issue #7122) — the same placement, and for the same
        // structural reason, as the destructive-delete guard directly above:
        // the reported incident was a dispatched `local-ops` agent, so a rule
        // reachable only after Guard 1/4 would be a no-op for exactly the
        // calling pattern it exists to catch. Denies EVERY caller — the PM
        // included — because a raw shell `cp`/`mv` of a secret-shaped file
        // into a worktree is never legitimate for anyone; see
        // `pm_guard_bash::secret_file_copy` for the source-basename denylist
        // and the sanctioned alternative (absolute-path reference, or the
        // gitignore-verified `untracked_sync` channel).
        if let Some(reason) = evaluate_secret_file_copy_command(command, hook_cwd) {
            refuse(refused, &guard_policy::SECRET_FILE_COPY, &reason).await;
            return true;
        }
        // ABSOLUTE guard (ADR-0037) — the same placement, and for the same
        // structural reason, as the worktree-tmp guard directly above: the
        // incident it exists for was an AGENT dispatched by another session,
        // so a rule that ran after Guard 1 or Guard 4 would be a no-op for
        // exactly the calling pattern it must catch. See
        // `pm_guard_bash::main_checkout` for the scope this piercing is drawn
        // to (irreversible destruction of another session's uncommitted work,
        // nothing wider) and for why no daemon is consulted.
        // #8878 D5: the Architect is exempt from the main-checkout rules below.
        if let Some(reason) = evaluate_main_checkout_destructive_command(command, hook_cwd)
            && !architect.is_architect()
        {
            refuse(refused, &guard_policy::MAIN_CHECKOUT_DESTRUCTIVE, &reason).await;
            return true;
        }
        // #8572: ABSOLUTE, same placement and reason as the rule above — the
        // incident was a dispatched agent switching HEAD over the operator's
        // uncommitted edit. See `pm_guard_bash::head_switch`.
        if let Some(reason) =
            evaluate_main_checkout_head_switch(command, hook_cwd, caller_is_subagent)
        {
            refuse(refused, &guard_policy::HEAD_SWITCH, &reason).await;
            return true;
        }
        // ABSOLUTE guard (ADR-0044 decision 1, enforced by ADR-0048, amended by
        // ADR-0049) — the same placement and the same reason as the two above.
        // A commit is where a write becomes permanent on a branch other
        // sessions are standing on, and the reported incident is a commit
        // landing on another workstream's branch. See
        // `pm_guard_bash::main_checkout` for why branch-MOVING verbs are
        // deliberately not folded in here.
        //
        // ADR-0049 makes this two-armed rather than one. A staged set of
        // documents and configuration is permitted, and then takes decision
        // 10's concurrency test — a docs commit moves the shared HEAD exactly
        // as far as a source commit does, so the same directory-keyed writer
        // query decides it. Everything else still denies outright.
        // #14108: every checkout the command commits in is asked about.
        let commits = match main_checkout_commits(command, hook_cwd) {
            Ok(commits) => commits,
            Err(_) if architect.is_architect() => Vec::new(),
            Err(reason) => {
                refuse(refused, &guard_policy::MAIN_CHECKOUT_COMMIT, &reason).await;
                return true;
            }
        };
        if !commits.is_empty() && !architect.is_architect() {
            for (root, dirs) in commits {
                let keys: Vec<&Path> = dirs.iter().map(PathBuf::as_path).collect();
                let reason = match questions.writers_in(&keys, payload).await {
                    Ok((live, _)) if live.is_empty() => None,
                    Ok((live, records)) => Some(docs_commit_deny_reason(&root, &live, &records)),
                    Err(unasked) => Some(unasked),
                };
                if let Some(reason) = reason {
                    refuse(refused, &guard_policy::DOCS_COMMIT, &reason).await;
                    return true;
                }
            }
        }
        // ABSOLUTE guard (ADR-0048 decision 10, narrowed by ADR-0053) — the
        // same placement and the same reason as the three above. `git merge`
        // and `git rebase` move
        // the shared HEAD under whoever else is standing on it. Unlike its
        // neighbours the verb alone is not the whole decision: the directory
        // must be a main checkout AND the daemon must report another live
        // writer in it, so a solo session updating its own checkout is never
        // denied and a daemon that cannot answer allows. The query is made only
        // after both lexical halves match, so ordinary Bash traffic never pays
        // for it. #9127: a HEAD move the guard cannot place is refused unasked.
        let head_move = (command, hook_cwd);
        if deny_main_checkout_head_move(questions, payload, head_move, architect).await {
            return true;
        }
        // #8161: the same move aimed at a LINKED worktree — see that module.
        let linked = (command, hook_cwd, caller_is_subagent);
        if deny_linked_worktree_head_move(questions, payload, linked, architect).await {
            return true;
        }
    }

    // ABSOLUTE guard (issue #7266) — the `secret_file_copy` rule above screens
    // only where a secret-shaped file GOES; this one screens the verb that
    // prints its bytes (`sed -n '38,46p' terraform.tfvars`). It denies EVERY
    // caller, for a Bash command and a `Read` alike. See `pm_guard_secret_read`.
    // #8523: a launchd plist is judged by CONTENT, so it needs the hook cwd.
    // #8878 D8: under a bypass `pm_guard_floor` runs this same rule instead.
    // #8939: one gated decision on both paths; the Architect's `tm env` shapes pass.
    // #8625: the deny names its own audit label (`kuzu-store-read`, ruling Q7).
    // #13183: an operator `[pm_guard.rules]` key may lift its script-body
    // file-word, unread-body and computed-command arms only.
    if let Some(deny) =
        gate_secret_file_read(refused, tool_name, tool_input, hook_cwd, architect).await
    {
        refuse(refused, guard_policy::for_rule(deny.rule), &deny.reason).await;
        return true;
    }

    // ABSOLUTE guard (ADR-0044 decision 1, enforced by ADR-0048) — the write
    // boundary for edit tools, placed with the Bash rules above and ahead of
    // Guards 1 and 4 for the identical structural reason: ADR-0044 binds "the
    // PM and every agent it dispatches", and both exemptions early-return
    // ALLOW precisely for the dispatched agents this rule exists to bind. It
    // is NOT routed through `evaluate_tool` — that path asks who is writing
    // and is budgeted and subagent-exempt, while this one asks where the write
    // lands and holds for everyone. DO NOT move it below either exemption.
    // #8878 D5: the process-bound Architect is exempt.
    if let Some(reason) =
        pm_guard_write_boundary::evaluate_main_checkout_write(tool_name, tool_input, hook_cwd)
        && !architect.is_architect()
    {
        refuse(refused, &guard_policy::MAIN_CHECKOUT_WRITE, &reason).await;
        return true;
    }
    // #8878: the trust-anchor floor, ahead of Guards 1 and 4 — a subagent,
    // even the Architect's, is "an agent" under the ruling. #10574: the
    // stale-copy guard binds the same population, the Architect exempt.
    // #14108: that rule asks for every reading itself, with one identity check.
    if (reading.is_as_written()
        && pm_guard_trust_anchor::deny_trust_anchor_write(url, payload).await)
        || pm_guard_stale_copy::gate(refused, payload, architect).await
    {
        return true;
    }
    // #8928 step 7: Write/Edit to settings, `.mcp.json`, git config or hooks,
    // a hook-run path, or skill/agent frontmatter `hooks:`; ahead of Guards 1/4.
    let env = ProtectedEnv::ambient();
    if let Some(reason) = protected_paths(tool_name, tool_input, Some(hook_cwd), &env)
        && !architect.is_architect()
    {
        refuse(refused, &guard_policy::PROTECTED_PATH_WRITE, &reason).await;
        return true;
    }
    false
}
