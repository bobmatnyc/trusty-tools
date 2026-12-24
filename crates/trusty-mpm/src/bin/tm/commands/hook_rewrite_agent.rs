//! The subagent name a compressing Bash rewrite hands to `tm compress` (#11034).
//!
//! Why: a `compress` savings row must name the subagent that made the call or
//! say it was the main session. Only the `PreToolUse` payload knows that;
//! `tm compress` runs later in the shell and cannot ask.
//! What: [`with_agent`] adds ` --agent="<name>"` to the `tm compress` call of a
//! rewrite response and calls this binary there by its full path. `tm hook` and
//! `tm hook --pm-guard` both print through it, because the two must emit the
//! same command (#8261). A name this module cannot vouch for adds nothing, and
//! the row then reads as unknown.
//! The full path is what makes the flags safe: a `tm` the shell finds on `PATH`
//! can be older than the hook, refuse a flag and cost the user's command its
//! output, or be a mise starter that no check here would recognise.
//! Test: `the_own_path_and_flag_land_on_the_filter_in_every_shape`,
//! `a_special_character_in_the_own_path_cannot_change_the_command`,
//! `a_response_without_a_filter_or_a_name_is_unchanged`, and end to end
//! `a_compress_row_names_its_subagent_or_the_main_session`,
//! `a_mise_starter_first_on_path_keeps_the_subagent_on_the_row`,
//! `an_older_tm_on_path_never_costs_the_command_its_output`.

use std::path::Path;

use serde_json::Value;
use trusty_mpm::core::savings_compress::caller_agent;

/// What follows the program word in the filter call every rewrite carries.
const CALL: &str = " compress --tool \"";

/// `response` with its `tm compress` call pointed at this binary, and the
/// calling agent added when it is known.
///
/// What: `response` unchanged when it does not parse, when its command runs no
/// `tm compress`, or when this binary's path cannot stand in for `tm`
/// ([`own_word`]).
/// Test: `a_response_without_a_filter_or_a_name_is_unchanged`,
/// `an_older_tm_on_path_never_costs_the_command_its_output`.
pub(crate) fn with_agent(response: String, payload: Option<&Value>) -> String {
    // A process trusty-mpm spawned as a sub-agent has no `agent_id` either.
    let nested = std::env::var_os(super::misc::SUB_AGENT_ENV).is_some();
    let name = payload.and_then(|p| caller_agent(p, !nested));
    let Some(own) = std::env::current_exe().ok().and_then(|exe| own_word(&exe)) else {
        return response;
    };
    let Ok(mut value) = serde_json::from_str::<Value>(&response) else {
        return response;
    };
    let slot = &mut value["hookSpecificOutput"]["updatedInput"]["command"];
    let Some(owned) = slot
        .as_str()
        .and_then(|c| own_command(c, &own, name.as_deref()))
    else {
        return response;
    };
    *slot = Value::String(owned);
    value.to_string()
}

/// The shell word that runs the binary `exe`, or `None` when it cannot.
///
/// What: the directory quoted for the shell, then `/tm` in plain text, because
/// `hook_bash_decision` and `hook_chain_shape` recognise a rewrite by the text
/// `tm compress --tool`. `None` for a binary not named `tm` or a path that is
/// not UTF-8: the command then keeps its bare `tm`, without a caller.
/// Test: `a_special_character_in_the_own_path_cannot_change_the_command`.
fn own_word(exe: &Path) -> Option<String> {
    let dir = exe.to_str()?.strip_suffix("/tm")?;
    Some(format!("{}/tm", shlex::try_quote(dir).ok()?))
}

/// `command` with its filter call run by `own`, or `None` when it has none.
///
/// What: the isolated shape starts with the filter, and the flag goes before its
/// ` -- `. The pipe shapes end with the filter, optionally with ` --chain <n>`,
/// and the flag goes last. Any other place the text occurs is an argument of the
/// user's own command and stays as it is.
/// `name` is [`caller_agent`]'s, so it needs no escaping inside double quotes.
/// Test: `the_own_path_and_flag_land_on_the_filter_in_every_shape`.
fn own_command(command: &str, own: &str, name: Option<&str>) -> Option<String> {
    let flag = name
        .map(|n| format!(" --agent=\"{n}\""))
        .unwrap_or_default();
    if let Some(rest) = command.strip_prefix(&format!("tm{CALL}")) {
        let (tool, after) = rest.split_once('"')?;
        return after
            .starts_with(" -- ")
            .then(|| format!("{own}{CALL}{tool}\"{flag}{after}"));
    }
    let (head, tail) = command.rsplit_once(&format!("| tm{CALL}"))?;
    let (_, after) = tail.split_once('"')?;
    let ends = after.is_empty()
        || after.strip_prefix(" --chain ").is_some_and(|nonce| {
            !nonce.is_empty() && nonce.chars().all(|c| c.is_ascii_alphanumeric())
        });
    ends.then(|| format!("{head}| {own}{CALL}{tail}{flag}"))
}

#[cfg(test)]
mod tests {
    use super::super::hook_bash_decision::{bash_skip_reason, compress_tool_arg};
    use super::super::hook_chain_shape::dominant_step;
    use super::super::{egress_guard_bash, pm_guard_bash, pm_guard_secret_read};
    use super::*;
    use serde_json::json;
    use trusty_mpm::core::savings_opportunity::SkipReason;

