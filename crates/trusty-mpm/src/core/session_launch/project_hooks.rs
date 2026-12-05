//! Combine the project-tier hook sources [`super::settings::write_project_hooks`]
//! writes into one merge-ready `{"hooks": {...}}` value (issue #2003).
//!
//! Why: the daemon's managed-launch path spawns `claude --setting-sources
//! project,local` (see [`crate::core::model_inject::SETTING_SOURCES_FLAG`]),
//! which excludes the `user` tier where
//! [`crate::core::standalone::hooks::ensure_managed_hooks`] provisions the
//! trusty-mpm lifecycle triad (circuit breaker / audit log / dashboard
//! observability, via [`crate::core::standalone::hooks::mpm_hook_additions_with_exe`]).
//! Managed sessions therefore never fired those six events at all — only the
//! `trusty-memory` + PM-guard entries the OLD `write_project_hooks` wrote
//! (and it wrote them by REPLACING the entire `hooks` key, clobbering any
//! pre-existing foreign hooks too). This module folds the SAME triad
//! definition the user-tier writer uses into the project-tier write, so a
//! single source of truth backs both writers and they cannot drift apart
//! again, and exposes the matching identity predicate so the caller's
//! replace-by-identity strip (entry-level, per issue #2948) recognises every
//! source this module combines.
//! What: [`project_managed_hook_additions`] deep-merges the `trusty-memory`
//! block, the PM-enforcement guard, the lifecycle triad, and (#6887, when the
//! manifest opts in) the bulk-read diversion groups into one value;
//! [`is_project_managed_hook_command`] recognises a command from ANY of those
//! four sources. #8454: the `hook --egress-guard` group is appended on every
//! call, and the predicate claims it too.
//! Test: `project_hooks_tests.rs`.

// #10459: the Architect's exec-form guard and prompt-hook groups.
use super::architect_hooks::{
    ArchitectHooks, architect_pm_guard_hook_value, is_standing_rules_hook_command,
    push_prompt_hook_groups, push_standing_rules_groups,
};
use super::divert_hooks::{divert_hook_groups, is_divert_hook_command};
// #7688: the prompt-feedback capture's groups and its identity predicate.
use super::prompt_feedback_hooks::{is_prompt_feedback_hook_command, prompt_feedback_hook_groups};
use super::settings::{PM_GUARD_SUFFIX, TRUSTY_MEMORY_HOOKS, pm_guard_hook_value};
// #11398: the PM-only per-turn task stamp.
use super::prompt_capture_hooks::{is_prompt_capture_hook_command, push_prompt_capture_group};
use super::shadow_guard_hooks::{is_shadow_guard_hook_command, push_shadow_guard_group};
use super::turn_task_hooks::{is_turn_task_hook_command, push_turn_task_group};
// #10575: the PM-only warn-only completion-evidence `Stop` check.
use super::completion_evidence_hooks::{
    is_completion_evidence_hook_command, push_completion_evidence_group,
};
// #8454: the egress-guard group, written whatever the toggles say.
use crate::core::standalone::hooks::egress::{
    is_egress_guard_hook_command, push_egress_guard_group,
};
use crate::core::standalone::hooks::{
    is_mpm_hook_command, mpm_hook_additions_with_exe, resolve_stable_hook_exe,
};

