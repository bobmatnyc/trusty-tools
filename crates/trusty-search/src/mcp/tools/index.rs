//! Index management tool arms: `index_file`, `remove_file`, `list_indexes`,
//! `create_index`, `delete_index`, `reindex`, `index_status`, `list_chunks`,
//! `add_root` (#7434).
//!
//! Why: index lifecycle operations (register, populate, inspect, delete) form
//! a cohesive group that changes together when the daemon's index API evolves.
//! Keeping them separate from search and admin tools makes code review and
//! feature additions easier.
//! What: exports `dispatch_index_tool`, called from `call_tool` in `mod.rs`,
//! which routes the eight index-management tool names to their daemon endpoints.
//! Test: `tests.rs` — `missing_params_returns_invalid_params` and the
//! `tools/list` completeness tests cover all eight names.

use serde_json::Value;

use super::{
    types::{optional_bool, require_str, DispatchError},
    McpServer,
};
use crate::service::rpc::project_ensure::METHOD_PROJECT_ENSURE;
use crate::service::rpc::reads::{METHOD_CHUNKS_LIST, METHOD_INDEXES_LIST, METHOD_INDEX_STATUS};
use crate::service::rpc::writes::{
    METHOD_INDEX_CREATE, METHOD_INDEX_DELETE, METHOD_INDEX_EMBED_MISSING,
    METHOD_INDEX_FILES_REMOVE, METHOD_INDEX_FILE_PUT, METHOD_INDEX_FILE_REMOVE,
    METHOD_INDEX_REINDEX, METHOD_INDEX_ROOTS_ADD,
};

/// The `add_root` tool's descriptor (#7434), appended by `tool_descriptors`.
///
/// Why: kept beside its dispatch arm so the schema and the arm change
/// together, and out of `descriptors.rs`, which sits near the line cap.
pub(super) fn add_root_descriptor() -> Value {
    serde_json::json!({
        "name": "add_root",
        "description": "Add one or more directory trees to an existing index, so one index covers several roots. Each root is validated like create_index's root_path and refused when another index already covers it or it nests with one of this index's roots. Answers the index's full root list and queues a background reindex; refused with reindex_already_running while one runs.",
        "inputSchema": {
            "type": "object",
            "required": ["index_id", "roots"],
            "properties": {
                "index_id": { "type": "string", "description": "The index to widen." },
                "roots": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Absolute directory paths to add."
                }
            }
        }
    })
}

/// The `ensure_project` tool's descriptor (#10531), appended by `tool_descriptors`.
///
/// Why: kept beside its dispatch arm, out of `descriptors.rs`. The description
/// names the refusal an agent must act on rather than retry.
pub(super) fn ensure_project_descriptor() -> Value {
    serde_json::json!({
        "name": "ensure_project",
        "description": "Find or create the one index of a trusty-mpm project and pin it for its group. Idempotent: a repeat call for the same root returns the same index_id with created=false and queues no reindex. A new index queues its first reindex (reindex_queued, or reindex_error when it could not be queued). Refused with project_root_overlap (data.overlapping_index_id) when root contains, or sits inside, a root another index already owns: attach to that index instead. Also refused with project_root_unindexable (home or filesystem root) and project_id_taken. A new index runs the exclude profile std-v1 (record directories, archives, logs, worktrees, databases, lockfiles) unless the checkout's .trusty-search.yaml exclude list, then the exclude argument, names its own list; profile_applied is true on the call that created it and profile reads std-v1@<hash> or custom@<hash>. index_status shows the same profile line.",
        "inputSchema": {
            "type": "object",
            "required": ["project_key", "name", "root"],
            "properties": {
                "project_key": { "type": "string", "description": "owner/repo or local:<uuid>, as tm stored it at register." },
                "name": { "type": "string", "description": "The tm registry name; labels a registry-derived id." },
                "root": { "type": "string", "description": "Absolute path of the project checkout." },
                "profile": { "type": "string", "description": "Exclude profile name; std-v1 is the default and the only one defined." },
                "exclude": { "type": "array", "items": { "type": "string" }, "description": "Registry override of the exclude globs; used when .trusty-search.yaml has none, and ahead of the profile." }
            }
        }
    })
}

