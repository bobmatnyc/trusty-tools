//! The hard floor of `tm hook --pm-guard`, and the Architect exemption (#8878).
//!
//! Why: design of record D8 (#8878) makes the floor hold under
//! `TRUSTY_MPM_PM_UNRESTRICTED` and `TRUSTY_MPM_DISABLE_HOOKS`: no secret
//! values in the transcript, no `rm -rf` of `$HOME` or `/`, and the D4
//! additions. The Architect rulings for PR 2b (#8878, comment 5889258808)
//! exempt the process-bound Architect from the D4 remainder and from the D5
//! rules, and keep the existing floors universal, the Architect included.
//! What: [`deny_floors`] runs first in `pm_guard`, ahead of both bypasses, and
//! prints the first deny [`evaluate_floors`] returns. Universal: the
//! trust-anchor rule (with its own Architect exemption), a command the guard
//! cannot classify (`$'…'` quoting, #6660), a destructive delete
//! of a root-class target or an unresolvable one, and a secret-file read or
//! printed credential — evaluated here only under a bypass, because the
//! guarded path reaches the same rules at their own sites, in their original
//! order. The secret read goes through the same gated function on both paths
//! (#8939, `pm_guard_architect_envfile`), whose `tm env` exemption is audited
//! here. Architect-exempt, on every path: the D4 remainder
//! (`pm_guard_bash::evaluate_d4_floor`) and, since #8902, any tmux verb aimed
//! at the Architect's pane (`pm_guard_bash::evaluate_architect_pane`).
//! Universal on every path since #9001: a tmux target that does not resolve
//! exactly to an existing pane, window or session
//! (`pm_guard_bash::evaluate_tmux_exact_target`); since #10033, any
//! `tm fleet relaunch` (`pm_guard_bash::evaluate_fleet_relaunch`); since
//! #11821 P6b, any `tm paths set` (`pm_guard_paths_set`); since
//! #10665, a tmux kill of the fleet's server or of a `tm-` session
//! (`pm_guard_bash::kill_server`), and since #14510 a script shown to end that
//! server; since #12199, a subagent's by-name
//! `pkill`/`killall` (`pm_guard_bash::kill_server::name_kill`); since #8878 PR2a, a write of the presence
//! key's Keychain item (`pm_guard_presence_key`); its other findings are log-only (ruling
//! Dac): [`ArchitectGate::record_would_refuse`] keeps one, and
//! [`deny_floors`] records it.
//! [`ArchitectGate`] is the one
//! identity answer for the D4 remainder and the D5 call sites in `pm_guard`;
//! it asks [`architect_main_thread`] at most once, and only when a rule
//! would deny. A D4 or pane deny names the identity check that failed (#8878
//! PR-I).
//! FAIL-CLOSED: the exemption is granted only when
//! [`architect_main_thread`] establishes the identity; every failure
//! there is "not the Architect", so the rule denies.
//! Test: `pm_guard_floor_tests.rs`; end to end in
//! `tests/tm_hook_pm_guard_trust_anchor_8878.rs`.

use std::cell::OnceCell;
use std::path::Path;

use serde_json::Value;
use trusty_mpm::core::config::MpmConfig;

use crate::commands::pm_guard_architect_envfile::{
    EnvfileCall, audit_envfile_allow, evaluate_secret_file_read_gated,
};
use crate::commands::pm_guard_architect_reason::{
    NotArchitect, architect_main_thread, with_identity,
};
use crate::commands::pm_guard_bash::fleet_relaunch::{
    FLEET_RELAUNCH_RULE, evaluate_fleet_relaunch,
};
use crate::commands::pm_guard_bash::kill_server::name_kill::{
    PROCESS_NAME_KILL_RULE, evaluate_name_kill,
};
use crate::commands::pm_guard_bash::kill_server::{
    KillVerdict, Kills, ServerEnv, TMUX_KILL_SERVER_RULE, evaluate_tmux_kill_server,
};
use crate::commands::pm_guard_bash::plain_reading;
use crate::commands::pm_guard_bash::{
    ARCHITECT_PANE_RULE, GitProbe, LiveGit, LivePanes, PaneProbe, TMUX_TARGET_RULE,
    evaluate_architect_pane, evaluate_d4_floor, evaluate_destructive_delete_command,
    evaluate_tmux_exact_target, unclassifiable_reason,
};
use crate::commands::pm_guard_deny_log::{DenyContext, record_would_refuse};
use crate::commands::pm_guard_fanout::caller_is_subagent;
use crate::commands::pm_guard_paths_set::evaluate_paths_set;
use crate::commands::pm_guard_presence::evaluate_presence_verbs;
use crate::commands::pm_guard_presence_key::evaluate_presence_key_write;
use crate::commands::pm_guard_refusal::refuse;
use crate::commands::pm_guard_secret_script::presence_key::evaluate_script_body_presence_key;
use crate::commands::pm_guard_secret_script::tmux_kill::evaluate_script_body_tmux_kill;
use crate::commands::pm_guard_trust_anchor::{self, HookEnv, TRUST_ANCHOR_RULE};
use trusty_mpm::core::guard_policy;

