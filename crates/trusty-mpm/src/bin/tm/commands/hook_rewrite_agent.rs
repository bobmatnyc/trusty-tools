//! The subagent name a compressing Bash rewrite hands to `tm compress` (#11034).
//!
//! Why: a `compress` savings row must name the subagent that made the call or
//! say it was the main session. Only the `PreToolUse` payload knows that;
//! `tm compress` runs later in the shell and cannot ask.
//! What: [`with_agent`] adds ` --agent="<name>"` to the `tm compress` call of a
//! rewrite response. `tm hook` and `tm hook --pm-guard` both print through it,
//! because the two must emit the same command (#8261). A name this module
//! cannot vouch for adds nothing, and the row then reads as unknown. The same
//! holds when the `tm` on `PATH` is not this binary: an older one would refuse
//! the flag and cost the user's command its output ([`path_tm_is`]).
//! Test: `the_flag_lands_on_the_filter_in_every_shape`,
//! `a_response_without_a_filter_or_a_name_is_unchanged`, and end to end
//! `a_compress_row_names_its_subagent_or_the_main_session`,
//! `an_older_tm_on_path_never_costs_the_command_its_output`.

use std::ffi::OsStr;
use std::path::Path;

use serde_json::Value;
use trusty_mpm::core::savings_compress::caller_agent;

use super::hook_rewrite_isolated::is_executable_file;

/// The start of the filter call every compressing rewrite carries.
const FILTER: &str = "tm compress --tool \"";

/// `response` with the calling agent added to its `tm compress` call.
///
/// What: `response` unchanged when the agent is unknown, when it does not
/// parse, when its command runs no `tm compress`, or when the `tm` that command
/// finds on `PATH` is not this binary.
/// Test: `a_response_without_a_filter_or_a_name_is_unchanged`,
/// `an_older_tm_on_path_never_costs_the_command_its_output`.
pub(crate) fn with_agent(response: String, payload: Option<&Value>) -> String {
    // A process trusty-mpm spawned as a sub-agent has no `agent_id` either.
    let nested = std::env::var_os(super::misc::SUB_AGENT_ENV).is_some();
    let Some(name) = payload.and_then(|p| caller_agent(p, !nested)) else {
        return response;
    };
    let Ok(mut value) = serde_json::from_str::<Value>(&response) else {
        return response;
    };
    let slot = &mut value["hookSpecificOutput"]["updatedInput"]["command"];
    let Some(tagged) = slot.as_str().and_then(|c| tag_command(c, &name)) else {
        return response;
    };
    // #11034: last, so only a call that would carry the flag reads the disk.
    let known = std::env::current_exe()
        .is_ok_and(|own| std::env::var_os("PATH").is_some_and(|path| path_tm_is(&own, &path)));
    if !known {
        return response;
    }
    *slot = Value::String(tagged);
    value.to_string()
}

/// Whether the shell's `tm`, looked up on `path`, is the binary `own`.
///
/// Why: the rewrite calls a bare `tm`, which can be older than the hook and
/// refuse `--agent`. Asking it for its version would start a process per call.
/// What: true when the first executable `tm` on `path` and `own` are one file
/// with symlinks resolved. A relative entry before it is false, since the
/// shell reads that from its own directory. A few file lookups, no process.
/// Residual: a shell whose `PATH` differs from the hook's is not seen.
/// Test: `only_this_binary_first_on_path_gets_the_flag`.
fn path_tm_is(own: &Path, path: &OsStr) -> bool {
    for dir in std::env::split_paths(path) {
        if !dir.is_absolute() {
            return false;
        }
        let found = dir.join("tm");
        if is_executable_file(&found) {
            // #13887: a disk read, off the text clock.
            return super::pm_guard_text_clock::outside(
                || matches!((found.canonicalize(), own.canonicalize()), (Ok(a), Ok(b)) if a == b),
            );
        }
    }
    false
}

/// `command` with the flag on its filter call, or `None` when it has none.
///
/// What: the isolated shape starts with the filter, and the flag goes before its
/// ` -- `. The pipe shapes end with the filter, optionally with ` --chain <n>`,
/// and the flag goes last. Any other place the text occurs is an argument of the
/// user's own command and stays as it is.
/// `name` is [`caller_agent`]'s, so it needs no escaping inside double quotes.
/// Test: `the_flag_lands_on_the_filter_in_every_shape`.
fn tag_command(command: &str, name: &str) -> Option<String> {
    let flag = format!(" --agent=\"{name}\"");
    if let Some(rest) = command.strip_prefix(FILTER) {
        let at = FILTER.len() + rest.find('"')? + 1;
        return command[at..]
            .starts_with(" -- ")
            .then(|| format!("{}{flag}{}", &command[..at], &command[at..]));
    }
    let (_, tail) = command.rsplit_once(&format!("| {FILTER}"))?;
    let (_, after) = tail.split_once('"')?;
    let ends = after.is_empty()
        || after.strip_prefix(" --chain ").is_some_and(|nonce| {
            !nonce.is_empty() && nonce.chars().all(|c| c.is_ascii_alphanumeric())
        });
    ends.then(|| format!("{command}{flag}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_flag_lands_on_the_filter_in_every_shape() {
        for (command, expected) in [
            (
                "{ git diff; printf X; } | tm compress --tool \"git diff\"",
                "{ git diff; printf X; } | tm compress --tool \"git diff\" --agent=\"qa\"",
            ),
            (
                "{ a; } | tm compress --tool \"a ; b | tail\" --chain ab12",
                "{ a; } | tm compress --tool \"a ; b | tail\" --chain ab12 --agent=\"qa\"",
            ),
            (
                "tm compress --tool \"rg x\" -- rg '| tm compress --tool \"y\"'",
                "tm compress --tool \"rg x\" --agent=\"qa\" -- rg '| tm compress --tool \"y\"'",
            ),
        ] {
            assert_eq!(tag_command(command, "qa").as_deref(), Some(expected));
        }
        // The user's own argument is no filter call.
        for command in [
            "/opt/bin/tm build-lease -- cargo test",
            "cargo test '| tm compress --tool \"y\"'",
        ] {
            assert_eq!(tag_command(command, "qa"), None, "{command}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn only_this_binary_first_on_path_gets_the_flag() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().expect("temp dir");
        let dir = |name: &str| root.path().join(name);
        for name in ["own", "linked", "other", "plain"] {
            std::fs::create_dir(dir(name)).expect("mkdir");
        }
        let own = dir("own").join("tm");
        for (name, mode) in [("own", 0o755), ("other", 0o755), ("plain", 0o644)] {
            let file = dir(name).join("tm");
            std::fs::write(&file, name).expect("write");
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).expect("chmod");
        }
        std::os::unix::fs::symlink(&own, dir("linked").join("tm")).expect("symlink");
        for (entries, expected) in [
            (vec![dir("own")], true),
            (vec![dir("linked"), dir("other")], true),
            // Not executable, so the shell passes over it.
            (vec![dir("plain"), dir("own")], true),
            (vec![dir("other"), dir("own")], false),
            (vec![Path::new("bin").to_path_buf(), dir("own")], false),
            (vec![dir("missing")], false),
        ] {
            let path = std::env::join_paths(&entries).expect("PATH");
            assert_eq!(path_tm_is(&own, &path), expected, "{entries:?}");
        }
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
