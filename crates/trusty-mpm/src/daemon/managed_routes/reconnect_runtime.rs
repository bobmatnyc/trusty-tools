//! Which live session a spawn request may reconnect to, by runtime (#13775).
//!
//! Why: a `tcode-micro` request is one-shot. It names a task the caller expects
//! to run, in micro mode, now; a live session of any runtime, micro included,
//! cannot answer it. The MCP `session_new` tool and the SM-STDIO launch always
//! send `force_new: false`, so the skip must come from the runtime itself.
//! Test: `tcode_session_tests.rs`, and this file's `tests` module.

use crate::runtime::RuntimeKind;
use crate::session_manager::SessionRecord;

/// Apply the reconnect lookup `find` to `records` for a request for `runtime`.
///
/// Why: see the module docs. All three reconnect checks call this.
/// What: `None` for `tcode-micro`, without calling `find`, as `force_new` does;
/// for any other runtime, `find(records)` unchanged.
/// Test: `a_micro_request_never_reconnects`,
/// `a_micro_request_starts_a_new_session_beside_any_live_session`,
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
    find(records)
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
}