/// The rule name recorded with a D4-remainder deny.
pub(crate) const D4_FLOOR_RULE: &str = "d4-floor";

/// Whether this call is the process-bound Architect's main thread, asked once.
///
/// Why: the D4 remainder and the D5 rules share one exemption, and the
/// identity walks the process table, so it is resolved lazily and cached.
/// What: [`Self::identity`] runs [`architect_main_thread`] over the payload,
/// the hook environment and the user config on first use, and caches the
/// verdict with its reason. It also carries the #8939 env-file exemption the
/// secret-read rule granted, for the audit line.
/// Test: `the_architect_is_exempt_from_the_d4_remainder`,
/// `every_identity_failure_denies_the_d4_remainder`.
pub(crate) struct ArchitectGate<'a> {
    payload: &'a Value,
    env: HookEnv,
    config: Box<dyn Fn() -> MpmConfig + 'a>,
    verdict: OnceCell<Result<(), NotArchitect>>,
    envfile: OnceCell<EnvfileCall>,
    /// #10665 (ruling Dac): the first log-only floor finding of this run.
    would_refuse: OnceCell<FloorDeny>,
}

impl<'a> ArchitectGate<'a> {
    /// The gate over this process's environment and the user config.
    pub(crate) fn ambient(payload: &'a Value) -> Self {
        Self::new(payload, HookEnv::ambient(), MpmConfig::load_default)
    }

    /// The gate over explicit inputs.
    pub(crate) fn new(
        payload: &'a Value,
        env: HookEnv,
        config: impl Fn() -> MpmConfig + 'a,
    ) -> Self {
        Self {
            payload,
            env,
            config: Box::new(config),
            verdict: OnceCell::new(),
            envfile: OnceCell::new(),
            would_refuse: OnceCell::new(),
        }
    }

    /// The hook environment the identity is read from.
    pub(crate) fn env(&self) -> &HookEnv {
        &self.env
    }

    /// The user config, from the reader the identity check uses (#8939 Q2).
    pub(crate) fn config(&self) -> MpmConfig {
        // #13887: a disk read, off the text clock.
        crate::commands::pm_guard_text_clock::outside(|| (self.config)())
    }

    /// Record the env-file call the #8939 exemption let through.
    pub(crate) fn record_envfile(&self, call: EnvfileCall) {
        let _ = self.envfile.set(call);
    }

    /// The env-file call the #8939 exemption let through, if any.
    pub(crate) fn envfile(&self) -> Option<&EnvfileCall> {
        self.envfile.get()
    }

    /// Keep the first log-only floor finding: the call runs, the hook records
    /// it (#10665, ruling Dac).
    pub(crate) fn record_would_refuse(&self, rule: &'static str, reason: String) {
        let _ = self.would_refuse.set(FloorDeny { rule, reason });
    }

    /// The log-only floor finding [`Self::record_would_refuse`] kept, if any.
    pub(crate) fn would_refuse(&self) -> Option<&FloorDeny> {
        self.would_refuse.get()
    }

    /// Whether the call is the Architect's main thread (#8878, ruling A).
    pub(crate) fn is_architect(&self) -> bool {
        self.identity().is_ok()
    }

    /// [`Self::is_architect`], naming the first failed check (#8878 PR-I).
    pub(crate) fn identity(&self) -> Result<(), NotArchitect> {
        *self
            .verdict
            // #13887: launch records, processes and config: off the text clock.
            .get_or_init(|| {
                crate::commands::pm_guard_text_clock::outside(|| {
                    architect_main_thread(self.payload, &self.env, &*self.config)
                })
            })
    }
}

/// A floor deny: the rule name recorded with it, and the reason printed.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct FloorDeny {
    pub(crate) rule: &'static str,
    pub(crate) reason: String,
}

