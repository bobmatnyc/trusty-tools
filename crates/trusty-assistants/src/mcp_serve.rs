//! `ta mcp-serve` — a stdio MCP server exposing trusty-assistants to external
//! MCP clients (Claude Code, etc.). Epic #3633 "core" slice.
//!
//! Why: external orchestrators already speak line-delimited JSON-RPC / MCP over
//! stdio to trusty-memory and trusty-search. This reuses the shared native-MCP
//! framework in `trusty_mcp` (`run_stdio_loop` + `initialize_response`) so
//! parse-error handling, notification suppression, flush semantics and the
//! `2024-11-05` protocol version stay fixed in one place. #11632: this is the
//! only serving surface left in the crate — stdio, no network listener.
//! The chat tool uses the same per-instance daemon as the console and CLI.
//! #12453: `chat` refuses a stopped instance; there is no stop tool here —
//! only `ta stop` on the CLI stops an instance.
//! #12453 M23: `post_decision` posts an Architect decision into its own
//! origin-labelled thread through the same daemon.
//! Task dispatch wraps the project-scoped PM bridge.
//! Every `tools/call` result is wrapped in the MCP `{content:[{type:"text",
//! text}], isError}` envelope; a failing tool stays a normal result with
//! `isError:true`.
//! RBAC: this surface applies NO tier restriction; gating external callers by
//! tier is deferred to epic #3633.
//! Test: `mcp_serve_tests` drives the `dispatch` fn in-memory; a live smoke
//! pipes JSON-RPC lines into the built `ta mcp-serve` binary.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};
use trusty_mcp::{Request, Response, error_codes, initialize_response, run_stdio_loop};

use crate::tools::pm_bridge::PmBridgeTool;
use crate::tools::pm_bridge_backend::ProcessPmBridge;
use crate::tools::traits::ToolExecutor;

/// Entry point for `ta mcp-serve`: run the shared stdio MCP loop until the
/// client closes the pipe (EOF), then return.
///
/// Why: an MCP stdio server speaks JSON-RPC on stdout, so nothing else may
/// write there; tracing goes to stderr.
/// What: installs a stderr tracing subscriber so `dispatch_task`'s
/// diagnostics are not dropped, then hands [`dispatch`] to
/// [`trusty_mcp::run_stdio_loop`].
/// #7609: no channel-write credential is recorded here; the `channel` tool's
/// `set` actions refuse under `mcp-serve` by design.
/// Test: exercised by the live binary smoke; the per-message logic is unit
/// tested via [`dispatch`] directly.
pub async fn run_mcp_serve() -> anyhow::Result<()> {
    let env_filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(env_filter)
        .with_writer(std::io::stderr)
        .try_init();
    run_stdio_loop(dispatch).await
}

