//! The shared tmux server's kill rule in `tm hook --egress-guard` (#14510).
//!
//! Why: `[pm_guard] enabled = false` leaves `tm hook --pm-guard` out, and with
//! it the `tmux-kill-server` rule. On 2026-12-27 a script then ended the
//! fleet's tmux server and every session on it. Owner ruling "Block it
//! everywhere": this one rule holds with the setting off; no other pm-guard
//! rule comes back. This hook has no off switch, so it carries the rule.
//! What: [`check`] judges a `Bash` call this hook would allow, for every
//! caller: the typed command, then the scripts it runs, each for the server
//! and for `kill-session -a` (`Kills::ServerOnly`,
//! #14510). A finding that does not refuse is recorded as a
//! would-refuse. With pm-guard on, that hook gives the refusal, so this one
//! stays silent and a call gets one ([`pm_guard_is_on`]).
//! Fail-open arms, each on purpose: a script the rule cannot judge, or that
//! takes more work than one call may spend, runs and is recorded. The typed
//! text is read under this hook's own rule: a spent budget or a panic denies.
//! Residual: a session that started with the setting off has no pm-guard hook
//! until its next launch, so a setting switched on meanwhile leaves this rule
//! to neither hook until then.
//! Test: `tests/tm_hook_tmux_kill_server_14510.rs`,
//! `only_a_config_that_reads_as_on_leaves_the_rule_to_pm_guard_14510`.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};

use serde_json::Value;
use trusty_mpm::core::config::MpmConfig;
use trusty_mpm::core::config_base::framework_root_under;

use crate::commands::egress_guard::{BASH_TOOL, Verdict};
use crate::commands::hook_stdin::HookStdinError;
use crate::commands::pm_guard_bash::kill_server::{
    KillVerdict, Kills, ServerEnv, TMUX_KILL_SERVER_RULE, evaluate_kills,
};
use crate::commands::pm_guard_bash::plain_reading;
use crate::commands::pm_guard_deny_log::{DenyContext, record_would_refuse};
use crate::commands::pm_guard_secret_script::tmux_kill::evaluate_script_body_tmux_kill;
use crate::commands::pm_guard_work_budget as work_budget;

/// What a script whose reading unwound is recorded as.
const UNREAD_SCRIPT: &str = "the tmux kill rule (#14510) did not judge the scripts this command \
     runs: reading them took more work than the guard spends on one call, or failed. The call runs";

/// `first`, or this rule's deny for a call `first` allows.
///
/// What: see the module doc. `home` holds the user config; `url` is for the
/// record only.
/// Test: `tests/tm_hook_tmux_kill_server_14510.rs`.
pub(crate) fn check(
    first: Verdict,
    read: &Result<Value, HookStdinError>,
    home: Option<&Path>,
    url: &str,
) -> Verdict {
    let (Verdict::Allow, Ok(payload)) = (&first, read) else {
        return first;
    };
    let is_bash = payload.get("tool_name").and_then(Value::as_str) == Some(BASH_TOOL);
    if !is_bash || pm_guard_is_on(home) {
        return first;
    }
    // Its own budget: what the rules before it spent must not refuse a call here.
    work_budget::open(work_budget::CALL_LIMIT);
    let env = ServerEnv::from_process();
    let cwd = payload
        .get("cwd")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_default();
    let mut soft = None;
    let typed = refusal_of(payload, &mut soft, |command| {
        evaluate_kills(command, &env, Kills::ServerOnly)
    });
    let refused = typed.or_else(|| {
        work_budget::open(work_budget::CALL_LIMIT);
        catch_unwind(AssertUnwindSafe(|| {
            refusal_of(payload, &mut soft, |command| {
                evaluate_script_body_tmux_kill(command, &cwd, &env, Kills::ServerOnly)
            })
        }))
        .unwrap_or_else(|_| {
            // The record below runs with a fresh budget, not the spent one.
            work_budget::open(work_budget::CALL_LIMIT);
            soft.get_or_insert_with(|| UNREAD_SCRIPT.to_string());
            None
        })
    });
    if let Some(reason) = refused {
        let note = "`[pm_guard] enabled = false` does not turn";
        let reason = if reason.contains(note) {
            reason
        } else {
            format!("{reason} {note} this rule off.")
        };
        return Verdict::Deny {
            check: TMUX_KILL_SERVER_RULE,
            reason,
        };
    }
    if let Some(why) = soft {
        let ctx = DenyContext::from_payload(url, payload);
        record_would_refuse(&ctx, TMUX_KILL_SERVER_RULE, &why);
    }
    first
}

/// The first refusal `rule` gives over the readings of the command (#14108);
/// its first other finding goes to `soft`.
fn refusal_of(
    payload: &Value,
    soft: &mut Option<String>,
    rule: impl Fn(&str) -> Option<KillVerdict>,
) -> Option<String> {
    plain_reading::judge_payload(payload, |payload| {
        let command = payload.pointer("/tool_input/command")?.as_str()?;
        match rule(command)? {
            KillVerdict::Refuse(why) => Some(why),
            KillVerdict::LogOnly(why) => {
                soft.get_or_insert(why);
                None
            }
        }
    })
}

/// Whether `tm hook --pm-guard` runs beside this hook and judges the call.
///
/// Why: a config that does not read counts as "on" for a launch, which then
/// registers the hook. Here it says nothing about the running session, so it
/// is "not on": two refusals are better than none.
/// What: a missing config file is on, the default; an unknown home, an
/// unreadable file and one that does not parse are not.
/// Test: `only_a_config_that_reads_as_on_leaves_the_rule_to_pm_guard_14510`.
fn pm_guard_is_on(home: Option<&Path>) -> bool {
    let Some(home) = home else {
        return false;
    };
    match std::fs::read_to_string(framework_root_under(home).join("config.toml")) {
        Ok(raw) => toml::from_str::<MpmConfig>(&raw).is_ok_and(|config| config.pm_guard.enabled),
        Err(err) => err.kind() == std::io::ErrorKind::NotFound,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_config_that_reads_as_on_leaves_the_rule_to_pm_guard_14510() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(!pm_guard_is_on(None));
        assert!(pm_guard_is_on(Some(dir.path())), "no file is the default");
        let root = framework_root_under(dir.path());
        std::fs::create_dir_all(&root).expect("mkdir");
        let config = root.join("config.toml");
        for (raw, on) in [
            ("[pm_guard]\nenabled = true\n", true),
            ("", true),
            ("[pm_guard]\nenabled = false\n", false),
            ("[pm_guard\nenabled = true\n", false),
            ("[pm_guard]\nenabled = \"yes\"\n", false),
        ] {
            std::fs::write(&config, raw).expect("write config");
            assert_eq!(pm_guard_is_on(Some(dir.path())), on, "{raw:?}");
        }
        std::fs::remove_file(&config).expect("remove");
        std::fs::create_dir(&config).expect("a folder cannot be read as a file");
        assert!(!pm_guard_is_on(Some(dir.path())));
    }
}
