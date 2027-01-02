//! The PM-dispatch task-id rule, GP-057 `task-ref` (#12897).
//!
//! Why: a PM's `Agent`/`Task` dispatch must name the Intent Ledger task it
//! serves on a line starting `Task: <id>`, so the turn ledger can attribute
//! the agent's work. It warned in 2.0 and refuses by default after it
//! (#13308); `[pm] task_ref_mode = "warn"` is the opt-out for one more release,
//! and a config fault refuses. It lives here, not in
//! `pm_guard.rs`, because that file sits at its 500-SLOC cap.
//! What: [`evaluate`] reads the dispatch's `prompt`; [`gate`] applies the
//! configured mode to a PM's own dispatch only (not a subagent's, not the
//! Architect's). Warn mode posts one audit row and returns the notice, which
//! [`Exit::grant`] / [`Exit::allow`] merge into the call's one stdout object as
//! `additionalContext` (no `permissionDecision`), keeping any `updatedInput`.
//! The notice is never routed through the once-per-agent cost-notice claim: a
//! PM dispatches many times. Refuse mode denies through the shared refusal
//! path under [`guard_policy::TASK_REF`].
//! Fail-open: a config fault takes the refuse default, never warn. PM hooks
//! fail open by design (`FailMode::Open` in
//! `pm_guard_recovery.rs`), so in refuse mode a dispatch still runs when this
//! hook crashes or times out, and under the operator bypasses
//! (`TRUSTY_MPM_DISABLE_HOOKS`, `TRUSTY_MPM_PM_UNRESTRICTED`), which return
//! before this rule. A failed audit post never changes the decision.
//! Pm-guard off (#12897 AC3): `[pm_guard] enabled = false` drops the
//! `--pm-guard` entry, so [`egress_dispatch_output`] carries the warning on
//! the always-installed `tm hook --egress-guard`, warn only.
//! Test: the `tests` module below; the pm-guard-off path end to end in
//! `tests/tm_hook_egress_task_ref_12897.rs`.

use std::path::Path;

use serde_json::Value;
use trusty_mpm::core::agent::is_subagent_dispatch_tool;
use trusty_mpm::core::content_source::AgentRoster;
use trusty_mpm::core::guard_policy;
use trusty_mpm::core::task_ref::{self, TaskRefMode, dispatch_has_task};

use crate::commands::misc::SUB_AGENT_ENV;
use crate::commands::pm_guard_accounts;
use crate::commands::pm_guard_deny_log::DenyContext;
use crate::commands::pm_guard_fanout::caller_is_subagent;
use crate::commands::pm_guard_floor::ArchitectGate;
use crate::commands::pm_guard_refusal::{emit, refuse};
use crate::commands::pm_guard_response::build_pretooluse_context_response;
use crate::commands::pm_guard_worktree_grant::{
    build_worktree_grant_response, with_additional_context,
};

/// The audit `pm_guard_check` value, the rule label of [`guard_policy::TASK_REF`].
const CHECK: &str = "task-ref";

/// The notice a warn-mode dispatch with no task line carries. It asks for the
/// stamped form only; an unstamped line still passes (#14486).
/// Test: `the_warnings_name_the_stamped_form`.
// #13308: each literal below repeats `task_ref::GOAL_ID_NOTE`; the tests assert it.
pub(crate) const DISPATCH_WARNING: &str = "Task-id warning (#12897): this dispatch prompt has \
     no line starting `Task: <id>@MMDD` naming its Intent Ledger task, such as \
     `Task: zz-T0x@0101`. A goal id such as `zz-G05` is not accepted as a task id; work \
     with no task of its own goes under an existing task id, or waits until it has one. \
     It runs because the task-ref mode in force is \"warn\" ([pm] \
     task_ref_mode, default \"refuse\"; \"warn\" is an opt-out that a later release removes); under \"refuse\" the guard refuses it. Put the `Task:` line first in the next dispatch prompt.";

/// The sentence the pm-guard-off path appends to its notice; true whatever
/// `[pm] task_ref_mode` says (#12897 ruling B).
pub(crate) const GUARD_OFF_SENTENCE: &str = "The guard hook is off ([pm_guard] enabled = false), so this path only warns; it never refuses.";