/// Build the full set of trusty-mpm-owned hook additions for the project tier.
///
/// Why: see the module doc — this is the single place the three sources
/// combine, so [`super::settings::write_project_hooks`] stays a thin
/// read-strip-merge-write shell.
/// What: starts from [`TRUSTY_MEMORY_HOOKS`] (parsed; `UserPromptSubmit` +
/// `SessionStart`), inserts the [`pm_guard_hook_value`] `PreToolUse` block,
/// then appends every group from
/// [`mpm_hook_additions_with_exe`]`(None)`'s seven-event lifecycle triad onto
/// the corresponding event array (deduping by deep equality, mirroring
/// [`trusty_common::claude_config::merge_hook_entries`]'s own semantics).
/// `PreToolUse` and `SessionStart` — sources for more than one of the three —
/// end up with multiple handler groups (PM-guard + tm-hook, or trusty-memory +
/// tm-hook) rather than one clobbering the other.
/// `inject_prompt_context` is the `[hooks] prompt_context` config key (#5034):
/// `true` (the default) keeps the `UserPromptSubmit` entry; `false` drops that
/// event key entirely and leaves every other source untouched.
/// `divert_enabled` is the `[divert] enabled` manifest key (#6887): `true`
/// APPENDS two more `PreToolUse` groups (matcher `Read`, matcher `Bash`) after
/// every existing group, so no other group's bytes change either way; `false`
/// (the default) writes none.
/// Test: `project_managed_hook_additions_combines_all_three_sources`,
/// `project_managed_hook_additions_is_stable_across_calls`,
/// `project_managed_hook_additions_omits_prompt_context_when_disabled`,
/// `project_managed_hook_additions_includes_divert_when_enabled`,
/// `project_managed_hook_additions_omits_divert_when_disabled`.
///
/// #7244: returns the lifecycle triad's resolution error rather than a block
/// built around an unvouched-for command, so the caller writes nothing.
/// `exe_override` pins the binary path (production passes `None` and lets
/// [`mpm_hook_additions_with_exe`] resolve); a test passes an installed-looking
/// path so its assertions do not depend on whether the host running them has
/// `tm` installed.
///
/// #7688: production now reaches
/// [`project_managed_hook_additions_with_prompt_feedback`] instead, so this
/// three-argument form survives as the pre-#7688 REFERENCE its own tests (and
/// `the_disabled_block_is_byte_identical_to_the_pre_7688_writer`) assert
/// against. Keeping it is what makes "the flag off changes nothing" a checkable
/// claim rather than a comment.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn project_managed_hook_additions(
    exe_override: Option<&std::path::Path>,
    inject_prompt_context: bool,
    divert_enabled: bool,
) -> Result<serde_json::Value, crate::core::standalone::hooks::StableHookExeError> {
    // #7688: `false` is the pre-existing behaviour, byte for byte.
    project_managed_hook_additions_with_prompt_feedback(
        exe_override,
        inject_prompt_context,
        divert_enabled,
        false,
    )
}

/// [`project_managed_hook_additions`], with the #7688 capture toggled.
///
/// Why: an ADDITIVE seam rather than a fourth parameter on the function above,
/// whose existing call sites all assert shapes this flag does not change — see
/// the same reasoning on
/// [`super::settings::write_project_hooks`].
/// What: `prompt_feedback_enabled = true` APPENDS one empty-matcher group onto
/// `Stop` and one onto `SubagentStop`, after every existing group, so no other
/// group's bytes change either way; `false` writes none.
/// Test: `project_managed_hook_additions_includes_prompt_feedback_when_enabled`,
/// `project_managed_hook_additions_omits_prompt_feedback_when_disabled`.
pub(super) fn project_managed_hook_additions_with_prompt_feedback(
    exe_override: Option<&std::path::Path>,
    inject_prompt_context: bool,
    divert_enabled: bool,
    prompt_feedback_enabled: bool,
) -> Result<serde_json::Value, crate::core::standalone::hooks::StableHookExeError> {
    // #9018: `true` is the pre-existing behaviour, byte for byte.
    project_managed_hook_additions_with_pm_guard(
        exe_override,
        inject_prompt_context,
        divert_enabled,
        prompt_feedback_enabled,
        true,
    )
}

/// [`project_managed_hook_additions_with_prompt_feedback`], with the PM guard
/// toggled by the `[pm_guard] enabled` config key.
///
/// Why (#9018, owner ruling 307): the guard needs an off switch the launch
/// writer honours, because a hand-stripped entry comes back at the next launch.
/// What: `pm_guard_enabled = false` leaves out the [`pm_guard_hook_value`]
/// group, so `PreToolUse` carries only the lifecycle triad's `tm hook` group
/// (and the divert groups when on). The writer's strip domain still covers
/// [`PM_GUARD_SUFFIX`], so a guard entry a prior launch wrote is removed.
/// `true` builds exactly what the function above builds.
/// #8454: the egress-guard group is appended whatever any toggle says.
/// Test: `a_disabled_guard_is_left_out_of_the_additions`,
/// `egress_settings_writer_adds_entry_even_when_pm_guard_disabled`.
pub(super) fn project_managed_hook_additions_with_pm_guard(
    exe_override: Option<&std::path::Path>,
    inject_prompt_context: bool,
    divert_enabled: bool,
    prompt_feedback_enabled: bool,
    pm_guard_enabled: bool,
) -> Result<serde_json::Value, crate::core::standalone::hooks::StableHookExeError> {
    // #10459: `None` is a PM or agent session, byte for byte as before.
    project_managed_hook_additions_for_profile(
        exe_override,
        inject_prompt_context,
        divert_enabled,
        prompt_feedback_enabled,
        pm_guard_enabled,
        None,
    )
}

