//! MCP tool dispatcher: JSON-RPC 2.0 over the daemon's Unix socket.
//!
//! Why: Claude Code speaks MCP/JSON-RPC; the trusty-search daemon speaks
//! JSON-RPC on its socket (#9168, ADR-0032). This module is a pure
//! translator. It owns no state beyond a `DaemonClient`, so the same
//! dispatcher can be driven from `stdio` (one process per session) or `sse`
//! (long-lived axum task).
//!
//! What: [`McpServer::dispatch`] takes a [`Request`] and returns a
//! [`Response`]. Tool calls map 1:1 to `search.*` socket methods. Tool arms are
//! split across focused submodules:
//! - [`search`]      — `search`, `search_lexical`, `search_semantic`, `search_kg`,
//!   `search_all`, `search_similar`
//! - [`index`]       — `index_file`, `remove_file`, `list_indexes`,
//!   `create_index`, `delete_index`, `reindex`, `index_status`, `list_chunks`
//! - [`misc`]        — `search_health`, `chat`, `get_call_chain`, `grep`,
//!   `console_metrics`
//! - [`health`]      — the `search_health` report (#5264): which daemon
//!   answered, and whether it can serve this project
//! - [`compact`]     — the `compact` field mode (#7676): drop the hit fields a
//!   caller did not ask for, so an envelope that was 48-72% metadata is not
//!   charged to the caller's context
//! - [`byte_cap`]    — the serialized-response byte ceiling (#7493): fold an
//!   oversized result body to whole hits that fit, and say what was withheld
//! - [`document_read`] — `document_read` (#13630): one document read in the
//!   pinned index, served by a `trusty-summarizer open` child process
//! - [`descriptors`] — static `tool_descriptors()` for `tools/list`
//! - [`not_ready`]   — the `INDEX_NOT_READY` contract (issue #4715): a daemon
//!   404 on the index this session ADVERTISED means "not built yet", which is
//!   retryable, not "no such index", which is permanent
//! - [`index_directory`] — the no-index answer (issue #6317): a read tool with
//!   no explicit id, no session pin, and no fan-out returns the indexes that
//!   exist plus a retry hint, as a SUCCESS; mutating tools still error
//! - [`unavailable`] — the `INDEX_UNAVAILABLE` contract (issue #5350): a daemon
//!   503 carries a structured availability verdict, which must reach the caller
//!   as data rather than as a flattened prose string
//! - [`transport`]   — the socket call and its refusal mapping (#9168)
//! - [`project`]     — the optional `project` argument, resolved by the daemon
//!   through `search.project.resolve` (#9168)
//! - [`types`]       — `DispatchError`, `require_str`, response-wrapping helpers
//!
//! Test: `cargo test -p trusty-search` covers JSON-RPC parsing, error
//! shapes (-32600 invalid request, -32601 method not found, -32602 invalid
//! params), and dispatch routing without hitting a real daemon.

use serde_json::Value;

use crate::service::daemon_client::DaemonClient;

// JSON-RPC 2.0 primitives from the shared `trusty-common` crate.
// Re-exported here to keep `pub use` consumers (and `crate::mcp::tools::error_codes`
// etc.) working.
pub use trusty_mcp::{error_codes, initialize_response, JsonRpcError, Request, Response};

pub(crate) mod byte_cap;
pub(crate) mod compact;
pub(crate) mod descriptors;
// #13630: one document read, scoped to the pinned index, served by trusty-summarizer.
pub(crate) mod document_read;
pub(crate) mod health;
// #9059: the pure verdict helpers split out of `health` for the SLOC cap.
mod health_verdicts;
pub(crate) mod index;
pub(crate) mod index_directory;
// #11625: lane readiness + body, shared with the CLI lane verbs.
pub mod lane;
pub(crate) mod lexical_args;
pub(crate) mod misc;
pub(crate) mod not_ready;
// #9168: `project` → index id through the daemon's resolver.
pub(crate) mod project;
pub(crate) mod search;
pub(crate) mod typeahead;
// #9168: the socket transport that replaced the HTTP verb helpers.
pub(crate) mod transport;
pub(crate) mod types;
pub(crate) mod unavailable;

pub use descriptors::{tool_descriptors, tool_descriptors_pinned};
pub use health::{
    HEALTH_DAEMON_ERROR, HEALTH_DAEMON_UNREACHABLE, HEALTH_INDEX_EMPTY,
    HEALTH_INDEX_NOT_REGISTERED, HEALTH_INDEX_UNKNOWN, HEALTH_OK,
};
pub use not_ready::{INDEX_NOT_READY, INDEX_NOT_READY_CODE};
pub use project::{PROJECT_UNRESOLVED, PROJECT_UNRESOLVED_CODE};
pub use unavailable::{INDEX_UNAVAILABLE, INDEX_UNAVAILABLE_CODE};