/// The refusal a refuse-mode dispatch with no task line gets; the policy tag
/// (`[policy GP-057 task-ref; ...]`) is appended by the deny builder.
pub(crate) const DISPATCH_REFUSAL: &str = "Dispatch denied (#12897): the prompt has no line \
     starting `Task: <id>@MMDD` naming its Intent Ledger task, and the task-ref mode in force is \
     \"refuse\" ([pm] task_ref_mode, default \"refuse\"). Add the line, such as \
     `Task: zz-T0x@0101`, and re-issue the dispatch. A goal id such as `zz-G05` is not \
     accepted as a task id; work with no task of its own goes under an existing task id, \
     or waits until it has one.";

/// The refusal, naming the config fault when one, not the file, put the
/// refuse default in force (#13308).
///
/// Test: `a_config_fault_is_named_in_the_refusal`.
pub(crate) fn refusal(fault: Option<&str>) -> String {
    match fault {
        None => DISPATCH_REFUSAL.to_owned(),
        Some(fault) => format!(
            "Dispatch denied (#12897): the prompt has no line starting `Task: <id>@MMDD` naming \
             its Intent Ledger task, and {fault}. Fix tm's config.toml, add the line, such as \
             `Task: zz-T0x@0101`, and re-issue the dispatch. {}",
            task_ref::GOAL_ID_NOTE
        ),
    }
}

/// What the rule does with one PM dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// The prompt names a ledger task.
    Pass,
    /// No task line; warn mode.
    Warn,
    /// No task line; refuse mode.
    Refuse,
}

/// The verdict for a PM dispatch's `tool_input` under `mode`.
///
/// What: a missing `prompt`, or one that is not a string, counts as a prompt
/// with no task line.
/// Test: `a_dispatch_with_a_ledger_task_line_passes`,
/// `a_missing_or_non_string_prompt_has_no_task_line`.
pub(crate) fn evaluate(tool_input: Option<&Value>, mode: TaskRefMode) -> Verdict {
    let prompt = tool_input
        .and_then(|input| input.get("prompt"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if dispatch_has_task(prompt) {
        return Verdict::Pass;
    }
    match mode {
        TaskRefMode::Warn => Verdict::Warn,
        TaskRefMode::Refuse => Verdict::Refuse,
    }
}

/// The ALLOW exits of one `pm_guard` call, carrying any warn-mode notice.
///
/// Why: `pm_guard.rs` sits at its cap; holding the call's payload and roster
/// here keeps each exit there to one line.
pub(crate) struct Exit<'a> {
    /// The warn-mode notice, if any.
    notice: Option<String>,
    payload: &'a Value,
    roster: Option<&'a AgentRoster>,
}

impl Exit<'_> {
    /// A granted (or in-place) dispatch's rewrite, accounts composed in
    /// (#11390), with the notice merged in.
    pub(crate) fn grant(&self, updated: Value, cwd: &Path) {
        let input = pm_guard_accounts::compose(self.roster, self.tool_name(), updated, cwd);
        emit_allow(self.notice.as_deref(), Some(&input));
    }

    /// The final ALLOW exit: the accounts rewrite of an ops dispatch (#11390)
    /// and the notice, as one object, or nothing.
    pub(crate) fn allow(&self, cwd: &Path) {
        let input = self.payload.get("tool_input");
        let rewrite = pm_guard_accounts::account_rewrite(self.roster, self.tool_name(), input, cwd);
        emit_allow(self.notice.as_deref(), rewrite.as_ref());
    }

    fn tool_name(&self) -> &str {
        self.payload
            .get("tool_name")
            .and_then(Value::as_str)
            .unwrap_or_default()
    }
}

/// Apply the rule to this call: `None` when it refused (the deny is printed),
/// else the call's [`Exit`], with the warning to merge, if any.
///
/// Why: one call in `pm_guard.rs`, so the wiring stays within its cap.
/// What: only a PM's own dispatch (a resolved roster, no `SUB_AGENT_ENV`
/// marker, not the Architect) is read; the mode comes from
/// [`task_ref::mode_default`]; a config fault from that read is named in the
/// notice. Warn posts the audit row first.
/// Test: `a_failed_audit_post_keeps_the_warning` (warn),
/// `the_refusal_names_the_policy_and_the_task_line` (refuse).
pub(crate) async fn gate<'a>(
    refused: &DenyContext<'_>,
    payload: &'a Value,
    roster: Option<&'a AgentRoster>,
    architect: &ArchitectGate<'_>,
) -> Option<Exit<'a>> {
    // #12897: a resolved roster means the caller is no subagent.
    let notice = if is_pm_dispatch(roster.is_none(), || architect.is_architect()) {
        let (mode, fault) = task_ref::mode_default();
        gate_with_mode(refused, payload, mode, fault.as_deref()).await?
    } else {
        None
    };
    Some(Exit {
        notice,
        payload,
        roster,
    })
}