/// [`project_managed_hook_additions_with_pm_guard`], with the Architect's
/// hook registration when `architect` is `Some` (#10459, DOC-86 §5).
///
/// Why: the Architect's PM guard must run in exec form with
/// `onFailure: "block"`, and its prompt hooks exist only behind
/// `[architect] direct_commands`; every PM and agent session keeps today's
/// shell-form group.
/// What: `None` builds exactly what the function above documents. `Some`
/// puts [`architect_pm_guard_hook_value`] where the PM guard group goes (only
/// when `pm_guard_enabled`, so `[pm_guard] enabled = false` still removes it),
/// and appends [`push_prompt_hook_groups`] then (#10960)
/// [`push_standing_rules_groups`] last, so every other group keeps its bytes
/// and position. #11398: `None` (a PM) appends the
/// [`push_turn_task_group`] `UserPromptSubmit` group last, after (#9389)
/// [`push_prompt_capture_group`]; `Some` never does.
/// #11431: every profile appends [`push_shadow_guard_group`] onto
/// `PreToolUse` right after the egress guard.
/// Test: `architect_hook_settings_golden`, `pm_session_registers_no_ticket_handler`.
pub(super) fn project_managed_hook_additions_for_profile(
    exe_override: Option<&std::path::Path>,
    inject_prompt_context: bool,
    divert_enabled: bool,
    prompt_feedback_enabled: bool,
    pm_guard_enabled: bool,
    architect: Option<ArchitectHooks>,
) -> Result<serde_json::Value, crate::core::standalone::hooks::StableHookExeError> {
    // #7244: resolved first — a refusal must reach the caller before the
    // project's `.claude/` directory is created or its settings file read.
    let triad = mpm_hook_additions_with_exe(exe_override)?;
    // #7688 fix round: resolved by the SAME rule the triad above uses, so the
    // egress guard, the capture and (#10459) the Architect guard honour
    // `exe_override` and carry the installed absolute path — never the bare
    // `tm` the statusline resolver falls back to, which no-ops under Claude
    // Code's minimal PATH (#1914). A refusal writes nothing (#7244).
    let exe = resolve_stable_hook_exe(exe_override)?;

    let mut hooks: serde_json::Value =
        serde_json::from_str(TRUSTY_MEMORY_HOOKS).expect("bundled hook block is valid JSON");
    if let Some(obj) = hooks.as_object_mut() {
        // #9018: off → no guard group; the triad below still fills `PreToolUse`.
        if pm_guard_enabled {
            let guard = match architect {
                // #10459: exec form, `onFailure: "block"`, Architect only.
                Some(_) => architect_pm_guard_hook_value(&exe),
                None => pm_guard_hook_value(),
            };
            obj.insert("PreToolUse".to_string(), guard);
        }
        // #5034: the opt-out drops only this one event. `SessionStart` (also a
        // TRUSTY_MEMORY_HOOKS key) and every other source stay as they are.
        if !inject_prompt_context {
            obj.remove("UserPromptSubmit");
        }
    }

    if let (Some(hooks_obj), Some(triad_hooks)) = (
        hooks.as_object_mut(),
        triad.get("hooks").and_then(serde_json::Value::as_object),
    ) {
        for (event, groups) in triad_hooks {
            let Some(new_groups) = groups.as_array() else {
                continue;
            };
            let target = hooks_obj
                .entry(event.clone())
                .or_insert_with(|| serde_json::Value::Array(Vec::new()));
            if let Some(target_arr) = target.as_array_mut() {
                for group in new_groups {
                    if !target_arr.contains(group) {
                        target_arr.push(group.clone());
                    }
                }
            }
        }
    }

    // #8454: unconditional — no toggle, `[pm_guard] enabled` included, may
    // leave the egress guard out (Architect D3). Appended BEFORE the divert
    // groups, so turning `[divert] enabled` on still only appends (#6887).
    if let Some(hooks_obj) = hooks.as_object_mut() {
        push_egress_guard_group(hooks_obj, &exe);
        // #11431: the minimal guard (rule 1 enforces, #10690), every profile, after the
        // egress guard so every toggled group below still only appends;
        // independent of `pm_guard_enabled`.
        push_shadow_guard_group(hooks_obj, &exe);
    }

    // #6887: APPENDED last, and only onto `PreToolUse`, so the PM-guard,
    // lifecycle-triad and egress groups above keep byte-identical positions and
    // content whether the toggle is on or off. Never `insert`
    // `PreToolUse` — that clobbers both (module doc above).
    if divert_enabled && let Some(hooks_obj) = hooks.as_object_mut() {
        let target = hooks_obj
            .entry("PreToolUse".to_string())
            .or_insert_with(|| serde_json::Value::Array(Vec::new()));
        if let Some(target_arr) = target.as_array_mut() {
            for group in divert_hook_groups() {
                if !target_arr.contains(&group) {
                    target_arr.push(group);
                }
            }
        }
    }

    // #7688: APPENDED last, onto `Stop` and `SubagentStop` only, so every group
    // above keeps byte-identical position and content whether the flag is on or
    // off. The lifecycle triad already owns a group on both events — these are
    // additive to it, never a replacement, so the daemon's relay is untouched.
    if prompt_feedback_enabled && let Some(hooks_obj) = hooks.as_object_mut() {
        for (event, group) in prompt_feedback_hook_groups(&exe) {
            let target = hooks_obj
                .entry(event.to_string())
                .or_insert_with(|| serde_json::Value::Array(Vec::new()));
            if let Some(target_arr) = target.as_array_mut()
                && !target_arr.contains(&group)
            {
                target_arr.push(group);
            }
        }
    }

    // #10459: APPENDED last, Architect only, and only with the guard on and
    // `[architect] direct_commands = true`; every group above is unchanged.
    if let (Some(architect), Some(hooks_obj)) = (architect, hooks.as_object_mut()) {
        let on = pm_guard_enabled && architect.direct_commands;
        push_prompt_hook_groups(hooks_obj, &exe, on);
        // #10960: the standing-rules block, every Architect, no toggle.
        push_standing_rules_groups(hooks_obj, &exe);
    }
    // #11398: the turn-task stamp, PM sessions only, appended last.
    if let (None, Some(hooks_obj)) = (architect, hooks.as_object_mut()) {
        // #9389: the human-prompt capture, PM only, no toggle; before the
        // turn-task stamp, which stays the last `UserPromptSubmit` group.
        push_prompt_capture_group(hooks_obj, &exe);
        push_turn_task_group(hooks_obj, &exe);
        // #10575: appended last onto `Stop`.
        push_completion_evidence_group(hooks_obj, &exe);
    }
    Ok(serde_json::json!({ "hooks": hooks }))
}

