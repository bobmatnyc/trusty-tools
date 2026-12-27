//! `trusty-search project map|park|unpark|pin|rebuild-map` (#9169 PR-B1).
//!
//! Why: the operator's view of `project-map.toml` — which index answers for
//! each project, and which duplicates are parked.
//! What: `map`, `park`, `unpark` and `pin` call the daemon's
//! `search.project.*` methods over the socket and print the JSON answer.
//! `rebuild-map` runs in this process against the data dir: it moves the
//! current map aside to `project-map.toml.corrupt-<unix>` and writes a fresh
//! migration. It is the one way past a map the daemon refuses to read.
//! Test: `project_map_state_tests.rs` covers the rules these call.

use anyhow::{Context as _, Result};
use clap::{Args, Subcommand};
use serde_json::{json, Value};
use trusty_search::service::daemon_client::DaemonClient;
use trusty_search::service::rpc::project_map::{
    METHOD_PROJECT_MAP, METHOD_PROJECT_PARK, METHOD_PROJECT_PIN, METHOD_PROJECT_UNPARK,
};

use super::daemon_rpc;

/// `trusty-search project <action>`.
#[derive(Args, Debug)]
pub struct ProjectCommand {
    #[command(subcommand)]
    pub action: ProjectAction,
}

/// The project-map actions.
#[derive(Subcommand, Debug)]
pub enum ProjectAction {
    /// Print the project map: each project's pinned index and every parked
    /// index.
    ///
    /// Examples:
    ///   trusty-search project map
    Map,

    /// Park an index: keep its corpus and registration, stop serving,
    /// watching and reindexing it. Only a worktree, an orphaned root or a
    /// same-root sibling parks; a main checkout is refused.
    ///
    /// Examples:
    ///   trusty-search project park apex-feat-x
    Park {
        /// The index id to park.
        index_id: String,
    },

    /// Unpark an index and queue its reindex.
    ///
    /// Examples:
    ///   trusty-search project unpark apex-feat-x
    Unpark {
        /// The index id to unpark.
        index_id: String,
    },

    /// Pin an index as the one its project resolves to.
    ///
    /// Examples:
    ///   trusty-search project pin apex-9a4a584b
    Pin {
        /// The index id to pin.
        index_id: String,
    },

    /// Operator only: move `project-map.toml` aside and rebuild it from the
    /// registry. Pins and parks in the old file are not carried over.
    ///
    /// Examples:
    ///   trusty-search project rebuild-map --yes
    RebuildMap {
        /// Confirm the rebuild; without it nothing changes.
        #[arg(long)]
        yes: bool,
    },
}

/// Run one `trusty-search project` action.
///
/// # Errors
///
/// When the daemon is unreachable or refuses the call, when an unpark queued no
/// reindex (#14185), or — for
/// `rebuild-map` — when the registry cannot be read or the map not moved.
pub async fn handle_project(cmd: ProjectCommand) -> Result<()> {
    let (method, params) = match cmd.action {
        ProjectAction::Map => (METHOD_PROJECT_MAP, Value::Null),
        ProjectAction::Park { index_id } => (METHOD_PROJECT_PARK, json!({ "index_id": index_id })),
        ProjectAction::Unpark { index_id } => {
            (METHOD_PROJECT_UNPARK, json!({ "index_id": index_id }))
        }
        ProjectAction::Pin { index_id } => (METHOD_PROJECT_PIN, json!({ "index_id": index_id })),
        ProjectAction::RebuildMap { yes } => return rebuild_map(yes).await,
    };
    call_on(&daemon_rpc::connect().await?, method, params).await
}

/// Make one project call on `client` and print its answer.
/// Test: `an_unpark_that_queued_no_reindex_fails_the_command_14185`.
async fn call_on(client: &DaemonClient, method: &str, params: Value) -> Result<()> {
    let body = daemon_rpc::call(client, method, params).await?;
    println!("{}", serde_json::to_string_pretty(&body)?);
    if method == METHOD_PROJECT_UNPARK {
        require_reindex_queued(&body)?;
    }
    Ok(())
}

/// Fail an unpark whose answer queued no reindex (#14185).
///
/// Why: the daemon answers `unparked: true` and reports the missing reindex in
/// the body, so the command exited 0 on an index nothing had refreshed.
/// What: `Err` unless `reindex_queued` is `true`, naming the daemon's reason
/// and whether the daemon will queue the reindex itself.
/// Test: `an_unpark_that_queued_no_reindex_fails_14185`.
fn require_reindex_queued(body: &Value) -> Result<()> {
    if body["reindex_queued"] == true {
        return Ok(());
    }
    let refusal = &body["reindex_error"];
    let next = if refusal["body"]["reindex_deferred"] == true {
        "the daemon queues it when the index has loaded"
    } else {
        "run `trusty-search reindex` in the project"
    };
    anyhow::bail!("the index was unparked but no reindex was queued ({refusal}); {next}")
}

/// `project rebuild-map`: quarantine the current map and migrate afresh.
async fn rebuild_map(yes: bool) -> Result<()> {
    anyhow::ensure!(
        yes,
        "rebuild-map moves project-map.toml aside and drops its pins and parks; \
         re-run with --yes to do it"
    );
    let registry = trusty_search::service::persistence::indexes_toml_path()?;
    let runtime = tokio::runtime::Handle::current();
    let (moved, map) = tokio::task::spawn_blocking(move || {
        trusty_search::service::project_map_state::rebuild_map(&registry, Some(runtime))
    })
    .await
    .context("rebuild-map task failed")??;
    if let Some(aside) = moved {
        println!("moved the old map to {}", aside.display());
    }
    println!(
        "rebuilt project map: {} pinned project(s), nothing parked",
        map.projects.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Why: #14185 — the check must sit on the unpark call itself; no other
    /// project call answers `reindex_queued`.
    /// Test: this test.
    #[tokio::test]
    #[serial_test::parallel]
    async fn an_unpark_that_queued_no_reindex_fails_the_command_14185() {
        let daemon = crate::commands::mock_socket::mock_daemon(|_, _| {
            Ok(json!({ "index_id": "idx", "unparked": true, "reindex_queued": false }))
        })
        .await;
        let params = json!({ "index_id": "idx" });
        let err = call_on(&daemon.client, METHOD_PROJECT_UNPARK, params.clone())
            .await
            .expect_err("nothing refreshes the index")
            .to_string();
        assert!(err.contains("no reindex was queued"), "{err}");
        call_on(&daemon.client, METHOD_PROJECT_PARK, params)
            .await
            .expect("a park queues no reindex");
    }

    /// Why: #14185 — `project unpark` exited 0 when nothing would refresh the
    /// index. An absent field is not a queued reindex either.
    /// Test: this test.
    #[test]
    fn an_unpark_that_queued_no_reindex_fails_14185() {
        require_reindex_queued(&json!({ "unparked": true, "reindex_queued": true }))
            .expect("a queued reindex is a success");
        for (body, want) in [
            (json!({ "unparked": true }), "trusty-search reindex"),
            (
                json!({ "unparked": true, "reindex_queued": false, "reindex_error":
                    { "status": 409, "body": { "error": "index_held" } } }),
                "index_held",
            ),
            (
                json!({ "unparked": true, "reindex_queued": false, "reindex_error":
                    { "status": 503, "body":
                        { "error": "index_loading", "reindex_deferred": true } } }),
                "the daemon queues it",
            ),
        ] {
            let err = require_reindex_queued(&body)
                .expect_err("no reindex")
                .to_string();
            assert!(err.contains(want), "{want}: {err}");
        }
    }
}
