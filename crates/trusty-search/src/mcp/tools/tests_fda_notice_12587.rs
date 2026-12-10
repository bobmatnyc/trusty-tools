//! The registration answer names Full Disk Access only for an external root (#12587).
//!
//! Why: trusty-search needs macOS Full Disk Access only for an index root on
//! an external or network volume. AC3 asks the daemon response to carry the
//! notice for such a root and the MCP tool result to pass it on.
//! What: drives the MCP `create_index` tool over a scratch socket served by the
//! real `search.index.create` router (the #11903 harness). The tool result
//! text is the daemon's answer verbatim, so one assertion covers both. No
//! `/Volumes` directory exists on a Linux test host, so the external case
//! marks its real root external through the `fda::test_seam` seam.
//! Test: this module.

use serde_json::json;

use super::tests_size_caps_11903::{create_ok, live_daemon, safe_root};
use crate::service::server::tests_components::IsolatedDataDir;
use crate::service::warm_boot::fda::test_seam::ForceExternal;
use crate::service::warm_boot::fda::FDA_NOTICE_KEY;

/// #12587 AC3: an external root's registration answer, as the MCP tool
/// returns it, carries the one-line Full Disk Access notice.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn mcp_create_index_carries_the_fda_notice_for_an_external_root() {
    let isolated = IsolatedDataDir::new();
    let root = safe_root("fda-external-12587");
    let _external = ForceExternal::root(&root);
    let daemon = live_daemon(&isolated, &root).await;

    let body = create_ok(
        &daemon.server,
        json!({ "id": "fda-external-12587", "root_path": root }),
    )
    .await;
    assert_eq!(body["created"], true, "{body}");
    let notice = body[FDA_NOTICE_KEY].as_str().unwrap_or_default();
    assert!(notice.contains("Full Disk Access"), "{body}");
    assert!(notice.contains("external or network volumes"), "{body}");

    // A re-registration of the same root answers the notice too.
    let again = create_ok(
        &daemon.server,
        json!({ "id": "fda-external-12587", "root_path": root }),
    )
    .await;
    assert_eq!(again["created"], false, "{again}");
    assert!(again.get(FDA_NOTICE_KEY).is_some(), "{again}");
    let _ = std::fs::remove_dir_all(&root);
}

/// #12587 AC3: a local root's registration answer carries no notice.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn mcp_create_index_carries_no_fda_notice_for_a_local_root() {
    let isolated = IsolatedDataDir::new();
    let root = safe_root("fda-local-12587");
    let daemon = live_daemon(&isolated, &root).await;

    let body = create_ok(
        &daemon.server,
        json!({ "id": "fda-local-12587", "root_path": root }),
    )
    .await;
    assert_eq!(body["created"], true, "{body}");
    assert!(body.get(FDA_NOTICE_KEY).is_none(), "{body}");
    let _ = std::fs::remove_dir_all(&root);
}