/// The `embed_missing` tool's descriptor (#10551), appended by `tool_descriptors`.
///
/// Why: kept beside its dispatch arm, out of `descriptors.rs`, which sits near
/// the line cap. The description names what the tool does NOT do, so a caller
/// does not reach for `reindex` to recover missing vectors.
pub(super) fn embed_missing_descriptor() -> Value {
    serde_json::json!({
        "name": "embed_missing",
        "description": "Embed only the chunks of an index that have no vector, then settle its semantic stage. Use it when index_status reports a degraded index whose semantic stage failed (for example `embedder stdio IPC error: child closed stdout`) and semantic_coverage.vectors_present is below chunk_count; it replaces a full reindex, which re-walks and re-chunks the whole tree. It measures the gap by chunk id, probes the embedder, queues the existing deferred-embed pass for the missing chunks and answers at once; poll index_status until the stage reads ready. Chunks the store durably refused (vectors_rejected) are not a gap. Idempotent: with nothing missing it is a no-op, or settles a failed stage to ready. The daemon also retries a failed stage by itself with backoff once the embedder answers. action is one of queued, would_queue, already_running, noop, settled. Refused with embed_missing_embedder_unavailable (retryable) while the embedder fails a probe, embed_missing_busy (retryable) while a reindex holds the index, and embed_missing_not_applicable when the vector lane is off.",
        "inputSchema": {
            "type": "object",
            "required": ["index_id"],
            "properties": {
                "index_id": { "type": "string" },
                "dry_run": {
                    "type": "boolean",
                    "description": "true reports chunks and missing and queues nothing."
                }
            }
        }
    })
}

/// The `remove_files` tool's descriptor (#10110), appended by `tool_descriptors`.
///
/// Why: kept beside its dispatch arm, out of `descriptors.rs`, which sits
/// near the line cap. The description states the two ways removed files come
/// back, because the tool cannot prevent either.
pub(super) fn remove_files_descriptor() -> Value {
    serde_json::json!({
        "name": "remove_files",
        "description": "Remove every file under a path prefix, or in a file list, from an index in one call. It removes chunks, vectors, entity rows and content hashes, and the symbol graph rebuilds once. Send exactly one of path_prefix or paths (at most 10000). An empty prefix, `.`, a `..` segment and the index root itself are refused. dry_run: true reports matched_files and matched_chunks and changes nothing. The removal does not exclude the files: the next reindex adds them back unless exclude_globs excludes them, and a reindex that is already running and has already scanned them can add them back too. Allowed while a reindex runs. Memory: the call promotes the vector index to the heap, so the host needs free memory for one copy of the vector index (once per call, released at the write-cooldown demote). Refused with remove_files_busy (retryable) while the index rehydrates its corpus; a failed call reports partial and the counts removed so far, and a retry finishes it.",
        "inputSchema": {
            "type": "object",
            "required": ["index_id"],
            "properties": {
                "index_id": { "type": "string" },
                "path_prefix": {
                    "type": "string",
                    "description": "Index-relative or absolute in-root directory or file prefix, matched at a path-segment boundary."
                },
                "paths": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Index-relative or absolute in-root file paths, removed exactly."
                },
                "dry_run": {
                    "type": "boolean",
                    "default": false,
                    "description": "Report the counts only; change nothing."
                }
            }
        }
    })
}

/// Resolve `index_id` for a MUTATING index-management tool, defaulting to the
/// pinned index (#1373) when the caller omits it.
///
/// Why: a pinned trusty-search session (`serve --index <id>`) should let the
/// LLM run `reindex`, `remove_file`, etc. without repeating the project's index
/// id, exactly as the search tools do. Centralising the precedence here keeps
/// every index arm consistent with `search`.
/// What: returns the caller's non-empty `index_id` argument, else the session's
/// pinned index, else an `InvalidParams` error naming the missing field AND the
/// tool that lists valid values for it (#5213 — an error that says only "field
/// missing" leaves the caller guessing an id, which is the failure #1373 pinned
/// the session to avoid in the first place). #6317 split the read tools off
/// this path: `index_status` answers an unresolvable id with the index
/// directory, while `index_file`, `remove_file`, `delete_index`, and `reindex`
/// keep erroring here — writing to a guessed index is not recoverable, so
/// there is nothing useful to return in place of the error.
/// Test: `resolve_index_id_prefers_explicit_then_pinned` pins the precedence
/// and `missing_index_id_error_names_list_indexes` the error text.
fn required_index_id(server: &McpServer, args: &Value) -> Result<String, DispatchError> {
    server
        .resolve_index_id(args)
        .ok_or_else(|| DispatchError::InvalidParams(super::types::MISSING_INDEX_ID.into()))
}

