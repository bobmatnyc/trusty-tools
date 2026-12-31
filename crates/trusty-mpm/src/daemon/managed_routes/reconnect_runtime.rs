//! Which live session a spawn request may reconnect to, by runtime (#13775).
//!
//! Why: a `tcode-micro` request is one-shot. It names a task the caller expects
//! to run, in micro mode, now; a live session of any runtime, micro included,
//! cannot answer it. The MCP `session_new` tool and the SM-STDIO launch always
//! send `force_new: false`, so the skip must come from the runtime itself.
//! A live micro session answers no other request either (#13832): its pane
//! runs one task, and a reconnect delivers none, so a request for any other
//! runtime, or for none, would get a session that drops its task.
//! Test: `tcode_session_tests.rs`, and this file's `tests` module.

use crate::runtime::RuntimeKind;
use crate::session_manager::SessionRecord;

/// Apply the reconnect lookup `find` to `records` for a request for `runtime`.
///
/// Why: see the module docs. All three reconnect checks call this.
/// What: `None` for `tcode-micro`, without calling `find`, as `force_new` does;
/// for any other runtime (a request with no runtime included), the first
/// non-micro record `find` accepts, else `None`: a live micro session is
/// skipped, never returned.
/// Test: `a_micro_request_never_reconnects`,
/// `another_runtime_skips_a_live_micro_session`,
/// `a_micro_request_starts_a_new_session_beside_any_live_session`,
/// `a_request_with_no_runtime_is_not_answered_by_a_live_micro_session`,
/// `other_runtimes_still_reconnect_to_any_live_session`.
pub(super) fn reconnect_for_runtime(
    runtime: RuntimeKind,
    records: &[SessionRecord],
    find: impl Fn(&[SessionRecord]) -> Option<SessionRecord>,
) -> Option<SessionRecord> {
    // #13775: a micro request always starts a new session, on every path.
    if runtime == RuntimeKind::TcodeMicro {
        return None;
    }
    // #13832: a micro session runs one task, so it answers no other request
    // either; that request reconnects to a live non-micro session or starts one.
    records
        .iter()
        .filter(|r| r.runtime != RuntimeKind::TcodeMicro)
        .find_map(|r| find(std::slice::from_ref(r)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(name: &str, runtime: RuntimeKind) -> SessionRecord {
        let mut record = crate::session_manager::tests::make_active_test_record(
            name,
            "task",
            "/tmp/reconnect-runtime",
        );
        record.runtime = runtime;
        record
    }

    /// A micro request gets no session whichever runtimes are live; every other
    /// runtime gets what `find` returns.
    #[test]
    fn a_micro_request_never_reconnects() {
        let live = [
            record("tm-claude", RuntimeKind::ClaudeCode),
            record("tm-micro", RuntimeKind::TcodeMicro),
        ];
        let first = |rs: &[SessionRecord]| rs.first().cloned();

        assert!(reconnect_for_runtime(RuntimeKind::TcodeMicro, &live, first).is_none());
        for runtime in [RuntimeKind::ClaudeCode, RuntimeKind::Tcode] {
            let got = reconnect_for_runtime(runtime, &live, first).map(|r| r.tmux_name);
            assert_eq!(got.as_deref(), Some("tm-claude"), "{runtime:?}");
        }
    }

    /// A request for any other runtime never gets a live micro session, in
    /// either record order: it gets the live non-micro one, else `None`
    /// (#13832).
    #[test]
    fn another_runtime_skips_a_live_micro_session() {
        let claude = record("tm-claude", RuntimeKind::ClaudeCode);
        let micro = record("tm-micro", RuntimeKind::TcodeMicro);
        let first = |rs: &[SessionRecord]| rs.first().cloned();
        for runtime in [RuntimeKind::ClaudeCode, RuntimeKind::Tcode] {
            let ask = |rs: &[SessionRecord]| {
                reconnect_for_runtime(runtime, rs, first).map(|r| r.tmux_name)
            };
            let name = Some("tm-claude".to_owned());
            assert_eq!(ask(&[micro.clone(), claude.clone()]), name, "{runtime:?}");
            assert_eq!(ask(&[claude.clone(), micro.clone()]), name, "{runtime:?}");
            assert_eq!(ask(std::slice::from_ref(&micro)), None, "{runtime:?}");
        }
    }
}
