//! The MCP stdio server's request handler.
//!
//! Why (#13950): agents convert documents through MCP; the handler is a
//! plain function so tests drive it without a process.
//! What: [`Server::handle`] answers `initialize` (server info carries
//! `allowed_roots`), `ping`, `tools/list` and `tools/call`. There is one
//! tool, `convert_to_markdown`, taking `path` (inside an allowed root,
//! relative paths against the first root) and an optional `format`. The
//! file is opened and checked by [`Roots::open`], and the bytes are read from
//! that handle, at most the converter's size limit. No tool
//! fetches a URL or touches the network. Notifications get no answer.
//! [`serve_stdio`] runs the handler on stdin and stdout; the CLI's `mcp`
//! subcommand calls it.
//! Test: `tests/mcp.rs`

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Value, json};
use trusty_mcp::{Request, Response, error_codes, initialize_response};

use crate::roots::Roots;
use crate::{Format, MarkdownConverter};

/// The server's only tool.
pub const TOOL: &str = "convert_to_markdown";

/// The MCP server state: a converter and the allowed roots.
#[derive(Debug)]
pub struct Server {
    converter: MarkdownConverter,
    roots: Roots,
}

impl Server {
    /// A server converting with `converter`, reading only under `roots`.
    pub fn new(converter: MarkdownConverter, roots: Roots) -> Self {
        Server { converter, roots }
    }

    /// The allowed roots, for the start-up line and server info.
    pub fn roots(&self) -> &[PathBuf] {
        self.roots.dirs()
    }

    fn roots_json(&self) -> Value {
        json!(
            self.roots()
                .iter()
                .map(|r| r.display().to_string())
                .collect::<Vec<_>>()
        )
    }

    /// Answers one JSON-RPC request.
    pub fn handle(&self, req: Request) -> Response {
        let id = req.id.clone();
        if id.is_none() {
            return Response::suppressed();
        }
        match req.method.as_str() {
            "initialize" => Response::ok(
                id,
                initialize_response(
                    "trusty-markdown",
                    env!("CARGO_PKG_VERSION"),
                    Some(json!({ "allowed_roots": self.roots_json() })),
                ),
            ),
            "ping" => Response::ok(id, json!({})),
            "tools/list" => Response::ok(id, json!({ "tools": [self.tool_schema()] })),
            "tools/call" => self.call(id, req.params.unwrap_or(Value::Null)),
            other => Response::err(
                id,
                error_codes::METHOD_NOT_FOUND,
                format!("unknown method `{other}`"),
            ),
        }
    }

    fn tool_schema(&self) -> Value {
        let roots: Vec<String> = self
            .roots()
            .iter()
            .map(|r| r.display().to_string())
            .collect();
        let formats: Vec<&str> = Format::ALL.iter().map(|f| f.name()).collect();
        json!({
            "name": TOOL,
            "description": format!(
                "Convert a local file to Markdown. Reads only files inside the allowed roots \
                 ({}); a relative path is taken against the first. Paths outside them, \
                 including through symlinks, are refused. No URLs and no network access.",
                roots.join(", ")
            ),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "File inside an allowed root." },
                    "format": {
                        "type": "string",
                        "enum": formats,
                        "description": "Override the format the extension names."
                    }
                },
                "required": ["path"],
                "additionalProperties": false
            }
        })
    }

    fn call(&self, id: Option<Value>, params: Value) -> Response {
        let name = params.get("name").and_then(Value::as_str).unwrap_or("");
        if name != TOOL {
            return Response::err(
                id,
                error_codes::INVALID_PARAMS,
                format!("unknown tool `{name}`; the only tool is `{TOOL}`"),
            );
        }
        let args = params.get("arguments").cloned().unwrap_or(Value::Null);
        let Some(path) = args.get("path").and_then(Value::as_str) else {
            return Response::err(
                id,
                error_codes::INVALID_PARAMS,
                "`path` (string) is required",
            );
        };
        let format = match args.get("format").and_then(Value::as_str) {
            None => None,
            Some(f) => match Format::from_name(f) {
                Some(f) => Some(f),
                None => {
                    return Response::err(
                        id,
                        error_codes::INVALID_PARAMS,
                        format!("unknown format `{f}`"),
                    );
                }
            },
        };
        let result = match self.roots.open(path) {
            Err(refusal) => Err((refusal.kind(), refusal.to_string())),
            Ok((real, file)) => self
                .converter
                .convert_file(file, &real, format)
                .map_err(|e| (e.kind(), e.to_string())),
        };
        let (text, is_error) = match result {
            Ok(md) => (md, false),
            Err((kind, message)) => (format!("{kind}: {message}"), true),
        };
        Response::ok(
            id,
            json!({ "content": [{ "type": "text", "text": text }], "isError": is_error }),
        )
    }
}

/// Why (#13950): one binary, so the MCP server is the CLI's `mcp`
/// subcommand (Architect ruling) rather than a second executable.
/// What: serves `server` as JSON-RPC lines on stdin and stdout until stdin
/// closes, each request on a blocking thread. It opens no socket.
/// Errors: the runtime cannot start, or stdin/stdout fail.
/// Test: `stdio_server_answers_over_a_pipe`
pub fn serve_stdio(server: Server) -> Result<(), String> {
    let server = Arc::new(server);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .build()
        .map_err(|e| format!("runtime: {e}"))?;
    runtime
        .block_on(trusty_mcp::run_stdio_loop(move |req| {
            let server = Arc::clone(&server);
            async move {
                let id = req.id.clone();
                tokio::task::spawn_blocking(move || server.handle(req))
                    .await
                    .unwrap_or_else(|e| {
                        Response::err(
                            id,
                            error_codes::INTERNAL_ERROR,
                            format!("handler failed: {e}"),
                        )
                    })
            }
        }))
        .map_err(|e| e.to_string())
}
