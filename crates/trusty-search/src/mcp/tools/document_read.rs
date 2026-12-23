//! The `document_read` tool: one read of one document in the pinned index
//! (#13630).
//!
//! Why: an agent read documents through several commands and limits. This
//! tool is the one read call: full text for a small document, a cached
//! summary plus an outline for a large one. Search owns the scope check;
//! trusty-summarizer owns the read, the summary and its API key.
//! What: the read is scoped to the session's PINNED index only. No pin is a
//! refusal; an `index_id` other than the pin is a refusal (the explicit-id
//! precedence of [`McpServer::resolve_index_id`] does not apply here, and
//! there is no parent fallback). The path's real path (symlinks resolved)
//! must lie under one of the index's roots, read from `search.index.status`,
//! and the index must hold it (`search.index.file.status`), as for search.
//! The read itself runs `trusty-summarizer open --root <root>... <path>` as a
//! child process: the summarizer crate links ONNX Runtime in a way that
//! conflicts with this one, and its key stays in its own process. When the
//! child cannot be started, times out or answers no JSON, the result is
//! `form: reader_unavailable`, a success the caller can branch on; Search
//! itself keeps serving.
//! Test: `tests_document_read.rs`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;

use super::{types::DispatchError, McpServer};
use crate::service::rpc::reads::{METHOD_INDEX_FILE_STATUS, METHOD_INDEX_STATUS};

/// The tool name.
pub(super) const TOOL: &str = "document_read";

/// Environment variable naming the summarizer binary; default: `PATH`.
pub const SUMMARIZER_BIN_ENV: &str = "TRUSTY_SUMMARIZER_BIN";

/// How long one read may take. A first summary of a large document through
/// a remote model takes seconds; this bounds a wedged child.
const READ_TIMEOUT: Duration = Duration::from_secs(180);

/// The `document_read` descriptor, appended by `tool_descriptors`.
pub(super) fn descriptor() -> Value {
    serde_json::json!({
        "name": TOOL,
        // #13630: single 8,000 limit (D7s)
        // #13630: not_ready names why no summary came (reason.kind); no_api_key
        // is a not_ready kind, never outline (Architect 13:45Z).
        "description": "Read one document of this session's pinned index: the full text when its estimated tokens are at or under the summarizer's one limit ([read] full_max_tokens, default 8000), else a cached summary plus an outline with line ranges. Answers {form, path, title, hash, tokens_est, ...}; form is full, summary, outline (a summary build failed; reason says why), not_ready (no summary yet and none built in this call; reason.kind is queued, already_queued, queue_failed, build_backoff, or no_api_key: the summarizer has no API key, so no model call is made and nothing is queued, with or without cached_only) or reader_unavailable (trusty-summarizer could not be reached; read the file another way). Refused with no session pin, with an index_id other than the pin, and for a path whose real path (symlinks resolved) is outside the index's roots.",
        "inputSchema": {
            "type": "object",
            "required": ["path"],
            "properties": {
                "path": { "type": "string", "description": "Absolute path, or a path relative to the index's first root." },
                "index_id": { "type": "string", "description": "Optional; must equal the session's pinned index." },
                "cached_only": { "type": "boolean", "default": false, "description": "A chat turn: never build a summary in this call; answer not_ready and queue one background build." }
            }
        }
    })
}

/// Routes `document_read`; `None` for any other tool.
pub(super) async fn dispatch(
    server: &McpServer,
    tool: &str,
    args: &Value,
) -> Option<Result<Value, DispatchError>> {
    (tool == TOOL).then_some(())?;
    Some(read(server, args).await)
}

async fn read(server: &McpServer, args: &Value) -> Result<Value, DispatchError> {
    let path = super::types::require_str(args, "path")?;
    let cached_only = cached_only_arg(args)?;
    let index_id = pinned_scope(server.pinned_index.as_deref(), args)?;
    let status = server
        .call_scoped(
            METHOD_INDEX_STATUS,
            serde_json::json!({ "index_id": index_id }),
            Some(index_id),
        )
        .await?;
    let roots = index_roots(&status);
    let real = check_in_roots(Path::new(path), &roots)
        .map_err(|why| DispatchError::InvalidParams(format!("{TOOL} refused: {why}")))?;
    // #13630: under a root is not enough; the pinned index must hold the file.
    ensure_indexed(server, index_id, &real).await?;
    let bin = server
        .summarizer_bin
        .clone()
        .or_else(|| std::env::var_os(SUMMARIZER_BIN_ENV).map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("trusty-summarizer"));
    run_reader(&bin, &roots, &real, cached_only, READ_TIMEOUT).await
}

/// `cached_only`: absent is `false`; any value but a JSON bool is refused.
///
/// Why: `cached_only` keeps a model call out of a chat turn. A value read
/// leniently (`"true"`, `1`, `null` as `false`) would run that model call.
/// Test: `a_cached_only_that_is_not_a_bool_is_refused`.
fn cached_only_arg(args: &Value) -> Result<bool, DispatchError> {
    // #13630: a present non-bool is InvalidParams, never a silent `false`.
    match args.get("cached_only") {
        None => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(other) => Err(DispatchError::InvalidParams(format!(
            "{TOOL} refused: cached_only must be a boolean, got {other}"
        ))),
    }
}

