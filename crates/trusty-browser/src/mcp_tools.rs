//! The MCP tools of both modes: signatures, frames and call results.
//!
//! Why: each Python tool function (`page_tools.py`, `agent_mcp.py`) fixes
//! its parameters, the order of the fields in its `agent.sock` frame, and the
//! result FastMCP builds from its return value or exception.
//! What: [`CONNECT`] and [`WORKFLOW`] list every tool with its [`Field`]s
//! and frame layout. [`Server::call_tool`] validates, builds the frame
//! (`request_id` defaulted to a fresh uuid4, `modifiers` to `[]`, `paths`
//! read into `files`), sends it, and renders the `CallToolResult`. The
//! `tools/list` answers are static JSON captured from Python
//! (`mcp_connect_tools.json`, `mcp_workflow_tools.json`).
//! Test: `tools_list_and_initialize_are_byte_identical`,
//! `connect_exchange_replays_byte_identically` in `tests/parity_mcp.rs`.

use std::path::PathBuf;

use crate::entropy::{OsEntropy, uuid4};
use crate::mcp_args::{Default as D, Field, Kind as K, field, validate};
use crate::mcp_session::{CodeSession, WorkflowWire};
use crate::mcp_upload::{local, upload_files};
use crate::pyjson::Json;

/// Connect mode's `tools/list` result.
pub const CONNECT_TOOLS: &str = include_str!("mcp_connect_tools.json");
/// Workflow mode's `tools/list` result.
pub const WORKFLOW_TOOLS: &str = include_str!("mcp_workflow_tools.json");

/// One tool: its name, parameters, broker op and frame field order.
#[derive(Debug)]
pub struct Tool {
    /// The MCP tool name.
    pub name: &'static str,
    /// The function's parameters, in declaration order.
    pub fields: &'static [Field],
    /// The `agent.sock` op (`""` for session tools handled locally).
    pub op: &'static str,
    /// Frame field names after `op`; `files` is built from `paths`.
    pub frame: &'static [&'static str],
}

const LEASE: Field = field("lease", K::Str, D::Required);
const REF: Field = field("ref", K::Str, D::Required);
const RID: Field = field("request_id", K::OptStr, D::Null);
const CAPTURE: Field = field("capture_id", K::Str, D::Required);
const X: Field = field("x", K::Int, D::Required);
const Y: Field = field("y", K::Int, D::Required);
const ATTRIBUTES: Field = field("attributes", K::Bool, D::Bool(false));

const fn tool(
    name: &'static str,
    fields: &'static [Field],
    op: &'static str,
    frame: &'static [&'static str],
) -> Tool {
    Tool {
        name,
        fields,
        op,
        frame,
    }
}