/// Print and audit the first floor deny; `true` when the call was denied.
///
/// Why: `pm_guard` calls this before `TRUSTY_MPM_DISABLE_HOOKS` and
/// `TRUSTY_MPM_PM_UNRESTRICTED` are read (#8878, D8).
/// What: [`evaluate_floors`] against the live repository.
/// Test: `the_floors_hold_under_each_bypass` (integration).
pub(crate) async fn deny_floors(
    url: &str,
    payload: &Value,
    hook_cwd: &Path,
    gate: &ArchitectGate<'_>,
    bypassed: bool,
) -> bool {
    let probes = Probes {
        git: &LiveGit,
        panes: &LivePanes::ambient(),
    };
    // #14108: every reading of a command.
    let found = plain_reading::judge_payload(payload, |payload| {
        evaluate_floors(payload, hook_cwd, gate, &probes, bypassed)
    });
    // #10665 (ruling Dac): a log-only finding is recorded, never refused.
    if let Some(seen) = gate.would_refuse() {
        record_would_refuse(
            &DenyContext::from_payload(url, payload),
            seen.rule,
            &seen.reason,
        );
    }
    let Some(deny) = found else {
        // #8939: an env-file exemption granted under a bypass is audited here.
        audit_envfile_allow(&DenyContext::from_payload(url, payload), gate).await;
        return false;
    };
    // #10641: the label names the policy entry; a miss is still a refusal (GP-000).
    let policy = guard_policy::for_rule(deny.rule);
    refuse(
        &DenyContext::from_payload(url, payload),
        policy,
        &deny.reason,
    )
    .await;
    true
}

/// The first floor a call hits, or `None`.
///
/// What: see the module doc; a payload with no tool name hits none (the
/// guarded path denies it later). `hook_cwd` places relative paths. The
/// universal floors are evaluated only when `bypassed`.
/// Test: `the_universal_floors_bind_the_architect`,
/// `the_architect_is_exempt_from_the_d4_remainder`,
/// `every_identity_failure_denies_the_d4_remainder`,
/// `fleet_relaunch_binds_every_caller_on_every_path`,
/// `paths_set_binds_every_caller_on_every_path`,
/// `a_subagent_name_kill_is_refused_and_a_pm_one_runs_12199`.
pub(crate) fn evaluate_floors(
    payload: &Value,
    hook_cwd: &Path,
    gate: &ArchitectGate<'_>,
    probes: &Probes<'_>,
    bypassed: bool,
) -> Option<FloorDeny> {
    // #13887: the rule's text work counts on the deadline's text clock.
    let _text = crate::commands::pm_guard_text_clock::stretch();
    let tool_name = payload.get("tool_name").and_then(Value::as_str)?;
    let command = (tool_name == "Bash").then(|| {
        payload
            .get("tool_input")
            .and_then(|v| v.get("command"))
            .and_then(Value::as_str)
            .unwrap_or_default()
    });
    if bypassed && let Some(deny) = universal_floor(payload, tool_name, command, hook_cwd, gate) {
        return Some(deny);
    }
    // #8878 D4 remainder: the process-bound Architect is exempt.
    if let Some(reason) = command.and_then(|c| evaluate_d4_floor(c, hook_cwd, probes.git))
        && let Err(why) = gate.identity()
    {
        // #8878 PR-I: the deny names the identity check that failed.
        return Some(FloorDeny {
            rule: D4_FLOOR_RULE,
            reason: with_identity(reason, why),
        });
    }
    // #10665: an inherited `$TMUX` beats `TMUX_TMPDIR` (not `-L`/`-S`), so a
    // kill of the fleet's server or a `tm-` session is refused for every
    // caller. #14510: so is a call that runs a script shown to end all
    // other sessions with `kill-session -a`, or to end that
    // server. Ruling Dac: every other finding is a would-refuse the hook
    // records while the call runs; the script is judged behind one too.
    if let Some(c) = command {
        let env = ServerEnv::from_process();
        let typed = std::iter::once_with(|| evaluate_tmux_kill_server(c, &env));
        let scripts =
            std::iter::once_with(|| evaluate_script_body_tmux_kill(c, hook_cwd, &env, Kills::All));
        for verdict in typed.chain(scripts).flatten() {
            match verdict {
                KillVerdict::Refuse(reason) => {
                    return Some(FloorDeny {
                        rule: TMUX_KILL_SERVER_RULE,
                        reason,
                    });
                }
                KillVerdict::LogOnly(reason) => {
                    gate.record_would_refuse(TMUX_KILL_SERVER_RULE, reason);
                }
            }
        }
    }
    // #12199: an agent stops only what it started; a by-name `pkill` or
    // `killall` from a subagent is refused (ruling 12-02: observed shape only).
    if let Some(reason) = command
        .filter(|_| caller_is_subagent(payload))
        .and_then(|c| evaluate_name_kill(c, payload.get("session_id").and_then(Value::as_str)))
    {
        return Some(FloorDeny {
            rule: PROCESS_NAME_KILL_RULE,
            reason,
        });
    }
    // #8902: no tmux verb aimed at the Architect's pane; the Architect is exempt.
    if let Some(reason) = command.and_then(|c| evaluate_architect_pane(c, probes.panes))
        && let Err(why) = gate.identity()
    {
        return Some(FloorDeny {
            rule: ARCHITECT_PANE_RULE,
            reason: with_identity(reason, why),
        });
    }
    // #9001: a tmux target must resolve exactly; every caller is bound.
    if let Some(reason) = command.and_then(|c| evaluate_tmux_exact_target(c, probes.panes)) {
        return Some(FloorDeny {
            rule: TMUX_TARGET_RULE,
            reason,
        });
    }
    // #10033: `tm fleet relaunch` replaces the Architect's pane; no hooked
    // session runs it, the Architect included, so no gate is asked.
    if let Some(reason) = command.and_then(evaluate_fleet_relaunch) {
        return Some(FloorDeny {
            rule: FLEET_RELAUNCH_RULE,
            reason,
        });
    }
    // #11821 P6b: `tm paths set` writes install.toml, a trust anchor; no
    // hooked session runs it, the Architect included, so no gate is asked.
    if let Some(reason) = command.and_then(evaluate_paths_set) {
        return Some(FloorDeny {
            rule: TRUST_ANCHOR_RULE,
            reason,
        });
    }
    // #8878 PR2a: `tm presence` and `tm fleet bind` are anchor writes for PMs
    // and agents; the Architect's main thread runs them bound or unbound.
    if let Some(reason) = command.and_then(evaluate_presence_verbs)
        && let Err(why) = gate.identity()
        && !matches!(why, NotArchitect::Launch(_))
    {
        return Some(FloorDeny {
            rule: TRUST_ANCHOR_RULE,
            reason: with_identity(reason, why),
        });
    }
    // #8878 PR2a critic HIGH: no hooked caller, the Architect included,
    // writes the presence key's Keychain item, inline or from a script.
    if let Some(reason) = command.and_then(|c| {
        evaluate_presence_key_write(c).or_else(|| evaluate_script_body_presence_key(c, hook_cwd))
    }) {
        return Some(FloorDeny {
            rule: TRUST_ANCHOR_RULE,
            reason,
        });
    }
    None
}