    #[test]
    fn the_own_path_and_flag_land_on_the_filter_in_every_shape() {
        for (command, expected) in [
            (
                "{ git diff; printf X; } | tm compress --tool \"git diff\"",
                "{ git diff; printf X; } | /o/tm compress --tool \"git diff\"@",
            ),
            (
                "{ a; } | tm compress --tool \"a ; b | tail\" --chain ab12",
                "{ a; } | /o/tm compress --tool \"a ; b | tail\" --chain ab12@",
            ),
            (
                "tm compress --tool \"rg x\" -- rg '| tm compress --tool \"y\"'",
                "/o/tm compress --tool \"rg x\"@ -- rg '| tm compress --tool \"y\"'",
            ),
        ] {
            // An unknown caller still gets the own path, and no name.
            for (name, flag) in [(Some("qa"), " --agent=\"qa\""), (None, "")] {
                assert_eq!(
                    own_command(command, "/o/tm", name),
                    Some(expected.replace('@', flag))
                );
            }
        }
        // The user's own argument is no filter call.
        for command in [
            "/opt/bin/tm build-lease -- cargo test",
            "cargo test '| tm compress --tool \"y\"'",
        ] {
            assert_eq!(own_command(command, "/o/tm", Some("qa")), None, "{command}");
        }
    }

    /// Runs each shape in a shell with the own binary in a directory whose name
    /// holds what the shell reads specially. The code that recognises a rewrite
    /// by its text still does.
    #[cfg(unix)]
    #[test]
    fn a_special_character_in_the_own_path_cannot_change_the_command() {
        let root = tempfile::tempdir().expect("temp dir");
        let dir = root
            .path()
            .join("a b;$(touch pwned)`touch pwned`'\"| \\&*é");
        std::fs::create_dir(&dir).expect("mkdir");
        let exe = dir.join("tm");
        trusty_common::exec_stub::write_executable(&exe, "#!/bin/sh\necho \"ran $*\"\n")
            .expect("write the stub");
        let own = own_word(&exe).expect("a word");
        for (command, tool, ran) in [
            (
                "{ :; } | tm compress --tool \"git diff\"",
                "git diff",
                "ran compress --tool git diff --agent=qa\n",
            ),
            (
                "{ :; } | tm compress --tool \"=cd ; cargo test\" --chain ab12",
                "=cd ; cargo test",
                "ran compress --tool =cd ; cargo test --chain ab12 --agent=qa\n",
            ),
            (
                "tm compress --tool \"git diff\" -- git diff",
                "git diff",
                "ran compress --tool git diff --agent=qa -- git diff\n",
            ),
        ] {
            let owned = own_command(command, &own, Some("qa")).expect("a filter call");
            let out = std::process::Command::new("/bin/sh")
                .args(["-c", &owned])
                .current_dir(root.path())
                .output()
                .expect("run /bin/sh");
            assert_eq!(String::from_utf8_lossy(&out.stdout), ran, "{owned}");
            let input = json!({ "command": owned });
            assert_eq!(
                bash_skip_reason(Some(&input), None, true),
                SkipReason::Compressed
            );
            assert_eq!(
                compress_tool_arg(Some(&input), None, true).as_deref(),
                Some(tool)
            );
            if command.contains("--chain") {
                assert_eq!(dominant_step(&owned).as_deref(), Some("cargo test"));
            }
        }
        assert!(!root.path().join("pwned").exists(), "a path must never run");
        for other in ["/opt/bin/trusty-mpm", "/opt/bin/tm (deleted)", "tm"] {
            assert_eq!(own_word(Path::new(other)), None, "{other}");
        }
    }

    /// #11034: a guard that reads a rewritten command decides the same for the
    /// full path as for a bare `tm`.
    #[test]
    fn the_guards_treat_the_full_path_as_a_bare_tm() {
        let verdict = |command: &str| {
            (
                pm_guard_bash::unclassifiable_command(command),
                pm_guard_bash::evaluate_bash_command(command),
                egress_guard_bash::bash_egress_deny(command).is_some(),
                pm_guard_secret_read::evaluate_secret_file_read_command(command).is_some(),
            )
        };
        let mut denied = 0;
        for command in [
            "{ git diff; printf X; } | tm compress --tool \"git diff\"",
            "{ cat .env; printf X; } | tm compress --tool \"cat\"",
            "{ sed -i s/a/b/ f; } | tm compress --tool \"a ; b\" --chain ab12",
            "tm compress --tool \"git diff\" -- git diff",
            "tm compress --tool \"cat\" -- cat .env",
            "tm compress --tool \"cargo test\" -- cargo test",
        ] {
            let bare = verdict(command);
            for own in ["/opt/bin/tm", "'/opt/a b'/tm"] {
                let owned = own_command(command, own, None).expect("a filter call");
                assert_eq!(verdict(&owned), bare, "{owned}");
            }
            denied += usize::from(bare.1.is_some() || bare.3);
        }
        assert!(denied > 0, "the table must hold a command a guard denies");
    }

    #[test]
    fn a_response_without_a_filter_or_a_name_is_unchanged() {
        let lease = json!({"hookSpecificOutput": {"updatedInput": {
            "command": "tm build-lease -- cargo test"
        }}})
        .to_string();
        assert_eq!(with_agent(lease.clone(), Some(&json!({}))), lease);
        assert_eq!(with_agent("not json".into(), Some(&json!({}))), "not json");
        assert_eq!(with_agent(lease.clone(), None), lease);
    }
}
