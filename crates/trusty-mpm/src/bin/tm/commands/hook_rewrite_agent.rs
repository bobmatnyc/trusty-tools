//! The subagent name a compressing Bash rewrite hands to `tm compress` (#11034).
//!
//! Why: a `compress` savings row must name the subagent that made the call or
//! say it was the main session. Only the `PreToolUse` payload knows that;
//! `tm compress` runs later in the shell and cannot ask.
//! What: [`with_agent`] adds ` --agent="<name>"` to the `tm compress` call of a
//! rewrite response. `tm hook` and `tm hook --pm-guard` both print through it,
//! because the two must emit the same command (#8261). A name this module
//! cannot vouch for adds nothing, and the row then reads as unknown.
//! Test: `the_flag_lands_on_the_filter_in_every_shape`,
//! `a_response_without_a_filter_or_a_name_is_unchanged`, and end to end
//! `a_compress_row_names_its_subagent_or_the_main_session`.

use serde_json::Value;
use trusty_mpm::core::savings_compress::caller_agent;

/// The start of the filter call every compressing rewrite carries.
const FILTER: &str = "tm compress --tool \"";

/// `response` with the calling agent added to its `tm compress` call.
///
/// What: `response` unchanged when the agent is unknown, when it does not
/// parse, or when its command runs no `tm compress`.
/// Test: `a_response_without_a_filter_or_a_name_is_unchanged`.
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
    *slot = Value::String(tagged);
    value.to_string()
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