use not_ready::wrap_index_not_ready_error;
use types::{
    wrap_stage_not_ready_error, wrap_structured_error, wrap_text_content, wrap_tool_error,
    wrap_tool_result, DispatchError,
};
use unavailable::wrap_index_unavailable_error;

/// Application-level JSON-RPC error code surfaced when a per-lane MCP tool
/// (`search_semantic`, `search_kg`) is invoked but its prerequisite stage
/// is not yet `Ready` on the target index (issue #138).
///
/// Why: Falls inside the JSON-RPC 2.0 "server reserved" range (`-32099` ..
/// `-32000`) so it never collides with transport-level codes (parse error,
/// invalid request, method not found, invalid params, internal error). The
/// LLM and any orchestrator can branch on this code to retry against
/// `search_lexical` instead of asking the user.
/// What: a free integer constant; emitted on bare-method invocations. The
/// `tools/call` form surfaces the same condition via `_meta.error_code =
/// "STAGE_NOT_READY"` per MCP's in-band error convention.
/// Test: covered by `search_semantic_tool_returns_stage_not_ready_when_*`
/// and `search_kg_tool_returns_stage_not_ready_when_*` in `tests_lane.rs`.
pub const STAGE_NOT_READY_CODE: i32 = -32010;

/// Tool dispatcher backed by a client on the daemon's Unix socket.
///
/// Why: decouples the MCP wire protocol from the daemon's own JSON-RPC
/// surface so the same dispatcher can be used from both `stdio` and `sse`
/// transports. #9168: the client is a [`DaemonClient`], which never falls back
/// to TCP, so no tool call can reach the daemon over HTTP.
/// What: holds the socket client and the optional session pin; `dispatch`
/// translates JSON-RPC requests into socket calls and wraps the response.
/// Test: every dispatch test builds one on a mock socket daemon
/// (`test_daemon.rs`); `the_mcp_bridge_builds_no_http_url` sweeps the source.
#[derive(Clone)]
pub struct McpServer {
    /// The daemon socket every tool call goes through (#9168).
    pub(crate) daemon: DaemonClient,
    /// Index id this MCP session is pinned to, if any (issue #1373).
    ///
    /// `Some(id)` when `trusty-search serve --index <id>` (or `--project`) was
    /// passed: tool handlers default an omitted `index_id` to it and fan-out
    /// tools scope to it instead of sweeping every registered index. `None`
    /// preserves the legacy behaviour (callers must supply `index_id`; fan-out
    /// sweeps all). See [`McpServer::resolve_index_id`].
    pub(crate) pinned_index: Option<String>,
    /// #13630: the `trusty-summarizer` binary `document_read` runs; `None`
    /// is `$TRUSTY_SUMMARIZER_BIN`, else `PATH`.
    pub(crate) summarizer_bin: Option<std::path::PathBuf>,
}

impl McpServer {
    /// Construct a dispatcher that reaches the daemon through `daemon`.
    ///
    /// #9168: replaces the client's per-call budget with the query budget
    /// `TRUSTY_QUERY_TIMEOUT_SECS` implies ([`transport::query_call_budget`]);
    /// writes and chat override it per call with no limit.
    pub fn new(daemon: DaemonClient) -> Self {
        let raw = std::env::var(crate::service::query_timeout::QUERY_TIMEOUT_ENV).ok();
        Self::with_query_budget(daemon, transport::query_call_budget(raw.as_deref()))
    }

    /// [`Self::new`] with an explicit query budget instead of the env's.
    pub fn with_query_budget(daemon: DaemonClient, budget: std::time::Duration) -> Self {
        Self {
            daemon: daemon.with_timeout(budget),
            pinned_index: None,
            summarizer_bin: None,
        }
    }

    /// Pin this dispatcher to a single index id (issue #1373).
    ///
    /// Why: a trusty-mpm session launches `trusty-search serve --index <id>`
    /// so every search/grep call targets the session's own project index
    /// rather than letting the LLM guess (and routinely pick the wrong one,
    /// usually `claude-mpm`). Pinning makes `index_id` optional for the LLM and
    /// scopes fan-out tools to the one index.
    /// What: builder that sets [`McpServer::pinned_index`]. An empty / blank id
    /// is treated as "no pin" so a degenerate `--index ""` cannot wedge every
    /// call onto an empty-string index.
    /// Test: `resolve_index_id_prefers_explicit_then_pinned` in `tests.rs`;
    /// pin-aware descriptors in `tests_tools_list.rs`.
    pub fn with_pinned_index(mut self, index_id: impl Into<String>) -> Self {
        let id = index_id.into();
        self.pinned_index = if id.trim().is_empty() { None } else { Some(id) };
        self
    }