/// Whether a dispatch is a PM's own: the caller is no subagent (payload or
/// `SUB_AGENT_ENV`) and not the Architect's main thread (#12897).
///
/// Why: [`gate`] and [`egress_dispatch_output`] must agree on who is warned.
/// What: `is_architect` runs last, only when both cheaper checks pass.
fn is_pm_dispatch(caller_is_subagent: bool, is_architect: impl FnOnce() -> bool) -> bool {
    !caller_is_subagent && std::env::var_os(SUB_AGENT_ENV).is_none() && !is_architect()
}

/// The egress guard's ALLOW output for a dispatch while `[pm_guard] enabled =
/// false`: the #7684 rules carrier with the task-id warning merged in.
///
/// Why (#12897 AC3): with pm-guard off the launch writer registers no
/// `--pm-guard` entry, so [`gate`] never runs and a PM dispatch with no
/// `Task:` line went unwarned. The always-installed egress guard already
/// prints the rules carrier on that call, so it carries the warning too.
/// What: `None` for any tool but `Agent`/`Task`, and whenever pm-guard is on:
/// that hook warns itself, so a dispatch is warned once. Otherwise the rules
/// carrier (if any) plus, for a PM's own dispatch, [`guard_off_notice`],
/// which carries [`GUARD_OFF_SENTENCE`] — this path never refuses, whatever
/// `[pm] task_ref_mode` says — as one object,
/// `updatedInput` kept beside `additionalContext`.
/// Test: `pm_guard_off_warns_a_pm_dispatch_with_no_task_line`,
/// `pm_guard_off_is_silent_for_a_dispatch_with_a_task_line`,
/// `pm_guard_off_keeps_the_rules_carrier_beside_the_warning`,
/// `pm_guard_on_leaves_the_warning_to_pm_guard`,
/// `pm_guard_off_never_warns_a_subagent_dispatch`.
pub(crate) async fn egress_dispatch_output(
    url: &str,
    payload: Option<&Value>,
    pm_guard_enabled: impl FnOnce() -> bool,
    is_architect: impl FnOnce(&Value) -> bool,
) -> Option<Value> {
    let payload = payload?;
    let tool = payload.get("tool_name").and_then(Value::as_str)?;
    if !is_subagent_dispatch_tool(tool) || pm_guard_enabled() {
        return None;
    }
    let carrier = pm_guard_accounts::egress_rules_carrier(Some(payload), || false);
    let notice = if is_pm_dispatch(caller_is_subagent(payload), || is_architect(payload)) {
        let (_, fault) = task_ref::mode_default();
        guard_off_notice(url, payload, fault.as_deref()).await
    } else {
        None
    };
    with_notice(carrier, notice.as_deref())
}

/// The pm-guard-off notice for a PM dispatch: the missing-line warning, or
/// the config fault for a dispatch that names its task.
///
/// Why (#13308): with refuse the default, this path runs while the mode in
/// force is usually "refuse", so the warn-mode texts' "It runs because the
/// mode is warn" / "because the compiled default refuse applies" would give a
/// false cause. The cause here is the guard being off.
/// What: a missing line posts the audit row and returns
/// [`guard_off_warning`]; a named task with a fault returns [`fault_notice`]
/// plus [`GUARD_OFF_SENTENCE`]; otherwise nothing.
/// Test: `the_guard_off_warning_names_the_guard_not_the_mode`,
/// `pm_guard_off_warns_a_pm_dispatch_with_no_task_line`.
async fn guard_off_notice(url: &str, payload: &Value, fault: Option<&str>) -> Option<String> {
    match evaluate(payload.get("tool_input"), TaskRefMode::Warn) {
        Verdict::Pass => fault.map(|fault| format!("{} {GUARD_OFF_SENTENCE}", fault_notice(fault))),
        Verdict::Warn | Verdict::Refuse => {
            audit_warning(url, payload).await;
            Some(guard_off_warning(fault))
        }
    }
}