/// Handle one JSON-RPC request and produce its response.
///
/// Why: pulled out of the stdio loop so unit tests can drive every method
/// without touching real stdin/stdout — the same seam trusty-memory's
/// `handle_message` exposes.
/// What: routes `initialize`, `tools/list`, `tools/call`, `ping`, and the
/// `notifications/*` notifications (suppressed → no wire reply). Unknown
/// methods return a JSON-RPC `METHOD_NOT_FOUND` error.
/// Test: `dispatch_initialize_reports_protocol_and_server`,
/// `dispatch_lists_the_tool`, `dispatch_unknown_method_errors`.
async fn dispatch(req: Request) -> Response {
    let id = req.id.clone();
    match req.method.as_str() {
        "initialize" => Response::ok(
            id,
            // #11632: the package name, so the rename reaches `serverInfo`.
            initialize_response(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"), None),
        ),
        // Notifications carry no id and MUST NOT produce a reply.
        "notifications/initialized" | "notifications/cancelled" => Response::suppressed(),
        "tools/list" => Response::ok(id, tool_definitions()),
        "ping" => Response::ok(id, json!({})),
        "tools/call" => {
            let params = req.params.clone().unwrap_or(Value::Null);
            let name = params
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let args = params.get("arguments").cloned().unwrap_or(Value::Null);
            call_tool(&name, args).await.into_response(id)
        }
        other => Response::err(
            id,
            error_codes::METHOD_NOT_FOUND,
            format!("Method not found: {other}"),
        ),
    }
}

/// The static `tools/list` result: the tools this surface ships.
///
/// Why: the surface is fixed at compile time (no dynamic tool registry yet), so
/// a plain literal is the honest representation — and keeps the schemas the
/// single source of truth for what `tools/call` accepts.
/// What: MCP tool descriptors (`{name, description, inputSchema}`).
/// `dispatch_task`'s description + input schema mirror `PmBridgeTool::schema`'s
/// opaque wording (it never names a backend), translated from the OpenAI
/// function-call shape into MCP's `inputSchema`.
fn tool_definitions() -> Value {
    json!({
        "tools": [
            {
                "name": "dispatch_task",
                "description": "Hand off a self-contained unit of work — a coding change in a repo, a multi-step coordination or planning task, a status check — so it actually gets done. The system inspects the task and automatically picks the right way to execute it; you never need to say how. Returns the full result once the work completes.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "task": {
                            "type": "string",
                            "description": "A concrete, self-contained description of the work to hand off."
                        }
                    },
                    "required": ["task"],
                    "additionalProperties": false
                }
            },
            {
                "name": "chat",
                "description": "Continue the named assistant's persistent conversation, shared with the console and CLI.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "instance": {"type": "string", "minLength": 1},
                        "question": {"type": "string", "minLength": 1}
                    },
                    "required": ["instance", "question"],
                    "additionalProperties": false
                }
            },
            {
                "name": "post_decision",
                "description": "Post an Architect decision to the named assistant. It lands in a new thread labelled with its origin; the assistant replies with an unblock it tried or the blocker it found. The same key always answers from the same thread.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "origin": {"type": "string", "enum": ["architect"]},
                        "instance": {"type": "string", "minLength": 1},
                        "key": {"type": "string", "minLength": 1},
                        "decision": {"type": "string", "minLength": 1}
                    },
                    "required": ["origin", "instance", "key", "decision"],
                    "additionalProperties": false
                }
            }
        ]
    })
}

/// Outcome of a `tools/call`: the text payload plus whether it was an error, so
/// the caller can build the MCP `{content, isError}` envelope with the right id.
struct ToolCallOutcome {
    text: String,
    is_error: bool,
}

impl ToolCallOutcome {
    /// `Ok` text as a result, an error's text as `isError:true`.
    fn from_result(result: anyhow::Result<String>) -> Self {
        match result {
            Ok(text) => Self {
                text,
                is_error: false,
            },
            Err(error) => Self {
                text: error.to_string(),
                is_error: true,
            },
        }
    }

    /// Wrap this outcome in an MCP `tools/call` result envelope.
    ///
    /// What: `{content: [{type:"text", text}], isError}` — the shape trusty
    /// clients (and Claude Code) expect from a tool call. `isError` is always
    /// present so callers never have to infer success from its absence.
    fn into_response(self, id: Option<Value>) -> Response {
        Response::ok(
            id,
            json!({
                "content": [{ "type": "text", "text": self.text }],
                "isError": self.is_error,
            }),
        )
    }
}