/// Every hook event key trusty-mpm owns at the project tier, regardless of
/// which ones the current config asks to write.
///
/// Why (#5034): [`super::settings::write_project_hooks`] strips its own prior
/// entries only for the events it is about to write. Deriving that strip list
/// from the toggled-down additions would make the opt-out a no-op on any
/// project launched at least once with the hook enabled — the stale
/// `UserPromptSubmit` entry would sit in `.claude/settings.json` forever,
/// still firing, because the strip no longer covered that key. The strip
/// domain must therefore be the full owned set, not the write set.
/// What: the event keys of [`project_managed_hook_additions`] with EVERY
/// toggle on — a superset of every toggled variant by construction, so it
/// cannot drift as toggles are added (#6887 adds the second one).
/// Test: `project_managed_hook_events_is_a_superset_of_every_variant`,
/// `write_project_hooks_strips_stale_prompt_context_when_disabled`,
/// `write_project_hooks_strips_stale_divert_when_disabled`.
// #12077 part 4c: the strip domain of the test-only project writer.
#[cfg(test)]
pub(super) fn project_managed_hook_events() -> Vec<String> {
    // #7244: the key SET is a property of the block's SHAPE and must never
    // depend on whether a binary resolves — an empty answer here would narrow
    // the strip domain and leave stale entries behind. A synthetic
    // installed-looking path makes the resolution unconditionally succeed
    // without a filesystem or PATH lookup; the path itself never reaches a
    // file, because only the keys are read.
    project_managed_hook_additions_for_profile(
        Some(EVENT_KEY_PROBE_EXE.as_ref()),
        true,
        true,
        // #7688: the strip domain is the full OWNED set, so the probe turns
        // every toggle on — otherwise a stale `Stop` capture group would
        // survive the flag being turned back off.
        true,
        true,
        // #10459: and the Architect's prompt hooks, so `direct_commands =
        // false` removes a `UserPromptExpansion` group a prior launch wrote.
        Some(ArchitectHooks {
            direct_commands: true,
        }),
    )
    .ok()
    .and_then(|additions| {
        additions["hooks"]
            .as_object()
            .map(|events| events.keys().cloned().collect())
    })
    .unwrap_or_default()
}

