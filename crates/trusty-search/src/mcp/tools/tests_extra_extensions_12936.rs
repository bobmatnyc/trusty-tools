//! The MCP `create_index` tool carries `extra_extensions` (#12936).
//!
//! Why: the tool's schema did not list the field and its arm built the create
//! body without it, so an MCP create with `["sql"]` answered success and the
//! index still refused `.sql` files.
//! What: drives the MCP dispatcher over a scratch socket served by the real
//! `search.index.create` router (the #11903 harness), then checks the stored
//! list and the admission of a real `.sql` file under the root; also checks
//! the schema lists the field.
//! Test: this module.

use serde_json::json;

use super::tests_size_caps_11903::{create_ok, live_daemon, safe_root};
use super::tool_descriptors;
use crate::core::registry::IndexId;
use crate::service::index_admission::{admits, Admission};
use crate::service::server::tests_components::IsolatedDataDir;

/// An MCP create with `extra_extensions: ["sql"]` stores the list, and the
/// index then admits a `.sql` file under its root.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn mcp_create_index_with_extra_extensions_admits_sql() {
    let isolated = IsolatedDataDir::new();
    let root = safe_root("extra-ext-12936");
    let sql = root.join("db").join("functions.sql");
    std::fs::create_dir_all(sql.parent().expect("parent")).expect("mkdir");
    std::fs::write(&sql, "CREATE FUNCTION f() RETURNS int AS $$ SELECT 1 $$;\n")
        .expect("write sql");
    let daemon = live_daemon(&isolated, &root).await;

    let body = create_ok(
        &daemon.server,
        json!({ "id": "extra-ext-12936", "root_path": root, "extra_extensions": ["sql"] }),
    )
    .await;
    assert_eq!(body["created"], true, "{body}");
    let handle = daemon
        .state
        .registry
        .get(&IndexId::new("extra-ext-12936"))
        .expect("registered");
    assert_eq!(handle.extra_extensions, vec!["sql".to_string()]);
    assert_eq!(admits(&handle, &sql), Admission::Included);
    let _ = std::fs::remove_dir_all(&root);
}

/// The `create_index` schema lists `extra_extensions` as a string array.
/// Test: this function IS the test.
#[test]
#[serial_test::parallel]
fn create_index_schema_lists_extra_extensions() {
    let tools = tool_descriptors();
    let create = tools
        .as_array()
        .expect("tool list")
        .iter()
        .find(|t| t["name"] == "create_index")
        .expect("create_index");
    let field = &create["inputSchema"]["properties"]["extra_extensions"];
    assert_eq!(field["type"], "array", "{create}");
    assert_eq!(field["items"]["type"], "string", "{create}");
}