/// Execute a named tool and normalise its result to a [`ToolCallOutcome`].
///
/// Why: keeps method routing (`dispatch`) separate from per-tool execution so
/// each tool's wiring is independently readable and testable.
/// What: `chat` runs [`chat`] and `post_decision` runs [`post_decision`];
/// each maps an error to `isError:true`.
/// `dispatch_task` constructs a `PmBridgeTool` over `ProcessPmBridge` rooted at
/// the server's cwd — the same project-scoping the CTRL/PM call sites use, never
/// an LLM-supplied path — and maps its `ToolResult` onto the outcome. An unknown
/// tool name is a recoverable error surfaced back to the client.
/// Test: `dispatch_unknown_tool_is_soft_error`, `mcp_chat_rejects_bad_arguments_without_a_turn`,
/// `dispatch_task_missing_argument_is_error`.
async fn call_tool(name: &str, args: Value) -> ToolCallOutcome {
    match name {
        "chat" => ToolCallOutcome::from_result(chat(args).await),
        // #12453 M23: the Architect's decision post.
        "post_decision" => ToolCallOutcome::from_result(post_decision(args).await),
        "dispatch_task" => {
            // `dispatch_task` always acts on the calling session's own project
            // (the server's cwd), never a tool-argument path — that would be an
            // injection vector. Mirrors `runtime::pm_mode` / `ctrl::pm_task`.
            let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
            let tool = PmBridgeTool::new(Arc::new(ProcessPmBridge::from_project(cwd)));
            dispatch_task_outcome(&tool, args).await
        }
        other => ToolCallOutcome {
            text: format!("unknown tool: {other}"),
            is_error: true,
        },
    }
}

/// Continue an instance's conversation through its per-instance daemon.
///
/// Why (#12453): CLI, console and MCP turns must share one serialized writer
/// and one turn log, so the MCP path reuses the daemon rather than running
/// its own engine.
/// What: parses `{instance, question}` (unknown fields refused), rejects a
/// blank question, then calls `ask::daemon::ask_instance`, which resolves the home (an
/// invalid or unknown id is an error), refuses a stopped instance (#12453)
/// and starts the daemon on demand.
/// Test: `mcp_chat_rejects_bad_arguments_without_a_turn`, `stopped_stays_stopped`,
/// `mcp_chat_continues_the_cli_instances_turn_log`,
/// `mcp_chat_keeps_each_instances_turns_apart`.
async fn chat(args: Value) -> anyhow::Result<String> {
    use crate::ask::AskKind;
    use crate::ask::daemon::{DaemonLauncher, ask_instance};

    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ChatArgs {
        instance: String,
        question: String,
    }
    let ChatArgs { instance, question } = serde_json::from_value(args)?;
    anyhow::ensure!(!question.trim().is_empty(), "question must contain text");
    let launcher = DaemonLauncher::current_exe()?;
    // #12453: an MCP caller is not the owner; its "yes" grants nothing.
    let origin = crate::ask::AskOrigin::Mcp;
    Ok(ask_instance(None, &instance, &question, AskKind::Ask, origin, &launcher).await?)
}

/// Post an Architect decision through the instance's daemon (#12453 M23).
/// Test: `post_decision_refuses_a_bad_origin_and_writes_nothing`.
async fn post_decision(args: Value) -> anyhow::Result<String> {
    let launcher = crate::ask::daemon::DaemonLauncher::current_exe()?;
    post_decision_in(None, args, &launcher).await
}

/// [`post_decision`] under an explicit assistants root.
///
/// Why: #12453 M23 — a bad call must write nothing: no thread file, no turn,
/// no daemon.
/// What: parses `{origin, instance, key, decision}` (unknown fields
/// refused), refuses an origin other than `architect` and a blank key or
/// decision, then calls `ask::daemon::post_to_thread`, which refuses an
/// unknown instance through `resolve_home` before it writes or starts
/// anything. The reply is the turn's answer; a failed turn is an error.
/// Test: `post_decision_refuses_a_bad_origin_and_writes_nothing`,
/// `post_decision_refuses_an_unknown_instance_and_writes_nothing`,
/// `mcp_post_decision_makes_one_thread_per_key` (`tests/ask_daemon.rs`).
async fn post_decision_in(
    root: Option<&Path>,
    args: Value,
    launcher: &crate::ask::daemon::DaemonLauncher,
) -> anyhow::Result<String> {
    use crate::ask::{Origin, ThreadRef};

    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct PostArgs {
        origin: String,
        instance: String,
        key: String,
        decision: String,
    }
    let PostArgs {
        origin,
        instance,
        key,
        decision,
    } = serde_json::from_value(args)?;
    let origin: Origin = origin
        .parse()
        .map_err(|e: crate::ask::AskError| anyhow::anyhow!("{e}"))?;
    anyhow::ensure!(
        origin == Origin::Architect,
        "post_decision accepts only origin `architect`, not `{}`",
        origin.as_str()
    );
    anyhow::ensure!(!key.trim().is_empty(), "key must contain text");
    anyhow::ensure!(!decision.trim().is_empty(), "decision must contain text");
    let thread = ThreadRef { origin, key };
    // #12453: an MCP caller is not the owner.
    let origin = crate::ask::AskOrigin::Mcp;
    Ok(
        crate::ask::daemon::post_to_thread(root, &instance, &decision, &thread, origin, launcher)
            .await?,
    )
}