    /// Use `bin` as the `trusty-summarizer` that `document_read` runs (#13630).
    pub fn with_summarizer_bin(mut self, bin: impl Into<std::path::PathBuf>) -> Self {
        self.summarizer_bin = Some(bin.into());
        self
    }

    /// The socket client this dispatcher calls.
    pub fn daemon(&self) -> &DaemonClient {
        &self.daemon
    }

    /// Resolve the effective index id for a tool call (issue #1373).
    ///
    /// Why: pinning lets the LLM omit `index_id` entirely — the session is
    /// already scoped to one project index — while still honouring an explicit
    /// caller-supplied id (which always wins, so a pinned session can still
    /// reach another index when asked). Centralising the precedence in one
    /// helper keeps every tool arm consistent.
    /// What: returns the caller's `index_id` argument when present and
    /// non-empty; otherwise the session's [`McpServer::pinned_index`]; otherwise
    /// `None` (caller must then error as before).
    /// Test: `resolve_index_id_prefers_explicit_then_pinned` in `tests.rs`.
    pub(crate) fn resolve_index_id(&self, args: &Value) -> Option<String> {
        if let Some(id) = args.get("index_id").and_then(Value::as_str) {
            if !id.is_empty() {
                return Some(id.to_string());
            }
        }
        self.pinned_index.clone()
    }

