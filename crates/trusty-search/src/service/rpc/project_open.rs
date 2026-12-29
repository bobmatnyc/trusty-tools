//! `search.project.open` over the socket (#14528).
//!
//! Why: a session start opens its project's index and must cause no reindex.
//! A new method, not an option, so a daemon that predates it answers `-32601`
//! and does nothing.
//! What: [`register`] mounts the method onto the free lane, like
//! `search.project.ensure`. The core is
//! [`crate::service::server::open_project_report`]; a refusal also rides as the
//! error's `data`, so a caller reads `data.error` (`project_not_indexed`,
//! `index_loading`, `index_restore_failed`, `index_not_loaded`).
//!
//! | Method | Lane |
//! |---|---|
//! | `search.project.open` | free |
//!
//! Test: `service/server/project_open_tests.rs`; lane pin in `lanes_tests.rs`.
//!
//! [`register`]: crate::service::rpc::project_open::register

use std::sync::Arc;

use trusty_common::uds::server::RpcRouter;

use super::error::rpc_error_from_http;
use crate::service::server::{open_project_report, OpenProjectRequest, SearchAppState};

/// Load the index at a project root; create, reindex and watch nothing.
pub const METHOD_PROJECT_OPEN: &str = "search.project.open";

/// Every method this family registers.
pub const METHODS: &[&str] = &[METHOD_PROJECT_OPEN];

/// Mount `search.project.open` onto `router`.
///
/// Test: `rpc_router_registers_every_documented_method` in `socket_tests.rs`.
pub fn register(router: RpcRouter, state: &Arc<SearchAppState>) -> RpcRouter {
    let held = Arc::clone(state);
    router.typed::<OpenProjectRequest, serde_json::Value, _, _>(METHOD_PROJECT_OPEN, move |p| {
        let state = Arc::clone(&held);
        async move {
            open_project_report(&state, p)
                .await
                .map_err(|(status, body)| rpc_error_from_http(status, &body).with_data(body))
        }
    })
}
