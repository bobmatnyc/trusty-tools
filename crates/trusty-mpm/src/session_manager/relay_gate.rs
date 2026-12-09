//! The task-id gate on relays into a session (#12897).
//!
//! Why: a relay into a PM session must name the Intent Ledger task it serves.
//! The gate sits on the observed send itself, the one funnel both relay
//! entries (HTTP `send_core`, MCP `session_send`) go through, and its
//! [`SendOrigin`] argument is mandatory, so a new relay entry cannot skip it.
//! Framework callers (`inject`, `send_input`, the idle nudge, inbound
//! Slack/Telegram) use other functions and are never checked.
//! What: [`SendOrigin`] says who sent the text; [`relay_verdict`] turns origin,
//! runtime and text into [`RelayVerdict`]. Exemption is by origin and runtime,
//! never by reading the message for an owner marker.
//! Test: `relay_verdict_checks_only_claude_code_relays` below;
//! `relay_refuse_mode_types_nothing`, `relay_warn_mode_delivers_with_a_warning`
//! in `send_input_gate_tests.rs`.

use crate::core::task_ref::{TaskRefMode, relay_has_task};
use crate::runtime::RuntimeKind;

/// Who is sending text into a session through the observed send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendOrigin {
    /// Another session or an agent relaying a message; checked under the
    /// configured `[pm] task_ref_mode`.
    Relay(TaskRefMode),
    /// The owner's own send (Telegram `/msend`, the TUI focused send, the
    /// connector and proxy clients); never checked.
    Owner,
}

/// What the gate does with one send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayVerdict {
    /// Send as before.
    Pass,
    /// Send, and attach [`crate::core::task_ref::RELAY_WARNING`].
    Warn,
    /// Type nothing; answer `task_id_missing`.
    Refuse,
}

/// The gate's verdict for one send.
///
/// What: an owner send, a send into a runtime other than Claude Code (no PM
/// session runs there), or relay text carrying a ledger `Task: <id>` token
/// passes; any other relay warns or refuses per its mode.
/// Test: `relay_verdict_checks_only_claude_code_relays`.
pub fn relay_verdict(origin: SendOrigin, runtime: RuntimeKind, text: &str) -> RelayVerdict {
    let SendOrigin::Relay(mode) = origin else {
        return RelayVerdict::Pass;
    };
    if runtime != RuntimeKind::ClaudeCode || relay_has_task(text) {
        return RelayVerdict::Pass;
    }
    match mode {
        TaskRefMode::Warn => RelayVerdict::Warn,
        TaskRefMode::Refuse => RelayVerdict::Refuse,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // #12897: origin, runtime and the ledger grammar decide; nothing else.
    #[test]
    fn relay_verdict_checks_only_claude_code_relays() {
        let cc = RuntimeKind::ClaudeCode;
        let refuse = SendOrigin::Relay(TaskRefMode::Refuse);
        let warn = SendOrigin::Relay(TaskRefMode::Warn);
        assert_eq!(relay_verdict(refuse, cc, "rebase"), RelayVerdict::Refuse);
        assert_eq!(relay_verdict(warn, cc, "rebase"), RelayVerdict::Warn);
        assert_eq!(
            relay_verdict(SendOrigin::Owner, cc, "rebase"),
            RelayVerdict::Pass
        );
        assert_eq!(
            relay_verdict(refuse, RuntimeKind::Tcode, "rebase"),
            RelayVerdict::Pass
        );
        for ok in ["Task: zz-T0x@0101 rebase", "rebase. Task: zz-T0x"] {
            assert_eq!(relay_verdict(refuse, cc, ok), RelayVerdict::Pass, "{ok}");
        }
        for bad in ["Task: ti-G01 rebase", "Task: #12897 rebase"] {
            assert_eq!(
                relay_verdict(refuse, cc, bad),
                RelayVerdict::Refuse,
                "{bad}"
            );
        }
    }
}