/// Run a `dispatch_task` call through an already-constructed [`PmBridgeTool`]
/// and normalise its `ToolResult` to a [`ToolCallOutcome`].
///
/// Why: the DI seam. Production builds the tool over `ProcessPmBridge` (a real
/// subprocess); tests inject a `RecordingBackend` (the same seam
/// `pm_bridge_tests.rs` uses) so the argument-validation and result-mapping
/// path is testable without spawning `tm`/`tcode`.
/// What: forwards `args` to `tool.execute()` and maps `is_error()` /
/// `content()` onto the outcome. `PmBridgeTool::execute` already validates the
/// required `task` argument (missing/empty → recoverable error), which surfaces
/// here as `isError:true`.
/// Test: `dispatch_task_missing_argument_is_error` (through `dispatch`) and
/// `dispatch_task_forwards_to_backend` (through this fn with a RecordingBackend).
async fn dispatch_task_outcome(tool: &PmBridgeTool, args: Value) -> ToolCallOutcome {
    let result = tool.execute(args).await;
    ToolCallOutcome {
        is_error: result.is_error(),
        text: result.content().to_string(),
    }
}

#[cfg(test)]
mod mcp_serve_tests {
    use super::*;

    /// Build a `Request` for a method with an optional params body.
    fn req(method: &str, id: i64, params: Option<Value>) -> Request {
        Request {
            jsonrpc: Some("2.0".into()),
            id: Some(json!(id)),
            method: method.into(),
            params,
        }
    }

    /// Why: `initialize` is the MCP handshake — the client refuses to proceed
    /// unless the protocol version and serverInfo come back correctly.
    /// What: asserts the shared `initialize_response` shape is echoed with the
    /// request id, the pinned `2024-11-05` protocol version, and this crate's
    /// name/version in `serverInfo`.
    #[tokio::test]
    async fn dispatch_initialize_reports_protocol_and_server() {
        let resp = dispatch(req("initialize", 1, None)).await;
        assert!(!resp.suppress);
        assert_eq!(resp.id, Some(json!(1)));
        let result = resp.result.expect("initialize returns a result");
        assert_eq!(result["protocolVersion"], "2024-11-05");
        assert!(result["capabilities"]["tools"].is_object());
        assert_eq!(result["serverInfo"]["name"], "trusty-assistants");
        assert_eq!(result["serverInfo"]["version"], env!("CARGO_PKG_VERSION"));
    }

