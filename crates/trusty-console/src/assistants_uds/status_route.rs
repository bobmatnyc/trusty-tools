//! `GET /api/console/assistants/{id}/status` — what one assistant's running
//! daemon supports (#14811).
//!
//! Why: each assistant has its own daemon, so whether it refuses a spoken
//! yes is a fact of that daemon's build. A client must read it from the
//! daemon, through every hop, and read "no" from any hop that is old.
//! What: [`status_handler`] sends the daemon's status request
//! (`{"protocol":6,"op":"status"}`, trusty-assistants
//! `ask/daemon/status.rs`) on the instance socket, with the same hardened
//! connect as an ask and a peer-uid check, and answers
//! `{"instance","running":true,"features":[…]}` with the daemon's list
//! verbatim. No daemon, an older daemon, a refused peer, a timeout or an
//! unreadable reply is `{"instance","running":false,"features":[]}`. The
//! console never adds a feature of its own.
//! Test: `status_passes_the_daemons_features_verbatim`,
//! `status_of_an_older_daemon_has_no_features`,
//! `status_with_no_daemon_is_not_running_and_has_no_features`,
//! `status_for_an_unknown_id_is_404` (`tests/assistants_routes.rs`).

use std::time::Duration;

use axum::Json;
use axum::extract::{Path as AxumPath, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tracing::warn;

use super::ask::MAX_REPLY_BYTES;
use super::routes::{blocking, error, instances_or_500, unknown_instance};
use super::{InstanceId, RELAY_ONLY_ID, socket_path_in};
use crate::server::AppState;

/// The status request's version (`ask/daemon/status.rs`
/// `STATUS_PROTOCOL_VERSION`).
/// Test: `tests::the_mirrored_constants_match_the_source`.
pub const STATUS_PROTOCOL_VERSION: u32 = 6;

/// The feature a daemon names when it refuses a spoken yes
/// (`ask/daemon/status.rs` `SPOKEN_TURN_FEATURE`). The route never reads or
/// adds it; it is mirrored so the contract test pins the string.
/// Test: `tests::the_mirrored_constants_match_the_source`.
pub const SPOKEN_TURN_FEATURE: &str = "spoken_turn_v1";

/// Bound on the status exchange after the connect, as `ta status` waits.
pub const STATUS_TIMEOUT: Duration = Duration::from_secs(5);

/// `GET /api/console/assistants/{id}/status`, behind the owner guard.
///
/// What: `400` for an invalid id and `404` with `available` for one `ta
/// list` does not name, both before any dial; `500` when the root or data
/// directory cannot be resolved. Otherwise `200` with the R2 shape of the
/// module doc. The relay-only `architect` is never dialled and is not running.
/// Test: `status_passes_the_daemons_features_verbatim` (`tests/assistants_routes.rs`).
pub async fn status_handler(
    State(state): State<AppState>,
    AxumPath(raw_id): AxumPath<String>,
) -> Response {
    let id = match InstanceId::parse(&raw_id) {
        Ok(id) => id,
        Err(reason) => return error(StatusCode::BAD_REQUEST, reason),
    };
    let root = match state.assistants_root() {
        Ok(root) => root,
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    let work_id = id.clone();
    let listed = blocking(move || {
        let available = instances_or_500(&root)?;
        if available.contains(&work_id) {
            Ok(())
        } else {
            Err(unknown_instance(&work_id, &available))
        }
    })
    .await;
    if let Err(resp) = listed {
        return resp;
    }
    // #14124: `architect` is never dialled.
    if id.as_str() == RELAY_ONLY_ID {
        return reply(&id, None);
    }
    let data_dir = match state.assistants_data_dir() {
        Ok(dir) => dir,
        Err(e) => {
            warn!(error = %e, "assistants: cannot resolve the trusty-agents data directory");
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "cannot resolve the trusty-agents data directory",
            );
        }
    };
    let socket = socket_path_in(&data_dir, &id);
    let connect_timeout = state.assistants_ask_limits.connect_timeout;
    let features = match daemon_status(&socket, connect_timeout).await {
        Ok(status) => features_of(&status),
        Err(reason) => {
            tracing::info!(
                instance = id.as_str(),
                reason,
                "assistants: no daemon status"
            );
            None
        }
    };
    reply(&id, features)
}

/// The `200` body: running with `features`, or not running with none.
fn reply(id: &InstanceId, features: Option<Vec<Value>>) -> Response {
    let running = features.is_some();
    let features = features.unwrap_or_default();
    Json(json!({ "instance": id, "running": running, "features": features })).into_response()
}

/// The daemon's status reply line on `socket`, parsed; `Err` names why
/// there is none (a reason for the log, never a path).
async fn daemon_status(
    socket: &std::path::Path,
    connect_timeout: Duration,
) -> Result<Value, &'static str> {
    let stream = match tokio::time::timeout(connect_timeout, super::ask::connect(socket)).await {
        Ok(Ok(stream)) => stream,
        Ok(Err(_)) => return Err("not running or unreachable"),
        Err(_) => return Err("connect timeout"),
    };
    if trusty_common::uds::ensure_peer_is_self(&stream).is_err() {
        return Err("peer is not this user");
    }
    let exchange = async move {
        let (read, mut write) = stream.into_split();
        let request = format!("{{\"protocol\":{STATUS_PROTOCOL_VERSION},\"op\":\"status\"}}\n");
        write.write_all(request.as_bytes()).await.ok()?;
        let cap = u64::try_from(MAX_REPLY_BYTES).unwrap_or(u64::MAX);
        let mut line = Vec::new();
        let n = BufReader::new(read)
            .take(cap)
            .read_until(b'\n', &mut line)
            .await
            .ok()?;
        // The daemon reads EOF as a hang-up only after its reply is read.
        drop(write);
        (n > 0 && line.last() == Some(&b'\n')).then_some(line)
    };
    let line = tokio::time::timeout(STATUS_TIMEOUT, exchange)
        .await
        .map_err(|_| "status timeout")?
        .ok_or("no reply line")?;
    serde_json::from_slice(&line).map_err(|_| "unreadable reply")
}

/// The daemon's `features`, verbatim, when `status` is a status reply.
///
/// What: a status reply is an object with a numeric `pid` and no `outcome`
/// (an ask reply, such as an older daemon's `protocol_mismatch`, carries
/// one). Its `features` pass through unchanged when they are an array of
/// strings; an absent key (a daemon from before #14811) is an empty list.
/// Anything else is `None`: not running, no features.
/// Test: `status_passes_the_daemons_features_verbatim`,
/// `status_of_an_older_daemon_has_no_features` (`tests/assistants_routes.rs`).
fn features_of(status: &Value) -> Option<Vec<Value>> {
    let object = status.as_object()?;
    if object.contains_key("outcome") || !object.get("pid").is_some_and(Value::is_u64) {
        return None;
    }
    match object.get("features") {
        None => Some(Vec::new()),
        Some(Value::Array(items)) if items.iter().all(Value::is_string) => Some(items.clone()),
        Some(_) => None,
    }
}