/// The two per-index size caps `create_index` forwards (#11655, #11903).
const SIZE_CAP_KEYS: [&str; 2] = ["source_file_max_bytes", "office_file_max_bytes"];

/// Read `key` as a non-empty array whose every entry is a string.
///
/// Why: `create_index` forwards `exclude_globs` verbatim into the request body,
/// and the daemon deserialises it as `Option<Vec<String>>` — a caller that
/// passed `[1, 2]` would get a 422 from the daemon instead of an MCP-level
/// answer. Validating here keeps the wire body well-typed.
/// What: all-or-nothing. Returns `None` when the key is absent, is not an
/// array, is empty, or holds ANY non-string entry. The last case used to drop
/// just the offending entries, so `["a", 1, "b"]` registered an index filtered
/// by two globs when the caller wrote three — a quieter outcome for the same
/// typo that `[1, 2]` already rejected whole.
/// Test: `create_index_forwards_exclude_globs`,
/// `create_index_omits_malformed_exclude_globs` in `tests.rs`.
fn string_array(args: &Value, key: &str) -> Option<Vec<Value>> {
    let items = args.get(key)?.as_array()?;
    (!items.is_empty() && items.iter().all(Value::is_string)).then(|| items.clone())
}

/// Read `delete_index`'s `delete_data` opt-out.
///
/// Why (#6422): the owner ruling made purging the on-disk data the default on
/// every delete-index surface, so an absent argument means DELETE THE DATA and
/// `false` is the explicit deregister-only opt-out. This is a deliberate
/// behaviour change for remote callers: an argument-free `delete_index` used to
/// reach `?delete_data=true` too, but the schema now advertises the choice, so
/// the value a caller sends has to be read rather than assumed.
///
/// What: absent or `null` ⇒ `true`. A boolean is honoured. Anything else is an
/// `InvalidParams` error rather than a coerced value — #4123 established that a
/// destructive toggle is never guessed at, and coercing `"false"` to the
/// default would destroy the corpus a caller asked to keep.
/// Test: `delete_index_purges_data_by_default`,
/// `delete_index_honours_the_deregister_only_opt_out`,
/// `delete_index_rejects_a_non_boolean_delete_data`.
// #7927: the rejection is `types::optional_bool`, shared with every other
// boolean flag; only the `true` default is local to this tool.
fn delete_data_arg(args: &Value) -> Result<bool, DispatchError> {
    Ok(optional_bool(
        args,
        "delete_data",
        "true deletes the on-disk data, false deregisters only",
    )?
    .unwrap_or(true))
}