    /// Why: the tool surface is the whole contract of this server; a
    /// regression that drops or renames a tool breaks every client.
    /// What: asserts `tools/list` returns both advertised tools and that it
    /// carries an object `inputSchema`.
    #[tokio::test]
    async fn dispatch_lists_the_tool() {
        let resp = dispatch(req("tools/list", 2, None)).await;
        let tools = resp.result.expect("tools/list result")["tools"].clone();
        let names: Vec<&str> = tools
            .as_array()
            .expect("tools is an array")
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["dispatch_task", "chat", "post_decision"]);
        for t in tools.as_array().unwrap() {
            assert!(t["inputSchema"].is_object(), "each tool has an inputSchema");
        }
    }

    /// Why: an unknown tool name must fail soft (surfaced to the client as a
    /// tool error), not panic or 500 the loop.
    /// What: calls a bogus tool and asserts `isError:true` with a descriptive
    /// text payload.
    #[tokio::test]
    async fn dispatch_unknown_tool_is_soft_error() {
        let params = json!({ "name": "does_not_exist", "arguments": {} });
        let resp = dispatch(req("tools/call", 4, Some(params))).await;
        let result = resp.result.expect("tools/call result");
        assert_eq!(result["isError"], true);
        assert!(
            result["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("unknown tool")
        );
    }

    /// Why: `dispatch_task` requires a `task` argument; a call that omits it
    /// must fail SOFT (a `tools/call` result with `isError:true`), not panic or
    /// spawn a backend. This is the argument-validation path
    /// (`PmBridgeTool::execute`'s guard) reached end-to-end through `dispatch`,
    /// and it short-circuits before any subprocess is spawned.
    /// What: calls `dispatch_task` with empty arguments and asserts the error
    /// envelope carries the "missing 'task'" message.
    #[tokio::test]
    async fn dispatch_task_missing_argument_is_error() {
        let params = json!({ "name": "dispatch_task", "arguments": {} });
        let resp = dispatch(req("tools/call", 7, Some(params))).await;
        let result = resp.result.expect("tools/call result");
        assert_eq!(result["isError"], true);
        assert!(
            result["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("missing 'task'")
        );
    }

    /// Why: proves the `dispatch_task` execution path — argument forwarding and
    /// success-result mapping — via the same DI seam `pm_bridge_tests.rs` uses,
    /// without spawning `tm`/`tcode`.
    /// What: builds a `PmBridgeTool` over a `RecordingBackend` that echoes a
    /// fixed transcript, drives it through [`dispatch_task_outcome`], and
    /// asserts the backend saw the task and the outcome is a non-error carrying
    /// the transcript.
    #[tokio::test]
    async fn dispatch_task_forwards_to_backend() {
        use crate::intent::route::BridgeRoute;
        use crate::tools::pm_bridge_backend::PmBridgeBackend;
        use std::sync::Mutex;

        struct RecordingBackend {
            seen: Mutex<Vec<String>>,
        }
        #[async_trait::async_trait]
        impl PmBridgeBackend for RecordingBackend {
            async fn run(
                &self,
                _route: BridgeRoute,
                _target: Option<&str>,
                task: &str,
            ) -> anyhow::Result<String> {
                self.seen.lock().unwrap().push(task.to_string());
                Ok("backend transcript".into())
            }
        }

        let backend = Arc::new(RecordingBackend {
            seen: Mutex::new(Vec::new()),
        });
        let tool = PmBridgeTool::new(backend.clone());
        let outcome = dispatch_task_outcome(&tool, json!({ "task": "check the backlog" })).await;

        assert!(!outcome.is_error, "expected success: {}", outcome.text);
        assert_eq!(outcome.text, "backend transcript");
        let seen = backend.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0], "check the backlog");
    }

    /// A temp assistants root holding the instance `izzie`.
    fn root_with_izzie() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("izzie");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("instructions.md"), "You are Izzie.\n").unwrap();
        root
    }

    /// Every path under `dir`, sorted, so a test can prove nothing was added.
    fn tree(dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut stack = vec![dir.to_path_buf()];
        while let Some(d) = stack.pop() {
            for entry in std::fs::read_dir(&d).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    stack.push(path.clone());
                }
                out.push(path);
            }
        }
        out.sort();
        out
    }

    /// Why: #12453 M23 — only the Architect posts decisions; any other origin,
    /// or an unknown one, is refused before a thread file exists.
    /// What: posts with `owner`, `task` and `bogus` to a real instance and
    /// asserts each is an error and the root's tree is unchanged.
    #[tokio::test]
    async fn post_decision_refuses_a_bad_origin_and_writes_nothing() {
        let root = root_with_izzie();
        let before = tree(root.path());
        let launcher = crate::ask::daemon::DaemonLauncher::program("/nonexistent/ta");
        for origin in ["owner", "task", "bogus", "Architect"] {
            let args =
                json!({"origin": origin, "instance": "izzie", "key": "k1", "decision": "Ship it."});
            let err = post_decision_in(Some(root.path()), args, &launcher)
                .await
                .unwrap_err();
            assert!(err.to_string().contains(origin), "{origin}: {err}");
        }
        assert_eq!(tree(root.path()), before, "a refused origin wrote nothing");
    }

    /// Why: #12453 M23 — any assistant id works, but an unknown one is refused
    /// through `resolve_home` with nothing written.
    /// What: posts an `architect` decision to `ghost` and `../x` and asserts
    /// each is an error naming the id, and the root's tree is unchanged.
    #[tokio::test]
    async fn post_decision_refuses_an_unknown_instance_and_writes_nothing() {
        let root = root_with_izzie();
        let before = tree(root.path());
        let launcher = crate::ask::daemon::DaemonLauncher::program("/nonexistent/ta");
        for instance in ["ghost", "../x"] {
            let args = json!({"origin": "architect", "instance": instance, "key": "k1", "decision": "Ship it."});
            let err = post_decision_in(Some(root.path()), args, &launcher)
                .await
                .unwrap_err();
            if instance == "ghost" {
                assert!(
                    err.to_string()
                        .contains("unknown assistant instance `ghost`"),
                    "{err}"
                );
            }
        }
        assert_eq!(
            tree(root.path()),
            before,
            "an unknown instance wrote nothing"
        );
    }

    /// Why: #14124 — a decision aimed at `architect` is refused with the relay
    /// refusal, not the launcher's failure, and nothing is written.
    #[tokio::test]
    async fn post_decision_refuses_the_relay_only_instance_and_writes_nothing() {
        let root = root_with_izzie();
        let home = root.path().join("architect");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("instructions.md"), "You relay.\n").unwrap();
        let before = tree(root.path());
        let launcher = crate::ask::daemon::DaemonLauncher::program("/nonexistent/ta");
        for instance in ["architect", " architect "] {
            let args = json!({"origin": "architect", "instance": instance, "key": "k1", "decision": "Ship it."});
            let err = post_decision_in(Some(root.path()), args, &launcher)
                .await
                .unwrap_err()
                .to_string();
            assert!(
                err.contains("reached only through the Architect relay"),
                "{err}"
            );
            assert!(!err.contains("Ship it."), "{err}");
        }
        assert_eq!(tree(root.path()), before, "a refused post wrote nothing");
    }

    /// Why: JSON-RPC requires unknown methods to return a `-32601` error rather
    /// than being silently dropped — clients depend on the error to detect an
    /// unsupported capability.
    /// What: asserts an unrecognised method yields a `METHOD_NOT_FOUND` error
    /// carrying the request id.
    #[tokio::test]
    async fn dispatch_unknown_method_errors() {
        let resp = dispatch(req("frobnicate", 5, None)).await;
        assert!(resp.result.is_none());
        let err = resp.error.expect("unknown method returns an error");
        assert_eq!(err.code, error_codes::METHOD_NOT_FOUND);
        assert_eq!(resp.id, Some(json!(5)));
    }

    /// Why: `run_stdio_loop` decides whether to write a reply from
    /// `Response::suppress`; a notification that produced a normal response
    /// would put an unexpected line on the wire and desync the client.
    /// What: asserts `notifications/initialized` is suppressed.
    #[tokio::test]
    async fn dispatch_suppresses_notifications() {
        let resp = dispatch(req("notifications/initialized", 6, None)).await;
        assert!(resp.suppress, "notifications must not produce a wire reply");
    }
}
