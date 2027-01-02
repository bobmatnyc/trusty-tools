//! Ask the daemon to warm this session's index, once, at `serve` startup (#14194).
//!
//! Why: `serve` starts with every new or resumed session, with or without tm,
//! and it is the process that knows the session's pin.
//! What: [`spawn_session_warm`].
//! Test: `serve_warm_tests.rs`.

use std::time::Duration;

use tokio::task::JoinHandle;
use trusty_search::service::daemon_client::DaemonClient;
use trusty_search::service::rpc::warm::METHOD_WARM_START;

use super::serve_scope::PinChoice;

/// Bound on the one request; the daemon answers before it loads anything.
const SESSION_WARM_TIMEOUT: Duration = Duration::from_secs(5);

/// Send the pinned index id to `search.warm.start` on a detached task.
///
/// Why: the first MCP answer must not wait for it, whatever the daemon does.
/// What: `None`, and no request, for an unpinned session: a request without
/// ids would warm every index. The daemon holds the on/off switch and adds the
/// vector sibling. Any error is one debug line; there is no retry and no
/// daemon start. The handle is for tests; `serve` drops it.
/// Test: `a_pinned_session_asks_once_with_its_id`,
/// `an_unpinned_session_asks_nothing`,
/// `a_missing_slow_or_refusing_daemon_never_delays_the_session`.
pub(crate) fn spawn_session_warm(
    daemon: &DaemonClient,
    pin: Option<&PinChoice>,
) -> Option<JoinHandle<()>> {
    let params = serde_json::json!({ "index_ids": [pin?.index_id] });
    let daemon = daemon.clone();
    Some(tokio::spawn(async move {
        if let Err(e) = daemon
            .call_with_timeout(METHOD_WARM_START, params, SESSION_WARM_TIMEOUT)
            .await
        {
            tracing::debug!("session warm request not served: {e}");
        }
    }))
}
