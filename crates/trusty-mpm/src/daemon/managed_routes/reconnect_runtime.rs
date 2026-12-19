//! Which live session a spawn request may reconnect to, by runtime (#13775).
//!
//! Why: the reconnect checks match on the project only. A caller that asks for
//! `tcode-micro` relies on its sandbox and single tool, so a session on another
//! runtime is the wrong answer, not a reusable one.
//! Test: `tcode_session_tests.rs`, and this file's `tests` module.

use crate::runtime::RuntimeKind;
use crate::session_manager::SessionRecord;

/// Apply the reconnect lookup `find` to `records` for a request for `runtime`.
///
/// Why: see the module docs. All three reconnect checks call this.
/// What: for any runtime but `tcode-micro`, `find(records)` unchanged. For
/// `tcode-micro`, a live micro session; else `Err` naming the live session
/// `find` accepts on another runtime; else `None`.
/// Test: `a_micro_request_prefers_micro_and_refuses_any_other_runtime`,
/// `other_runtimes_still_reconnect_to_any_live_session`.
pub(super) fn reconnect_for_runtime(
    runtime: RuntimeKind,
    records: &[SessionRecord],
    find: impl Fn(&[SessionRecord]) -> Option<SessionRecord>,
) -> Result<Option<SessionRecord>, String> {
    if runtime != RuntimeKind::TcodeMicro {
        return Ok(find(records));
    }
    let live = |micro: bool| {
        records
            .iter()
            .filter(|r| (r.runtime == RuntimeKind::TcodeMicro) == micro)
            .find_map(|r| find(std::slice::from_ref(r)))
    };
    if let Some(session) = live(true) {
        return Ok(Some(session));
    }
    match live(false) {
        None => Ok(None),
        Some(other) => Err(format!(
            "'tcode-micro' was requested, but session {} ({}) is live on this project with \
             runtime '{}'; a micro request never reconnects to another runtime. Nothing was \
             started. Stop that session, or start a separate one with \
             `tm session new --runtime tcode-micro` (`force_new` over HTTP) (#13775)",
            other.tmux_name,
            other.id,
            other.runtime.as_str()
        )),
    }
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

    /// Record order never decides the answer to a micro request, and a session
    /// `find` rejects (a dead one) neither answers nor refuses it.
    #[test]
    fn a_micro_request_prefers_micro_and_refuses_any_other_runtime() {
        let claude = record("tm-claude", RuntimeKind::ClaudeCode);
        let micro = record("tm-micro", RuntimeKind::TcodeMicro);
        let dead = record("tm-dead", RuntimeKind::TcodeMicro);
        let first_live =
            |rs: &[SessionRecord]| rs.iter().find(|r| r.tmux_name != "tm-dead").cloned();
        let ask = |rs: &[SessionRecord]| {
            reconnect_for_runtime(RuntimeKind::TcodeMicro, rs, first_live)
                .map(|found| found.map(|r| r.tmux_name))
        };

        let name = Ok(Some("tm-micro".to_owned()));
        assert_eq!(ask(&[claude.clone(), micro.clone()]), name);
        assert_eq!(ask(&[micro, claude.clone()]), name);
        assert_eq!(ask(std::slice::from_ref(&dead)), Ok(None));
        let err = ask(&[dead, claude]).expect_err("another runtime is refused");
        assert!(
            err.contains("tm-claude") && err.contains("'claude-code'"),
            "{err}"
        );
    }
}