/// Connect mode, in Python's registration order.
pub const CONNECT: &[Tool] = &[
    tool("browser_profiles", &[], "", &[]),
    tool(
        "browser_connect",
        &[field("profile", K::OptStr, D::Null)],
        "",
        &[],
    ),
    tool("browser_disconnect", &[], "", &[]),
    tool("browser_tabs", &[], "tabs", &[]),
    tool(
        "browser_select",
        &[field("tab", K::Int, D::Required)],
        "select",
        &["tab"],
    ),
    // #14813: a lease fixed to the page the owner attached to a panel message.
    tool(
        "browser_panel_page",
        &[field("row_id", K::Str, D::Required)],
        crate::panel_open::OP,
        &["row_id"],
    ),
    // #14815: that lease, once, to one named session.
    tool(
        "browser_handoff",
        &[LEASE, field("to", K::Str, D::Required)],
        crate::handoffs::OFFER,
        &["lease", "to"],
    ),
    tool(
        "browser_accept_handoff",
        &[field("code", K::Str, D::Required)],
        crate::handoffs::ACCEPT,
        &["code"],
    ),
    tool("browser_switch", &[LEASE], "switch", &["lease"]),
    tool(
        "page_read",
        &[
            LEASE,
            field("scope_ref", K::OptStr, D::Null),
            field("max_chars", K::Int, D::Int(50000)),
            field("viewport_only", K::Bool, D::Bool(false)),
            field("include_text", K::Bool, D::Bool(false)),
            ATTRIBUTES,
        ],
        "page_read",
        &[
            "lease",
            "scope_ref",
            "max_chars",
            "viewport_only",
            "include_text",
            "attributes",
        ],
    ),
    tool(
        "page_find",
        &[
            LEASE,
            field("role", K::OptStr, D::Null),
            field("name", K::OptStr, D::Null),
            field("text", K::OptStr, D::Null),
            field("within_ref", K::OptStr, D::Null),
            field("limit", K::Int, D::Int(10)),
            ATTRIBUTES,
        ],
        "page_find",
        &[
            "lease",
            "role",
            "name",
            "text",
            "within_ref",
            "limit",
            "attributes",
        ],
    ),
    tool(
        "page_click",
        &[LEASE, REF, RID, field("dialog", K::Str, D::Str("dismiss"))],
        "page_click",
        &["lease", "ref", "request_id", "dialog"],
    ),
    tool(
        "page_hover",
        &[LEASE, REF, RID],
        "page_hover",
        &["lease", "ref", "request_id"],
    ),
    tool(
        "page_drag",
        &[LEASE, REF, field("target", K::Str, D::Required), RID],
        "page_drag",
        &["lease", "ref", "target", "request_id"],
    ),
    tool(
        "page_type",
        &[LEASE, REF, field("text", K::Str, D::Required), RID],
        "page_type",
        &["lease", "ref", "text", "request_id"],
    ),
    // #14053: one edit of a named text range in a rich-text editor.
    tool(
        "page_replace_text",
        &[
            LEASE,
            REF,
            field("find", K::Str, D::Required),
            field("replace", K::Str, D::Required),
            field("occurrence", K::OptInt, D::Null),
            RID,
        ],
        "page_replace_text",
        &[
            "lease",
            "ref",
            "find",
            "replace",
            "occurrence",
            "request_id",
        ],
    ),
    tool(
        "page_scroll",
        &[
            LEASE,
            RID,
            field("to", K::Str, D::Str("down")),
            field("ref", K::OptStr, D::Null),
            field("wait_ms", K::Int, D::Int(1000)),
        ],
        "page_scroll",
        &["lease", "to", "ref", "wait_ms", "request_id"],
    ),
    tool(
        "page_press",
        &[
            LEASE,
            field("key", K::Str, D::Required),
            RID,
            field("ref", K::OptStr, D::Null),
            field("modifiers", K::OptListStr, D::Null),
        ],
        "page_press",
        &["lease", "ref", "key", "modifiers", "request_id"],
    ),
    tool(
        "page_select",
        &[LEASE, REF, field("value", K::Str, D::Required), RID],
        "page_select",
        &["lease", "ref", "value", "request_id"],
    ),
    tool(
        "page_navigate",
        &[LEASE, field("url", K::Str, D::Required), RID],
        "page_navigate",
        &["lease", "url", "request_id"],
    ),
    tool(
        "page_back",
        &[LEASE, RID],
        "page_back",
        &["lease", "request_id"],
    ),
    tool(
        "page_forward",
        &[LEASE, RID],
        "page_forward",
        &["lease", "request_id"],
    ),
    tool(
        "page_reload",
        &[LEASE, RID],
        "page_reload",
        &["lease", "request_id"],
    ),
    tool(
        "page_upload",
        &[LEASE, REF, field("paths", K::ListStr, D::Required), RID],
        "page_upload",
        &["lease", "ref", "files", "request_id"],
    ),
    tool("page_downloads", &[LEASE], "page_downloads", &["lease"]),
    // #11371: the full emulation state; the defaults reset it.
    tool(
        "page_emulate",
        &[
            LEASE,
            field("javascript", K::Bool, D::Bool(true)),
            field("color_scheme", K::OptStr, D::Null),
            field("width", K::Int, D::Int(0)),
            field("height", K::Int, D::Int(0)),
        ],
        "page_emulate",
        &["lease", "javascript", "color_scheme", "width", "height"],
    ),
    // #14102: extra request headers for one origin; `mcp_headers` builds the frame.
    tool(
        crate::headers::OP,
        &[
            LEASE,
            field("origin", K::OptStr, D::Null),
            field("headers", K::ListObject, D::Required),
        ],
        crate::headers::OP,
        &["lease", "origin", "headers"],
    ),
    // #11208: open a tab already leased to this session; close only one it opened.
    tool(
        "browser_open_tab",
        &[field("url", K::Str, D::Required), RID],
        "open_tab",
        &["url", "request_id"],
    ),
    tool(
        "browser_close_tab",
        &[field("tab", K::Int, D::Required), RID],
        "close_tab",
        &["tab", "request_id"],
    ),
    // #12977: close this profile's orphaned tabs that no session leases.
    tool(
        "browser_close_orphans",
        &[field("tabs", K::OptListInt, D::Null), RID],
        "close_orphans",
        &["tabs", "request_id"],
    ),
    // #11211: a viewport PNG with a capture_id; coordinate input in that image's pixels.
    tool("page_screenshot", &[LEASE], "page_screenshot", &["lease"]),
    tool(
        "page_click_at",
        &[LEASE, CAPTURE, X, Y, RID],
        "page_click_at",
        &["lease", "capture_id", "x", "y", "request_id"],
    ),
    tool(
        "page_type_at",
        &[
            LEASE,
            CAPTURE,
            X,
            Y,
            field("text", K::Str, D::Required),
            RID,
        ],
        "page_type_at",
        &["lease", "capture_id", "x", "y", "text", "request_id"],
    ),
    // #13486: read-only rendering timings; settings are data only (DOC-97 5.2).
    tool(
        "page_timing",
        &[
            LEASE,
            field("kinds", K::OptListStr, D::Null),
            field("window_ms", K::Int, D::Int(0)),
            field("max_entries", K::Int, D::Int(50)),
            field("focus_emulation", K::Bool, D::Bool(false)),
            field("trace_id", K::OptStr, D::Null),
        ],
        "page_timing",
        &[
            "lease",
            "kinds",
            "window_ms",
            "max_entries",
            "focus_emulation",
            "trace_id",
        ],
    ),
    // #13580: network capture to a private JSONL file; the result is a summary only.
    tool(
        "page_capture_network",
        &[
            LEASE,
            field("window_ms", K::Int, D::Int(10_000)),
            field("until", K::Str, D::Str("idle")),
            field("include_bodies", K::Bool, D::Bool(false)),
            field("url_filter", K::OptStr, D::Null),
            field("max_body_bytes", K::Int, D::Int(2_097_152)),
            field("out_path", K::OptStr, D::Null),
            field("trace_id", K::OptStr, D::Null),
            field("reload", K::Bool, D::Bool(false)),
        ],
        "page_capture_network",
        &[
            "lease",
            "window_ms",
            "until",
            "include_bodies",
            "url_filter",
            "max_body_bytes",
            "out_path",
            "trace_id",
            "reload",
        ],
    ),
    // #11213: the leased tab's console, script errors and failed requests.
    tool(
        "browser_console_read",
        &[
            LEASE,
            field("window_ms", K::Int, D::Int(1_000)),
            field("max_entries", K::Int, D::Int(100)),
            field("reload", K::Bool, D::Bool(false)),
        ],
        crate::pages_console::OP,
        &["lease", "window_ms", "max_entries", "reload"],
    ),
    // #14814: the full DOM of the page the owner attached, in pages.
    tool(
        crate::pages_dom::OP,
        &[
            LEASE,
            field("cursor", K::OptStr, D::Null),
            field("max_chars", K::Int, D::Int(50_000)),
        ],
        crate::pages_dom::OP,
        &["lease", "cursor", "max_chars"],
    ),
    tool("browser_release", &[LEASE], "release", &["lease"]),
];