/// The pm-guard-off warning: the missing line, the goal-id note, and the
/// guard being off as the reason it runs; any config fault is added (#13308).
///
/// Test: `the_guard_off_warning_names_the_guard_not_the_mode`.
pub(crate) fn guard_off_warning(fault: Option<&str>) -> String {
    let mut text = format!(
        "Task-id warning (#12897): this dispatch prompt has no line starting \
         `Task: <id>@MMDD` naming its Intent Ledger task, such as `Task: zz-T0x@0101`. {} \
         {GUARD_OFF_SENTENCE} Put the `Task:` line first in the next dispatch prompt.",
        task_ref::GOAL_ID_NOTE
    );
    if let Some(fault) = fault {
        text.push_str(&format!(" Also, {fault}; fix tm's config.toml."));
    }
    text
}

/// `carrier` with `notice` as its `additionalContext`, or the bare notice.
///
/// Test: `a_notice_merges_into_the_carrier_object`.
fn with_notice(carrier: Option<Value>, notice: Option<&str>) -> Option<Value> {
    let Some(text) = notice else {
        return carrier;
    };
    let Some(mut out) = carrier else {
        return Some(build_pretooluse_context_response(text));
    };
    if let Some(output) = out
        .get_mut("hookSpecificOutput")
        .and_then(Value::as_object_mut)
    {
        output.insert("additionalContext".to_owned(), Value::from(text));
    }
    Some(out)
}

/// [`gate`] with the mode, and the config fault that put it in force, given.
async fn gate_with_mode(
    refused: &DenyContext<'_>,
    payload: &Value,
    mode: TaskRefMode,
    fault: Option<&str>,
) -> Option<Option<String>> {
    match evaluate(payload.get("tool_input"), mode) {
        Verdict::Pass => Some(fault.map(fault_notice)),
        Verdict::Warn => {
            audit_warning(refused.url, payload).await;
            Some(Some(fault.map_or_else(
                || DISPATCH_WARNING.to_string(),
                warning_for_fault,
            )))
        }
        Verdict::Refuse => {
            // #13308: the refuse default a fault put in force is named, too.
            refuse(refused, &guard_policy::TASK_REF, &refusal(fault)).await;
            None
        }
    }
}

/// The context for a dispatch that names its task while a config fault put
/// the default mode in force (#12897).
///
/// Test: `a_config_fault_is_named_in_the_context`.
pub(crate) fn fault_notice(fault: &str) -> String {
    format!("Task-id config warning (#12897): {fault}. Fix tm's config.toml.")
}

/// The warn-mode notice when a config fault, not the file, chose the mode;
/// it never says the file holds "warn" (#12897).
///
/// Test: `a_config_fault_is_named_in_the_context`.
pub(crate) fn warning_for_fault(fault: &str) -> String {
    format!(
        "Task-id warning (#12897): this dispatch prompt has no line starting \
         `Task: <id>@MMDD` naming its Intent Ledger task, such as `Task: zz-T0x@0101`. {} \
         It runs because {fault}. Fix tm's config.toml, and put the `Task:` line first in the \
         next dispatch prompt.",
        task_ref::GOAL_ID_NOTE
    )
}

/// The audit row for a warned dispatch, shaped like the agent-cost warning
/// row (`pm_guard_decision: "warn"`) plus `pm_guard_check`, so warnings can be
/// counted.
///
/// Test: `the_warning_row_is_counted_as_a_task_ref_warn`.
pub(crate) fn warning_row(payload: &Value, cwd: &str) -> Value {
    let text = |key: &str| payload.get(key).and_then(Value::as_str).unwrap_or_default();
    serde_json::json!({
        "session_id": text("session_id"),
        "event": "PreToolUse",
        "payload": {
            "cwd": cwd,
            "tool": text("tool_name"),
            "pm_guard_decision": "warn",
            "pm_guard_check": CHECK,
            "pm_guard_reason": DISPATCH_WARNING,
        }
    })
}

/// Best-effort POST of [`warning_row`] to `<url>/hooks`; every error is
/// dropped, with the same 2 s bound as the agent-cost warning row.
async fn audit_warning(url: &str, payload: &Value) {
    let cwd = std::env::current_dir()
        .ok()
        .and_then(|p| p.to_str().map(str::to_owned))
        .unwrap_or_default();
    // #6288: over the daemon socket `main` resolved; never TCP.
    let _ = trusty_mpm::client::DaemonClient::new(url)
        .post("/hooks")
        .json(&warning_row(payload, &cwd))
        .timeout(std::time::Duration::from_secs(2))
        .send()
        .await;
}