/// A stable-looking binary path used only to enumerate hook EVENT KEYS.
///
/// Why (#7244): see [`project_managed_hook_events`] — the key set must not
/// vary with the host's installed binaries. Absolute, outside every build
/// tree, and named `tm`, so it satisfies both halves of the
/// `resolve_stable_hook_exe` guard by construction.
/// What: never written anywhere; only the keys of the block built around it
/// are read.
/// Test: `project_managed_hook_events_is_a_superset_of_every_variant`.
#[cfg(test)]
const EVENT_KEY_PROBE_EXE: &str = "/usr/local/bin/tm";

/// Recognise a hook command belonging to ANY of the three project-tier
/// sources [`project_managed_hook_additions`] combines.
///
/// Why: [`super::settings::write_project_hooks`]'s replace-by-identity strip
/// (via [`crate::core::standalone::hooks::strip_hook_entries_matching_for_events`])
/// needs a predicate broader than
/// [`crate::core::standalone::hooks::is_mpm_hook_command`] alone — that
/// predicate only recognises the lifecycle-triad `<exe> hook` shape, not the
/// `trusty-memory` or PM-guard commands this module also writes. Without the
/// broader predicate, re-running `write_project_hooks` would duplicate the
/// `trusty-memory`/PM-guard groups on every launch instead of replacing them.
/// What: returns `true` for a lifecycle-triad command
/// ([`is_mpm_hook_command`]), a `trusty-memory ` command, a PM-guard command
/// (ends with [`PM_GUARD_SUFFIX`]), a diversion-check command (#6887,
/// [`is_divert_hook_command`]), or a prompt-feedback capture (#7688,
/// [`is_prompt_feedback_hook_command`]), or (#8454) an egress-guard command.
/// Test: `is_project_managed_hook_command_recognises_all_three_sources`,
/// `egress_is_project_managed_hook_command_claims_the_egress_suffix`,
/// `is_project_managed_hook_command_recognises_divert_check`,
/// `is_project_managed_hook_command_recognises_prompt_feedback`.
pub(super) fn is_project_managed_hook_command(cmd: &str) -> bool {
    is_mpm_hook_command(cmd)
        || cmd.starts_with("trusty-memory ")
        || cmd.ends_with(PM_GUARD_SUFFIX)
        // #6887: without this arm the strip never removes a stale divert group.
        || is_divert_hook_command(cmd)
        // #7688: likewise for a stale capture group when the flag flips off.
        || is_prompt_feedback_hook_command(cmd)
        // #8454: a stale exe path is replaced, never duplicated.
        || is_egress_guard_hook_command(cmd)
        // #10960: a stale standing-rules group is replaced, and stripped when
        // the project stops being an Architect.
        || is_standing_rules_hook_command(cmd)
        // #11398: replaced on relaunch, stripped on a flip to the Architect.
        || is_turn_task_hook_command(cmd)
        // #10575: replaced on relaunch, stripped on a flip to the Architect.
        || is_completion_evidence_hook_command(cmd)
        // #11431: replaced on relaunch, never duplicated.
        || is_shadow_guard_hook_command(cmd)
        // #9389: replaced on relaunch, stripped on a flip to the Architect.
        || is_prompt_capture_hook_command(cmd)
}

/// Recognise a hook command only the PROJECT tier ever writes.
///
/// Why (#7849): the toggle-driven gap probe compares a settings file against
/// what THIS writer would produce, and `tm doctor` hands it every settings file
/// it can reach — including the USER-tier `~/.claude/settings.json`, which
/// [`crate::core::standalone::hooks::ensure_managed_hooks`] provisions with the
/// lifecycle triad alone. Gating on [`is_project_managed_hook_command`] would
/// therefore match that file too and report every project-tier group missing
/// from it. The `trusty-memory` block and the PM guard are written by this
/// module and by nothing else, so either one identifies the project tier.
/// What: `true` for a PM-guard command (ends with [`PM_GUARD_SUFFIX`]) or a
/// `trusty-memory ` command. Deliberately narrower than
/// [`is_project_managed_hook_command`], which is a STRIP domain rather than a
/// tier marker. #10565: defined in `standalone::hooks::cleanup`, whose
/// contamination classifier needs the same marker.
/// Test: `the_tier_marker_ignores_a_user_tier_lifecycle_command`,
/// `the_tier_marker_recognises_the_pm_guard`.
#[cfg(test)]
pub(super) use crate::core::standalone::hooks::cleanup::is_project_tier_marker_command;

#[cfg(test)]
#[path = "project_hooks_tests.rs"]
mod tests;