/// Workflow mode (`add_tab_tools`).
pub const WORKFLOW: &[Tool] = &[
    tool("browser_claim", &[], "claim", &[]),
    tool(
        "browser_snapshot",
        &[LEASE, RID],
        "snapshot",
        &["lease", "request_id"],
    ),
    tool(
        "browser_click",
        &[LEASE, field("marker", K::Str, D::Required), RID],
        "click",
        &["lease", "request_id", "marker"],
    ),
    tool("browser_release", &[LEASE], "release", &["lease"]),
];

/// Which agent.sock client the server holds.
#[derive(Debug)]
pub enum Mode {
    /// `run_codes`: a session opened by `browser_connect`, and the upload root.
    Connect(CodeSession, Option<PathBuf>),
    /// `run`: the workflow ticket's connection.
    Workflow(WorkflowWire),
}

/// The server state behind `tools/call`.
#[derive(Debug)]
pub struct Server {
    /// The mode and its client.
    pub mode: Mode,
}

/// A tool's outcome: `Ok` is the structured result, `Err` the error text.
pub type Outcome = Result<Json, String>;

fn error_text(tool: &str, frame: &Json) -> String {
    // Python `Refused`: one compact ensure_ascii JSON frame.
    format!(
        "Error executing tool {tool}: {}",
        frame.dumps(true).unwrap_or_default()
    )
}