/// The one stdout object for an ALLOW exit: the rewrite (if any) with the
/// notice merged in, the bare notice, or nothing.
///
/// Test: `a_warning_alone_is_one_object_with_no_decision`,
/// `a_warning_keeps_the_worktree_rewrite`, `no_warning_leaves_the_exit_unchanged`.
pub(crate) fn allow_output(notice: Option<&str>, rewrite: Option<&Value>) -> Option<String> {
    match (rewrite, notice) {
        (Some(input), notice) => Some(with_additional_context(
            &build_worktree_grant_response(input),
            notice,
        )),
        (None, Some(text)) => Some(build_pretooluse_context_response(text).to_string()),
        (None, None) => None,
    }
}

/// Print [`allow_output`], if any.
fn emit_allow(notice: Option<&str>, rewrite: Option<&Value>) {
    if let Some(out) = allow_output(notice, rewrite) {
        emit(out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::pm_guard_response::build_pm_guard_deny_response;

    fn input(prompt: Value) -> Value {
        serde_json::json!({ "subagent_type": "engineer", "prompt": prompt })
    }

    // #12897: a stamped or unstamped ledger line passes in both modes.
    #[test]
    fn a_dispatch_with_a_ledger_task_line_passes() {
        for prompt in [
            "Task: zz-T0x@0101\nFix it.",
            "Goal: zz-G00\nTask: zz-T0x\nFix it.",
        ] {
            for mode in [TaskRefMode::Warn, TaskRefMode::Refuse] {
                let tool_input = input(Value::from(prompt));
                assert_eq!(evaluate(Some(&tool_input), mode), Verdict::Pass, "{prompt}");
            }
        }
        for prompt in ["Task: ti-G01\nFix it.", "Fix #12897. Task: zz-T00"] {
            let tool_input = input(Value::from(prompt));
            assert_eq!(
                evaluate(Some(&tool_input), TaskRefMode::Refuse),
                Verdict::Refuse,
                "{prompt}"
            );
            assert_eq!(
                evaluate(Some(&tool_input), TaskRefMode::Warn),
                Verdict::Warn
            );
        }
    }

    // #14486: the refusal asks for the stamped form and offers no other.
    #[test]
    fn the_refusal_names_the_stamped_form() {
        assert!(DISPATCH_REFUSAL.contains("`Task: <id>@MMDD`"));
        assert!(DISPATCH_REFUSAL.contains("`Task: zz-T0x@0101`"));
        assert!(!DISPATCH_REFUSAL.contains("`Task: zz-T0x`"));
    }

    // #14486: both warnings ask for the stamped form and offer no other.
    #[test]
    fn the_warnings_name_the_stamped_form() {
        for text in [
            DISPATCH_WARNING.to_string(),
            warning_for_fault("zz"),
            guard_off_warning(None),
        ] {
            assert!(text.contains("`Task: <id>@MMDD`"), "{text}");
            assert!(text.contains("`Task: zz-T0x@0101`"), "{text}");
            assert!(!text.contains("`Task: zz-T0x`"), "{text}");
        }
    }

    // #13308: every dispatch warning and refusal says a goal id is no task id
    // and where task-less work goes; literal phrases, so the old wording fails.
    #[test]
    fn every_dispatch_text_says_a_goal_id_is_no_task_id() {
        let fault = "[pm] task_ref_mode could not be used: zz";
        for text in [
            DISPATCH_WARNING.to_owned(),
            DISPATCH_REFUSAL.to_owned(),
            refusal(Some(fault)),
            warning_for_fault(fault),
        ] {
            assert!(text.contains(task_ref::GOAL_ID_NOTE), "{text}");
            assert!(text.contains("is not accepted as a task id"), "{text}");
            assert!(
                text.contains("goes under an existing task id, or waits"),
                "{text}"
            );
        }
        // Goal ids stay rejected in both modes.
        let goal = input(Value::from("Task: zz-G05@1223\nFix it."));
        assert_eq!(evaluate(Some(&goal), TaskRefMode::Refuse), Verdict::Refuse);
        assert_eq!(evaluate(Some(&goal), TaskRefMode::Warn), Verdict::Warn);
    }

    // #12897: a missing, null, numeric or array `prompt` is no task line.
    #[test]
    fn a_missing_or_non_string_prompt_has_no_task_line() {
        let no_prompt = serde_json::json!({ "subagent_type": "engineer" });
        assert_eq!(
            evaluate(Some(&no_prompt), TaskRefMode::Refuse),
            Verdict::Refuse
        );
        assert_eq!(evaluate(None, TaskRefMode::Refuse), Verdict::Refuse);
        for wrong in [
            Value::Null,
            Value::from(7),
            serde_json::json!(["Task: zz-T00"]),
        ] {
            let tool_input = input(wrong);
            assert_eq!(
                evaluate(Some(&tool_input), TaskRefMode::Refuse),
                Verdict::Refuse
            );
            assert_eq!(
                evaluate(Some(&tool_input), TaskRefMode::Warn),
                Verdict::Warn
            );
        }
    }

    // #12897: warn mode with no rewrite prints exactly one object: context, no decision.
    #[test]
    fn a_warning_alone_is_one_object_with_no_decision() {
        let out = allow_output(Some(DISPATCH_WARNING), None).expect("one object");
        let parsed: Value = serde_json::from_str(&out).expect("exactly one JSON object");
        let hso = &parsed["hookSpecificOutput"];
        assert_eq!(hso["additionalContext"], DISPATCH_WARNING);
        assert!(hso.get("permissionDecision").is_none(), "{out}");
        assert!(out.contains("Task: <id>"), "{out}");
    }

    // #12897: the worktree grant's `updatedInput` survives the merged notice.
    #[test]
    fn a_warning_keeps_the_worktree_rewrite() {
        let rewrite = serde_json::json!({ "prompt": "x", "isolation": "worktree" });
        let out = allow_output(Some(DISPATCH_WARNING), Some(&rewrite)).expect("one object");
        let parsed: Value = serde_json::from_str(&out).expect("exactly one JSON object");
        let hso = &parsed["hookSpecificOutput"];
        assert_eq!(hso["updatedInput"], rewrite);
        assert_eq!(hso["additionalContext"], DISPATCH_WARNING);
        assert!(hso.get("permissionDecision").is_none(), "{out}");
    }

    // #12897: with a task line there is no notice, so the exit is as before.
    #[test]
    fn no_warning_leaves_the_exit_unchanged() {
        assert_eq!(allow_output(None, None), None);
        let rewrite = serde_json::json!({ "prompt": "Task: zz-T00\nx" });
        assert_eq!(
            allow_output(None, Some(&rewrite)),
            Some(build_worktree_grant_response(&rewrite))
        );
    }

    // #12897 AC3: the pm-guard-off notice rides the rules carrier's object,
    // keeping its `updatedInput`; with no carrier it is a bare context object.
    #[test]
    fn a_notice_merges_into_the_carrier_object() {
        let rewrite = serde_json::json!({ "prompt": "x" });
        let carrier = serde_json::json!({
            "hookSpecificOutput": { "hookEventName": "PreToolUse", "updatedInput": rewrite }
        });
        let out = with_notice(Some(carrier.clone()), Some(DISPATCH_WARNING)).expect("one object");
        let hso = &out["hookSpecificOutput"];
        assert_eq!(hso["updatedInput"], rewrite);
        assert_eq!(hso["additionalContext"], DISPATCH_WARNING);
        assert!(hso.get("permissionDecision").is_none(), "{out}");
        assert_eq!(
            with_notice(None, Some(DISPATCH_WARNING)),
            Some(build_pretooluse_context_response(DISPATCH_WARNING))
        );
        assert_eq!(with_notice(Some(carrier.clone()), None), Some(carrier));
        assert_eq!(with_notice(None, None), None);
    }

    // #12897: the deny names GP-057 and the `Task:` line.
    #[test]
    fn the_refusal_names_the_policy_and_the_task_line() {
        let deny = build_pm_guard_deny_response(&guard_policy::TASK_REF, DISPATCH_REFUSAL);
        let text = deny.to_string();
        assert!(text.contains("GP-057"), "{text}");
        assert!(text.contains("task-ref"), "{text}");
        assert!(text.contains("Task: <id>"), "{text}");
        assert_eq!(deny["hookSpecificOutput"]["permissionDecision"], "deny");
    }

    // #12897: the audit row is the agent-cost warn row plus `pm_guard_check`.
    #[test]
    fn the_warning_row_is_counted_as_a_task_ref_warn() {
        let payload = serde_json::json!({ "session_id": "zz-s", "tool_name": "Agent" });
        let row = warning_row(&payload, "/w");
        assert_eq!(row["event"], "PreToolUse");
        assert_eq!(row["session_id"], "zz-s");
        assert_eq!(row["payload"]["pm_guard_decision"], "warn");
        assert_eq!(row["payload"]["pm_guard_check"], "task-ref");
        assert_eq!(row["payload"]["tool"], "Agent");
    }

    // #12897: a daemon that is not there costs the post, never the warning.
    #[tokio::test]
    async fn a_failed_audit_post_keeps_the_warning() {
        let payload = serde_json::json!({
            "session_id": "zz-s",
            "tool_name": "Agent",
            "tool_input": { "subagent_type": "engineer", "prompt": "Fix it." },
        });
        // Port 1 refuses the connection, as in the sibling deny tests.
        let refused = DenyContext::from_payload("http://127.0.0.1:1", &payload);
        let notice = gate_with_mode(&refused, &payload, TaskRefMode::Warn, None).await;
        assert_eq!(notice, Some(Some(DISPATCH_WARNING.to_string())));
    }

    // #12897: a config fault reaches the hook context on both arms, and the
    // warn-mode text never claims the file says "warn". #13308: a fault now
    // takes refuse, so the warn arm here is reached only with an explicit
    // `warn`; the pairing is kept so the wording stays mode-independent.
    #[tokio::test]
    async fn a_config_fault_is_named_in_the_context() {
        let fault = "[pm] task_ref_mode could not be used: zz";
        let payload = |prompt: &str| {
            serde_json::json!({
                "session_id": "zz-s",
                "tool_name": "Agent",
                "tool_input": { "subagent_type": "engineer", "prompt": prompt },
            })
        };
        let missing = payload("Fix it.");
        let refused = DenyContext::from_payload("http://127.0.0.1:1", &missing);
        let notice = gate_with_mode(&refused, &missing, TaskRefMode::Warn, Some(fault)).await;
        let text = notice.flatten().expect("a notice");
        assert!(
            text.contains(fault) && text.contains("Task: <id>"),
            "{text}"
        );
        assert!(!text.contains("is \"warn\""), "{text}");
        let tagged = payload("Task: zz-T0x\nFix it.");
        let notice = gate_with_mode(&refused, &tagged, TaskRefMode::Warn, Some(fault)).await;
        assert_eq!(notice, Some(Some(fault_notice(fault))));
    }

    // #13308: with pm-guard off the dispatch runs because the guard is off;
    // the text never claims a "warn" mode, an opt-out, or a fault as the cause.
    #[test]
    fn the_guard_off_warning_names_the_guard_not_the_mode() {
        let fault =
            "[pm] task_ref_mode could not be used: zz; the compiled default \"refuse\" applies";
        for (text, named) in [
            (guard_off_warning(None), None),
            (guard_off_warning(Some(fault)), Some(fault)),
        ] {
            assert!(text.starts_with("Task-id warning (#12897)"), "{text}");
            assert!(text.contains("`Task: <id>@MMDD`"), "{text}");
            assert!(text.contains(GUARD_OFF_SENTENCE), "{text}");
            assert!(text.contains(task_ref::GOAL_ID_NOTE), "{text}");
            assert!(!text.contains("in force is"), "{text}");
            assert!(!text.contains("opt-out"), "{text}");
            assert!(!text.contains("It runs because"), "{text}");
            assert_eq!(named.is_some_and(|f| text.contains(f)), named.is_some());
        }
    }

    // #13308: a refusal the fault caused names the fault, not the file's "refuse".
    #[test]
    fn a_config_fault_is_named_in_the_refusal() {
        assert_eq!(refusal(None), DISPATCH_REFUSAL);
        let fault = "[pm] task_ref_mode could not be used: zz";
        let text = refusal(Some(fault));
        assert!(
            text.contains(fault) && text.contains("Task: <id>"),
            "{text}"
        );
        assert!(!text.contains("in force is"), "{text}");
    }
}