    /// Translate a JSON-RPC request into a daemon socket call and wrap the
    /// response.
    ///
    /// Why: all MCP clients go through a single entry point so protocol
    /// concerns (version check, notification suppression, `tools/call`
    /// envelope handling) are in one place.
    /// What: validates the `jsonrpc` field, handles MCP lifecycle methods
    /// (`initialize`, `notifications/initialized`), routes `tools/call` and
    /// `tools/list`, delegates bare tool names to `call_tool`, and maps
    /// `DispatchError` variants to the correct JSON-RPC or in-band error shape.
    /// Always returns a `Response`; transport / daemon failures are reported as
    /// `INTERNAL_ERROR` rather than panicking.
    /// Test: `rejects_wrong_jsonrpc_version`, `unknown_tool_returns_method_not_found`,
    /// `missing_params_returns_invalid_params`, `tools_list_returns_all_tools` in
    /// `tests.rs`.
    pub async fn dispatch(&self, req: Request) -> Response {
        let is_notification = req.id.is_none();
        let id = req.id.clone();

        if req.jsonrpc.as_deref() != Some("2.0") {
            if is_notification {
                return Response::suppressed();
            }
            return Response::err(id, error_codes::INVALID_REQUEST, "jsonrpc must be \"2.0\"");
        }

        // MCP lifecycle methods. `initialize` exchanges capabilities;
        // `notifications/initialized` confirms the client finished setup
        // and is silenced (per JSON-RPC 2.0 notification semantics — no
        // `id`, no reply).
        match req.method.as_str() {
            "initialize" => {
                return Response::ok(
                    id,
                    initialize_response("trusty-search", env!("CARGO_PKG_VERSION"), None),
                );
            }
            "notifications/initialized" | "initialized" => {
                return Response::suppressed();
            }
            _ => {}
        }

        // MCP "tools/call" wraps tool name + arguments. We also accept the
        // bare method name for ergonomics (`search` directly).
        let params = req.params.clone().unwrap_or(Value::Null);
        let (tool, arguments, via_tools_call) = match req.method.as_str() {
            "tools/call" => {
                let name = params
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let args = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or(Value::Object(Default::default()));
                match name {
                    Some(n) => (n, args, true),
                    None => {
                        return Response::err(
                            id,
                            error_codes::INVALID_PARAMS,
                            "tools/call requires a 'name' field",
                        )
                    }
                }
            }
            "tools/list" => {
                // Advertise the session's pinned index (#1373) so the LLM can
                // omit `index_id` and never has to guess which index to query.
                let tools = tool_descriptors_pinned(self.pinned_index.as_deref());
                return Response::ok(id, serde_json::json!({ "tools": tools }));
            }
            // OpenRPC 1.3.2 discovery — see `mcp::openrpc`. Returns the
            // full service description so orchestrators (trusty-agents, etc.)
            // can introspect every tool and its required
            // `search.read`/`search.write` scope without bespoke adapters.
            "rpc.discover" => {
                return Response::ok(
                    id,
                    crate::mcp::openrpc::build_discover_response(env!("CARGO_PKG_VERSION")),
                );
            }
            other => (other.to_string(), params, false),
        };

        let outcome = self.call_tool(&tool, &arguments).await;

        if via_tools_call {
            // Per MCP spec, tool execution failures are reported in-band as
            // `{content: [...], isError: true}` rather than JSON-RPC errors —
            // the protocol-level error space is reserved for malformed
            // requests / unknown tools.
            match outcome {
                Ok(value) => Response::ok(id, wrap_tool_result(&value, false)),
                Err(DispatchError::UnknownTool) => Response::err(
                    id,
                    error_codes::METHOD_NOT_FOUND,
                    format!("unknown tool: {tool}"),
                ),
                Err(DispatchError::InvalidParams(msg)) => Response::ok(id, wrap_tool_error(&msg)),
                Err(DispatchError::Transport(msg)) => Response::ok(id, wrap_tool_error(&msg)),
                Err(DispatchError::StageNotReady {
                    message,
                    current_stages,
                    suggested_tools,
                }) => Response::ok(
                    id,
                    wrap_stage_not_ready_error(&message, &current_stages, &suggested_tools),
                ),
                // Issue #4715: a not-ready index is an in-band tool error with
                // a structured `_meta` payload — never a zero-hit success body.
                Err(DispatchError::IndexNotReady { message, payload }) => {
                    Response::ok(id, wrap_index_not_ready_error(&message, &payload))
                }
                // #5350: the daemon's structured 503 reaches the caller as data,
                // not as a prose string it would have to parse.
                Err(DispatchError::IndexUnavailable { message, payload }) => {
                    Response::ok(id, wrap_index_unavailable_error(&message, &payload))
                }
                // #9168: an unresolved `project` carries the daemon's candidates.
                Err(DispatchError::ProjectUnresolved { message, payload }) => {
                    Response::ok(id, wrap_structured_error(&message, &payload))
                }
            }
        } else {
            match outcome {
                Ok(value) => Response::ok(id, wrap_text_content(&value)),
                Err(DispatchError::UnknownTool) => Response::err(
                    id,
                    error_codes::METHOD_NOT_FOUND,
                    format!("unknown tool: {tool}"),
                ),
                Err(DispatchError::InvalidParams(msg)) => {
                    Response::err(id, error_codes::INVALID_PARAMS, msg)
                }
                Err(DispatchError::Transport(msg)) => {
                    Response::err(id, error_codes::INTERNAL_ERROR, msg)
                }
                Err(DispatchError::StageNotReady {
                    message,
                    current_stages,
                    suggested_tools,
                }) => {
                    // Bare-method form has no `_meta` slot, so we surface
                    // the structured payload as the error `data` field and
                    // keep the message human-readable. JSON-RPC `code` -32010
                    // is in the server-defined range reserved for app-level
                    // semantics (issue #138).
                    let data = serde_json::json!({
                        "error_code": "STAGE_NOT_READY",
                        "current_stages": current_stages,
                        "suggested_tools": suggested_tools,
                    });
                    let mut resp = Response::err(id, STAGE_NOT_READY_CODE, message);
                    if let Some(ref mut e) = resp.error {
                        e.data = Some(data);
                    }
                    resp
                }
                // Issue #4715: bare-method form has no `_meta` slot, so the
                // same structured payload rides in the error `data` field under
                // an app-level code distinct from every "not found" code.
                Err(DispatchError::IndexNotReady { message, payload }) => {
                    let mut resp = Response::err(id, INDEX_NOT_READY_CODE, message);
                    if let Some(ref mut e) = resp.error {
                        e.data = Some(payload);
                    }
                    resp
                }
                // #5350: same treatment for a structured 503 — the verdict rides
                // in `error.data` under its own app-level code instead of being
                // flattened into an INTERNAL_ERROR message string.
                Err(DispatchError::IndexUnavailable { message, payload }) => {
                    let mut resp = Response::err(id, INDEX_UNAVAILABLE_CODE, message);
                    if let Some(ref mut e) = resp.error {
                        e.data = Some(payload);
                    }
                    resp
                }
                // #9168: same shape for an unresolved `project`.
                Err(DispatchError::ProjectUnresolved { message, payload }) => {
                    let mut resp = Response::err(id, PROJECT_UNRESOLVED_CODE, message);
                    if let Some(ref mut e) = resp.error {
                        e.data = Some(payload);
                    }
                    resp
                }
            }
        }
    }