/// What the floors read from the live system: git branches and tmux panes.
pub(crate) struct Probes<'a> {
    pub(crate) git: &'a dyn GitProbe,
    pub(crate) panes: &'a dyn PaneProbe,
}

/// The existing floors (#8878 D8), universal: the Architect is not exempt,
/// bar the trust-anchor rule's own Architect exemption.
fn universal_floor(
    payload: &Value,
    tool_name: &str,
    command: Option<&str>,
    hook_cwd: &Path,
    gate: &ArchitectGate<'_>,
) -> Option<FloorDeny> {
    let deny = |rule, reason: String| Some(FloorDeny { rule, reason });
    let tool_input = payload.get("tool_input");
    // #8878 fix round: `$'\x2f'` decoding hides a path or program from every
    // rule below, so a command the guard cannot read denies here too, as it
    // does first on the guarded path (#6660).
    // #9001: the refusal names the `$'…'` token it cannot decode.
    if let Some(reason) = command.and_then(unclassifiable_reason) {
        return deny("unclassifiable-command", reason);
    }
    // A delete of `$HOME` or `/`, or one whose target cannot be resolved.
    // #8454: ahead of the trust anchor, as on the guarded path, now that the
    // anchor also reads delete verbs — a root delete keeps its own reason.
    if let Some(class) = command.and_then(|c| evaluate_destructive_delete_command(c, hook_cwd))
        && class.is_floor()
    {
        return deny("destructive-delete", class.reason().to_string());
    }
    if let Some(reason) = pm_guard_trust_anchor::evaluate(payload, &gate.env, &*gate.config) {
        return deny(TRUST_ANCHOR_RULE, reason);
    }
    // No secret value reaches the transcript; #8939: the same gated decision
    // as the guarded path, so the Architect's `tm env` exemption holds here.
    // #8625: the deny carries its own label (`kuzu-store-read`, ruling Q7).
    // #13183: a `[pm_guard.rules]` key lifts the same script-body arms here too.
    evaluate_secret_file_read_gated(tool_name, tool_input, hook_cwd, gate)
}

/// Whether the `TRUSTY_MPM_PM_UNRESTRICTED=1` bypass is active.
///
/// Why: split out (moved here from `pm_guard.rs` for its line cap, #10574) so the exact-`"1"` matching rule has one definition.
/// What: `true` only when [`super::pm_guard::PM_UNRESTRICTED_ENV`] is set to exactly `"1"`.
/// Test: exercised via `tests/tm_hook_pm_guard.rs::pm_guard_bypass_env_allows_all`.
pub(crate) fn pm_unrestricted() -> bool {
    std::env::var(super::pm_guard::PM_UNRESTRICTED_ENV)
        .map(|v| v == "1")
        .unwrap_or(false)
}

#[cfg(test)]
#[path = "pm_guard_floor_tests.rs"]
pub(crate) mod tests;