/// The index a read is scoped to: the pin, and only the pin.
///
/// Why (#13630, owner acceptance note): a caller-passed `index_id` must not
/// let a path escape the session's index, and with no pin there is no index
/// to scope to.
/// Test: `no_pin_is_refused`, `another_index_id_is_refused_even_when_warm`.
fn pinned_scope<'a>(pinned: Option<&'a str>, args: &Value) -> Result<&'a str, DispatchError> {
    let Some(pin) = pinned else {
        return Err(DispatchError::InvalidParams(format!(
            "{TOOL} refused: this session is pinned to no index (serve --index <id>)"
        )));
    };
    match args.get("index_id").and_then(Value::as_str) {
        Some(id) if !id.is_empty() && id != pin => Err(DispatchError::InvalidParams(format!(
            "{TOOL} refused: index_id '{id}' is not this session's pinned index '{pin}'"
        ))),
        _ => Ok(pin),
    }
}

/// Every root of an index status body: `roots`, else `root_path`.
fn index_roots(status: &Value) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = status
        .get("roots")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(PathBuf::from)
                .collect()
        })
        .unwrap_or_default();
    if roots.is_empty() {
        roots.extend(
            status
                .get("root_path")
                .and_then(Value::as_str)
                .map(PathBuf::from),
        );
    }
    roots
}

/// The real path of `path` when it lies under a root; else why not.
///
/// What: a relative path joins the first root. Both sides are canonicalized,
/// so `..` and symlinks are resolved before the component-wise prefix test.
/// Test: `paths_outside_the_index_are_refused_symlinks_included`.
fn check_in_roots(path: &Path, roots: &[PathBuf]) -> Result<PathBuf, String> {
    let Some(first) = roots.first() else {
        return Err("the index reports no root".into());
    };
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        first.join(path)
    };
    let real = joined
        .canonicalize()
        .map_err(|e| format!("cannot resolve {}: {e}", joined.display()))?;
    if roots
        .iter()
        .filter_map(|r| r.canonicalize().ok())
        .any(|r| real.starts_with(r))
    {
        Ok(real)
    } else {
        Err(format!("{} is outside the index's roots", real.display()))
    }
}

/// Refuses `real` unless the pinned index holds it.
///
/// Why (#13630): a file under the root that gitignore or an exclude glob
/// keeps out of the index (an ignored env file, `.git/config`) is one search never
/// returns; the read must apply the same check.
/// What: asks `search.index.file.status` about the canonical real path. The
/// daemon maps it to its stored key against every root, so additional roots
/// count. Only `present: true` passes; a failed lookup refuses with its own
/// error, and any other answer refuses with one wording whatever the disk holds.
/// Test: `a_file_the_index_does_not_hold_is_refused`,
/// `a_failed_membership_lookup_refuses_the_read`.
async fn ensure_indexed(
    server: &McpServer,
    index_id: &str,
    real: &Path,
) -> Result<(), DispatchError> {
    let shown = real.display().to_string();
    let params = serde_json::json!({ "index_id": index_id, "body": { "path": shown } });
    let status = server
        .call_scoped(METHOD_INDEX_FILE_STATUS, params, Some(index_id))
        .await?;
    if status.get("present").and_then(Value::as_bool) == Some(true) {
        return Ok(());
    }
    Err(DispatchError::InvalidParams(format!(
        "{TOOL} refused: {shown} is not in index '{index_id}'"
    )))
}

/// Runs the summarizer's `open`; any failure to get an answer is
/// `reader_unavailable`. The reader's own refusal (`{"path","error"}`, e.g.
/// `outside_root`) is a tool error.
///
/// Test: `a_missing_reader_is_reader_unavailable_and_search_keeps_working`,
/// `a_reader_that_answers_badly_is_reader_unavailable`,
/// `a_slow_reader_times_out_as_reader_unavailable`.
pub(super) async fn run_reader(
    bin: &Path,
    roots: &[PathBuf],
    real: &Path,
    cached_only: bool,
    timeout: Duration,
) -> Result<Value, DispatchError> {
    let mut cmd = tokio::process::Command::new(bin);
    cmd.arg("open");
    for r in roots {
        cmd.arg("--root").arg(r);
    }
    if cached_only {
        cmd.arg("--cached-only");
    }
    cmd.arg(real)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let shown = real.display().to_string();
    let output = match tokio::time::timeout(timeout, cmd.output()).await {
        Err(_) => {
            let why = format!("no answer in {timeout:?}");
            return Ok(unavailable(&shown, "reader_timeout", &why));
        }
        Ok(Err(e)) => {
            let why = format!("{}: {e}", bin.display());
            return Ok(unavailable(&shown, "reader_missing", &why));
        }
        Ok(Ok(o)) => o,
    };
    match serde_json::from_slice::<Value>(&output.stdout) {
        Ok(v) if v.get("form").is_some() => Ok(v),
        Ok(v) if v.get("error").is_some() => Err(DispatchError::InvalidParams(format!(
            "{TOOL}: {}: {}",
            v["error"]["kind"].as_str().unwrap_or("error"),
            v["error"]["message"].as_str().unwrap_or_default()
        ))),
        _ => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stderr = stderr.trim();
            let cut = stderr.len().saturating_sub(300);
            let tail = &stderr[stderr.ceil_char_boundary(cut)..];
            let why = format!("exit {:?}, no read result: {tail}", output.status.code());
            Ok(unavailable(&shown, "reader_failed", &why))
        }
    }
}

/// The `reader_unavailable` result; the shape of trusty-summarizer's
/// `ReadResult::reader_unavailable`, which this crate cannot link.
fn unavailable(path: &str, kind: &str, message: &str) -> Value {
    serde_json::json!({
        "form": "reader_unavailable",
        "path": path,
        "title": null,
        "hash": null,
        "tokens_est": null,
        "full_max_tokens": 0,
        "reason": { "kind": kind, "message": message },
        "elapsed_ms": 0,
    })
}