impl Server {
    /// The tool table of this mode.
    pub fn tools(&self) -> &'static [Tool] {
        match self.mode {
            Mode::Connect(..) => CONNECT,
            Mode::Workflow(_) => WORKFLOW,
        }
    }

    /// Run one tool call. `Err` carries the full `CallToolResult` error text.
    ///
    /// Why/What: see the module doc. `Unknown tool: <name>` has no prefix,
    /// like FastMCP's `ToolError`.
    /// Test: `connect_exchange_replays_byte_identically`.
    pub fn call_tool(&mut self, name: &str, args: &Json) -> Outcome {
        let Some(tool) = self.tools().iter().find(|t| t.name == name) else {
            return Err(format!("Unknown tool: {name}"));
        };
        // #13486: page_timing's settings are data only; an argument it does not list is refused, not dropped.
        // #13580: so are page_capture_network's.
        // #11213, #14814: and browser_console_read's and page_dom's.
        if matches!(
            tool.name,
            "page_timing" | "page_capture_network" | "browser_console_read" | "page_dom"
        ) && let Json::Object(items) = args
            && let Some((key, _)) = items
                .iter()
                .find(|(k, _)| tool.fields.iter().all(|f| f.name != k.as_str()))
        {
            let text = format!("{} takes only the settings it lists", tool.name);
            let mut refusal = local("InvalidRequest", &text);
            refusal.insert("field", Json::from(key.as_str()));
            return Err(error_text(name, &refusal));
        }
        // #14102: a header value is a secret, so its grants are made here and no error repeats an argument.
        if tool.name == crate::headers::OP
            && let Mode::Connect(session, _) = &mut self.mode
        {
            let result = crate::mcp_headers::call(session, tool.fields, args);
            return result.map_err(|frame| error_text(name, &frame));
        }
        let values = validate(tool.name, tool.fields, args)
            .map_err(|e| format!("Error executing tool {name}: {e}"))?;
        let get = |k: &str| values.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone());
        match &mut self.mode {
            Mode::Connect(session, root) => {
                let result = match tool.name {
                    "browser_profiles" => session.profiles(),
                    "browser_disconnect" => Ok(session.disconnect()),
                    "browser_connect" => match get("profile") {
                        Some(Json::Str(p)) if p.is_empty() => Err(local(
                            "InvalidRequest",
                            "profile must be a non-empty string",
                        )),
                        Some(Json::Str(p)) => session.connect(Some(&p)),
                        _ => session.connect(None),
                    },
                    _ => match frame_fields(tool, &get, root.as_deref()) {
                        Ok(fields) => session.call(tool.op, fields),
                        Err(refusal) => Err(refusal),
                    },
                };
                result.map_err(|frame| error_text(name, &frame))
            }
            Mode::Workflow(wire) => {
                let fields = frame_fields(tool, &get, None).map_err(|f| error_text(name, &f))?;
                wire.call(tool.op, fields)
                    .map_err(|e| format!("Error executing tool {name}: {e}"))
            }
        }
    }
}

/// The frame fields after `op`, in Python's keyword order; `attributes` only when true.
fn frame_fields(
    tool: &Tool,
    get: &dyn Fn(&str) -> Option<Json>,
    root: Option<&std::path::Path>,
) -> Result<Vec<(&'static str, Json)>, Json> {
    let mut out = Vec::new();
    for key in tool.frame {
        let value = match *key {
            "files" => upload_files(&get("paths").unwrap_or(Json::Null), root)?,
            "request_id" => match get("request_id") {
                Some(Json::Null) | None => Json::Str(uuid4(&OsEntropy)),
                Some(v) => v,
            },
            "modifiers" => match get("modifiers") {
                Some(Json::Null) | None => Json::Array(Vec::new()),
                Some(v) => v,
            },
            k => get(k).unwrap_or(Json::Null),
        };
        // #12777: an older broker refuses the key.
        if *key != "attributes" || value == Json::Bool(true) {
            out.push((*key, value));
        }
    }
    Ok(out)
}