/// Route one of the eight index-management tool names to the correct daemon
/// call.
///
/// Why: grouping index management separately from search and admin lets each
/// file stay focused and under the 500-line cap.
/// What: returns `None` when `tool` is not an index-management tool (so
/// `call_tool` can try the next group), `Some(Ok(value))` on success, or
/// `Some(Err(DispatchError))` on failure.
/// Test: `tools_list_returns_all_tools` and `missing_params_returns_invalid_params`
/// in `tests.rs` exercise all returned tool names and error paths.
pub(super) async fn dispatch_index_tool(
    server: &McpServer,
    tool: &str,
    args: &Value,
) -> Option<Result<Value, DispatchError>> {
    match tool {
        "index_file" => {
            let index_id = match required_index_id(server, args) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let path = match require_str(args, "path") {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let content = match require_str(args, "content") {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let params = serde_json::json!({
                "index_id": index_id,
                "body": { "path": path, "content": content },
            });
            Some(server.call(METHOD_INDEX_FILE_PUT, params).await)
        }
        "remove_file" => {
            let index_id = match required_index_id(server, args) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let path = match require_str(args, "path") {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let params = serde_json::json!({ "index_id": index_id, "body": { "path": path } });
            Some(server.call(METHOD_INDEX_FILE_REMOVE, params).await)
        }
        // #10110: the batch removal; the daemon validates the selection.
        "remove_files" => {
            let index_id = match required_index_id(server, args) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let mut body = serde_json::json!({});
            if let Some(prefix) = args.get("path_prefix") {
                let Some(prefix) = prefix.as_str() else {
                    return Some(Err(DispatchError::InvalidParams(
                        "path_prefix must be a string".into(),
                    )));
                };
                body["path_prefix"] = Value::String(prefix.to_string());
            }
            if let Some(paths) = args.get("paths") {
                if !paths
                    .as_array()
                    .is_some_and(|items| items.iter().all(Value::is_string))
                {
                    return Some(Err(DispatchError::InvalidParams(
                        "paths must be an array of path strings".into(),
                    )));
                }
                body["paths"] = paths.clone();
            }
            match optional_bool(
                args,
                "dry_run",
                "true reports the counts and removes nothing",
            ) {
                Ok(Some(dry_run)) => body["dry_run"] = Value::Bool(dry_run),
                Ok(None) => {}
                Err(e) => return Some(Err(e)),
            }
            let params = serde_json::json!({ "index_id": index_id, "body": body });
            Some(server.call(METHOD_INDEX_FILES_REMOVE, params).await)
        }
        // #10531: find-or-create the index of a tm project.
        "ensure_project" => {
            let mut body = serde_json::json!({});
            for key in ["project_key", "name", "root"] {
                match require_str(args, key) {
                    Ok(v) => body[key] = Value::String(v.to_string()),
                    Err(e) => return Some(Err(e)),
                }
            }
            if let Some(profile) = args.get("profile").and_then(Value::as_str) {
                body["profile"] = Value::String(profile.to_string());
            }
            if let Some(globs) = string_array(args, "exclude") {
                body["exclude"] = Value::Array(globs);
            }
            Some(server.call(METHOD_PROJECT_ENSURE, body).await)
        }
        // #10551: the embed-only resume of a failed semantic stage.
        "embed_missing" => {
            let index_id = match required_index_id(server, args) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let mut body = serde_json::json!({});
            match optional_bool(args, "dry_run", "true reports the gap and queues nothing") {
                Ok(Some(dry_run)) => body["dry_run"] = Value::Bool(dry_run),
                Ok(None) => {}
                Err(e) => return Some(Err(e)),
            }
            let params = serde_json::json!({ "index_id": index_id, "body": body });
            Some(server.call(METHOD_INDEX_EMBED_MISSING, params).await)
        }
        // Issue #312: request details=true so the response includes
        // per-index size_bytes in addition to the id list.
        "list_indexes" => Some(list_indexes(server).await),
        "create_index" => {
            let id = match require_str(args, "id") {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let root_path = match require_str(args, "root_path") {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let mut body = serde_json::json!({ "id": id, "root_path": root_path });
            // Optional symlink policy. Omitted ⇒ the daemon default (`false`,
            // do NOT follow symlinks — the safe default for new indexes). Pass
            // `follow_links: true` to index vendored / monorepo-aliased subtrees
            // reached through a symlink.
            // #7927: a wrong-typed `follow_links` is rejected, not read as
            // absent — a dropped `true` silently indexes nothing behind the
            // symlink the caller registered the index for.
            match optional_bool(
                args,
                "follow_links",
                "true dereferences symlinks during the index walk",
            ) {
                Ok(Some(follow)) => body["follow_links"] = Value::Bool(follow),
                Ok(None) => {}
                Err(e) => return Some(Err(e)),
            }
            // #4356: `POST /indexes` has accepted `exclude_globs` since the
            // repo-config work, but this tool never forwarded it, so an MCP
            // caller could only register a whole tree and hope the built-in
            // `SKIP_DIRS` + `.gitignore` filters were enough.
            if let Some(globs) = string_array(args, "exclude_globs") {
                body["exclude_globs"] = Value::Array(globs);
            }
            // #12936: forwarded so an MCP create can admit e.g. `.sql`; the
            // daemon reports `extra_extensions_applied: false` on a re-registration.
            if let Some(exts) = string_array(args, "extra_extensions") {
                body["extra_extensions"] = Value::Array(exts);
            }
            // #11903: forward the #11655 size caps verbatim. The daemon's
            // `search.index.create` validates them (`invalid_size_cap`) and
            // reports `size_caps_applied: false` on a re-registration, so this
            // arm neither checks nor defaults them.
            for key in SIZE_CAP_KEYS {
                if let Some(cap) = args.get(key).filter(|v| !v.is_null()) {
                    body[key] = cap.clone();
                }
            }
            Some(server.call(METHOD_INDEX_CREATE, body).await)
        }
        "delete_index" => {
            let index_id = match required_index_id(server, args) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            // #6422: the on-disk data goes by default, and `delete_data: false`
            // is the explicit deregister-only opt-out. The daemon's own default
            // is still the opposite (#4123), so the flag is always sent.
            // #9168: `search.index.delete` takes it as a params field.
            let delete_data = match delete_data_arg(args) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let params = serde_json::json!({ "index_id": index_id, "delete_data": delete_data });
            Some(server.call(METHOD_INDEX_DELETE, params).await)
        }
        // #7434: the multi-root mutation, over the daemon socket (#9250).
        "add_root" => {
            let index_id = match required_index_id(server, args) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let Some(roots) = string_array(args, "roots") else {
                return Some(Err(DispatchError::InvalidParams(
                    "roots must be a non-empty array of absolute directory paths".into(),
                )));
            };
            let params = serde_json::json!({ "index_id": index_id, "body": { "roots": roots } });
            Some(server.call(METHOD_INDEX_ROOTS_ADD, params).await)
        }
        "reindex" => {
            let index_id = match required_index_id(server, args) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            // Accept optional root_path override (mirrors the request body).
            // #14528: `caller` is the name the daemon logs for this run.
            let mut body = serde_json::json!({ "caller": "trusty-search-mcp" });
            if let Some(rp) = args.get("root_path").and_then(Value::as_str) {
                body["root_path"] = Value::String(rp.to_string());
            }
            let params = serde_json::json!({ "index_id": index_id, "body": body });
            Some(server.call(METHOD_INDEX_REINDEX, params).await)
        }
        "index_status" => {
            // #6317: `index_status` is a read, so an unresolvable id answers
            // with the indexes that exist rather than the write tools' error.
            // #9168: `project` resolves through the daemon.
            let index_id = match server.resolve_target(args).await {
                Ok(Some(id)) => id,
                Ok(None) => {
                    return Some(
                        super::index_directory::index_directory(server, "index_status").await,
                    );
                }
                Err(e) => return Some(Err(e)),
            };
            // #4715: `index_status` on a never-indexed pin 404'd the same way
            // `search` did; it gets the same honest not-ready answer.
            let params = serde_json::json!({ "index_id": index_id });
            Some(
                server
                    .call_scoped(METHOD_INDEX_STATUS, params, Some(&index_id))
                    .await,
            )
        }
        "list_chunks" => {
            // Issue #54 — paginated enumeration of an index's corpus.
            // Mirrors `search.chunks.list` (`GET /indexes/:id/chunks`).
            // Issue #1325: an optional `after` cursor switches to an indexed
            // redb seek (O(page) at any depth) instead of the O(offset) scan;
            // the daemon echoes `next_cursor` for the next call.
            // #9168: `project` resolves through the daemon; with neither it and
            // no pin, the mutating-tool error still applies.
            let index_id = match server.resolve_target(args).await {
                Ok(Some(id)) => id,
                Ok(None) => {
                    return Some(Err(DispatchError::InvalidParams(
                        super::types::MISSING_INDEX_ID.into(),
                    )));
                }
                Err(e) => return Some(Err(e)),
            };
            let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0);
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(100);
            // #9168: the socket carries the query fields as typed JSON beside
            // `index_id`; a cursor needs no percent-encoding there.
            let mut params = serde_json::json!({
                "index_id": index_id,
                "offset": offset,
                "limit": limit,
            });
            if let Some(after) = args.get("after").and_then(Value::as_str) {
                params["after"] = Value::String(after.to_string());
            }
            // #7677: one-call outline read for a file or directory. The daemon
            // filters before paging, so `total` and `next_cursor` describe the
            // scoped set.
            if let Some(prefix) = args.get("path_prefix").and_then(Value::as_str) {
                params["path_prefix"] = Value::String(prefix.to_string());
            }
            // #4715: index-scoped like its `index_status` neighbour — a
            // never-indexed pin gets the same not-ready answer here.
            Some(
                server
                    .call_scoped(METHOD_CHUNKS_LIST, params, Some(&index_id))
                    .await,
            )
        }
        _ => None,
    }
}

/// `search.indexes.list` with `details: true` — the `list_indexes` body.
///
/// Why: three callers read this listing (`list_indexes`, the #6317 index
/// directory, `console_metrics`); one function keeps the params identical.
/// What: issue #312's `details` view, so each row carries `size_bytes`.
///
/// # Errors
///
/// The transport mapping in [`McpServer::dispatch_error`].
pub(super) async fn list_indexes(server: &McpServer) -> Result<Value, DispatchError> {
    server
        .call(METHOD_INDEXES_LIST, serde_json::json!({ "details": true }))
        .await
}