    /// Route a tool call, then fold the result to the byte ceiling (#7493).
    ///
    /// Why: every result-returning tool needs the same ceiling, and applying
    /// it at the one place each result passes through is what keeps a new tool
    /// arm from shipping unbounded. A measurement failure propagates as a tool
    /// error — an unmeasured body is never returned.
    /// What: delegates to [`Self::route_tool`], then to
    /// [`byte_cap::apply`], which is a no-op for every uncapped tool.
    /// Test: `tests_byte_cap.rs`.
    async fn call_tool(&self, tool: &str, args: &Value) -> Result<Value, DispatchError> {
        let mut value = self.route_tool(tool, args).await?;
        byte_cap::apply(tool, args, &mut value)?;
        Ok(value)
    }

    /// Route a tool name to the correct tool-group dispatcher.
    ///
    /// Why: splitting tool arms across `search`, `index`, and `misc` submodules
    /// keeps each file under the 500-line cap; this is the thin router that
    /// tries each group in sequence.
    /// What: delegates to `dispatch_search_tool`, `dispatch_index_tool`, then
    /// `dispatch_misc_tool`; returns `DispatchError::UnknownTool` when no
    /// group claims the name.
    /// Test: all tool-dispatch tests in `tests.rs` and `tests_lane.rs` exercise
    /// this routing.
    async fn route_tool(&self, tool: &str, args: &Value) -> Result<Value, DispatchError> {
        // #9168: a tool that ignores `project` refuses it instead of falling
        // back to the session pin.
        project::refuse_unread_project(tool, args)?;
        if let Some(result) = search::dispatch_search_tool(self, tool, args).await {
            return result;
        }
        if let Some(result) = index::dispatch_index_tool(self, tool, args).await {
            return result;
        }
        if let Some(result) = misc::dispatch_misc_tool(self, tool, args).await {
            return result;
        }
        if let Some(result) = typeahead::dispatch_typeahead_tool(self, tool, args).await {
            return result;
        }
        if let Some(result) = document_read::dispatch(self, tool, args).await {
            return result;
        }
        Err(DispatchError::UnknownTool)
    }
}

#[cfg(test)]
mod tests;
// #7676: the compact field mode — what a hit's JSON carries, and what it drops.
#[cfg(test)]
mod tests_compact;
// #9970: the search tools relay `meta.embedder`.
#[cfg(test)]
mod tests_embedder_note_9970;
// #7493: the serialized-response byte ceiling and its truncation notice.
#[cfg(test)]
mod tests_byte_cap;

#[cfg(test)]
mod tests_bool_flags;
// #11903: `create_index` carries the #11655 size caps to the real create path.
#[cfg(test)]
mod tests_lane;
#[cfg(test)]
mod tests_lexical_args;
#[cfg(test)]
mod tests_size_caps_11903;
// #12936: `create_index` forwards `extra_extensions` to the daemon.
#[cfg(test)]
mod tests_extra_extensions_12936;
// #12587: `create_index` carries the conditional Full Disk Access notice.
#[cfg(test)]
mod tests_fda_notice_12587;
// Issue #138: tools/list completeness and per-lane dispatch validation.
#[cfg(test)]
mod tests_tools_list;
// Issue #882: empty-query MCP tests (separate file — line-cap budget).
#[cfg(test)]
mod tests_empty_query;
// Issue #4715: INDEX_NOT_READY contract tests.
#[cfg(test)]
mod tests_not_ready;
// Issue #5350: INDEX_UNAVAILABLE (structured daemon 503) contract tests.
#[cfg(test)]
mod tests_unavailable;
// #5264: structured `search_health` diagnostics.
#[cfg(test)]
mod tests_health;
// #8229: the cwd fallback resolves by root, not by the bare basename id.
#[cfg(test)]
mod tests_health_cwd_8229;
// #6317: the NO_INDEX_RESOLVED directory answer, and the write tools it spares.
#[cfg(test)]
mod tests_index_directory;
// #9168: the mock socket daemon every dispatch test drives.
#[cfg(test)]
pub(crate) mod test_daemon;
// #9168: the socket transport's refusal mapping.
#[cfg(test)]
mod tests_transport;
// #9168: the optional `project` argument.
#[cfg(test)]
mod tests_project;
// #10375: `console_metrics` reports the daemon's version.
#[cfg(test)]
mod tests_console_version_10375;
// #13630: `document_read` scope checks and the reader_unavailable fallback.
#[cfg(test)]
mod tests_document_read;
