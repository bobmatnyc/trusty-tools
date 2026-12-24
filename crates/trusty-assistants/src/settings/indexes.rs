//! `ta settings search-indexes get`: the trusty-search indexes of an
//! instance's project (#14063).
//!
//! Why: the native app shows which indexes cover the project folder and
//! which one the instance's asks are pinned to.
//! What: [`view`] lists trusty-search's indexes (`search.indexes.list`), keeps
//! those rooted at or under the project directory plus the pinned one
//! ([`select`]), and reads each one's status for its state and chunk count
//! ([`row`]). The pin is the `--index` the ask's search server spawns with
//! (`ask::tools::search_scope::pin_from_servers`), over the instance's
//! `[mcp]` overrides as the ask applies them.
//! Test: `super::tests::indexes_tests`.

use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};
use trusty_common::search_rpc;

use super::SettingsError;
use crate::assistants::AssistantHome;

/// Longest one trusty-search call may take.
const RPC_TIMEOUT: Duration = Duration::from_secs(3);

/// `{instance, project_dir, indexes: [{index_id, root_path, state, pinned,
/// chunk_count}]}` for `home`.
///
/// What: no `project_dir` is an empty `indexes` list with a null
/// `project_dir`: there is no project to cover. One index whose status read
/// fails is listed with state `unavailable` and a null chunk count.
///
/// # Errors
///
/// [`SettingsError::Invalid`] for a declared directory that is gone or not
/// usable; [`SettingsError::Unavailable`] when trusty-search does not answer
/// the listing; [`SettingsError::Failed`] for an unreadable config or
/// `[mcp]` table, or a listing with no `indexes` array.
pub async fn view(home: &AssistantHome) -> Result<Value, SettingsError> {
    let instance = home.id().as_str();
    let Some(dir) = super::project::usable_dir(home)? else {
        return Ok(json!({ "instance": instance, "project_dir": null, "indexes": [] }));
    };
    let pin = pin_for(home, &dir)?;
    let socket = search_rpc::search_socket()
        .map_err(|e| SettingsError::Unavailable(format!("trusty-search: {e}")))?;
    let listed = search_rpc::call_at(
        &socket,
        search_rpc::METHOD_INDEXES_LIST,
        json!({ "details": true }),
        RPC_TIMEOUT,
    )
    .await
    .map_err(|e| SettingsError::Unavailable(format!("trusty-search did not list indexes: {e}")))?;
    let mut indexes = Vec::new();
    for (index_id, root_path) in select(&listed, &dir, pin.as_deref())? {
        let status = search_rpc::call_at(
            &socket,
            search_rpc::METHOD_INDEX_STATUS,
            json!({ "index_id": index_id }),
            RPC_TIMEOUT,
        )
        .await
        .map_err(|e| e.to_string());
        let pinned = pin.as_deref() == Some(index_id.as_str());
        indexes.push(row(&index_id, &root_path, pinned, status));
    }
    Ok(json!({
        "instance": instance,
        "project_dir": dir.to_string_lossy(),
        "indexes": indexes,
    }))
}

/// The index the instance's ask search server is pinned to, or `None`.
fn pin_for(home: &AssistantHome, dir: &Path) -> Result<Option<String>, SettingsError> {
    let read = crate::assistants::read_overrides(home);
    if read.error.is_some() {
        return Err(SettingsError::Failed(format!(
            "the `[mcp]` table in `{}` does not parse",
            read.path.display()
        )));
    }
    let global = crate::mcp::shared::shared_path()
        .map_err(|e| SettingsError::Failed(format!("no shared MCP server file resolves: {e}")))?;
    let scoped = crate::ask::mcp_scope::scoped_servers(&global, &read.overrides)
        .map_err(SettingsError::Failed)?;
    Ok(crate::ask::tools::search_scope::pin_from_servers(
        scoped.path(),
        dir,
    ))
}

/// The `(index_id, root_path)` pairs to show from a `search.indexes.list`
/// answer: each index rooted at or under `dir`, and the `pin` wherever it is
/// rooted. A pin the listing does not hold is kept with an empty root.
///
/// # Errors
///
/// [`SettingsError::Failed`] when `listed` has no `indexes` array.
/// Test: `super::tests::indexes_tests::only_indexes_in_the_project_and_the_pin_are_kept`,
/// `super::tests::indexes_tests::a_listing_without_indexes_is_a_failure`.
pub(crate) fn select(
    listed: &Value,
    dir: &Path,
    pin: Option<&str>,
) -> Result<Vec<(String, String)>, SettingsError> {
    let entries = listed
        .get("indexes")
        .and_then(Value::as_array)
        .ok_or_else(|| SettingsError::Failed("trusty-search listed no `indexes` array".into()))?;
    let mut kept: Vec<(String, String)> = entries
        .iter()
        .filter_map(|e| {
            let id = e.get("id").or_else(|| e.get("index_id"))?.as_str()?;
            let root = e
                .get("root_path")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let inside = !root.is_empty() && Path::new(root).starts_with(dir);
            (inside || pin == Some(id)).then(|| (id.to_owned(), root.to_owned()))
        })
        .collect();
    if let Some(pin) = pin
        && !kept.iter().any(|(id, _)| id == pin)
    {
        kept.push((pin.to_owned(), String::new()));
    }
    kept.sort();
    Ok(kept)
}

/// One `indexes` row from an index's `search.index.status` answer.
///
/// What: `state` is the status's `status` (or `index_status`) text, else
/// `unknown`; `chunk_count` its `chunk_count`, else null. A failed status
/// read is state `unavailable`.
/// Test: `super::tests::indexes_tests::a_row_reports_state_chunks_and_a_failed_status`.
pub(crate) fn row(
    index_id: &str,
    root_path: &str,
    pinned: bool,
    status: Result<Value, String>,
) -> Value {
    let (state, chunk_count) = match &status {
        Ok(s) => (
            s.get("status")
                .or_else(|| s.get("index_status"))
                .and_then(Value::as_str)
                .unwrap_or("unknown"),
            s.get("chunk_count").and_then(Value::as_u64),
        ),
        Err(_) => ("unavailable", None),
    };
    json!({
        "index_id": index_id,
        "root_path": root_path,
        "state": state,
        "pinned": pinned,
        "chunk_count": chunk_count,
    })
}
