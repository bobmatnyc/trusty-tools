//! The `service_directory` tool: what a local Trusty service is, its live
//! health, and what this assistant may do with it (#12453).
//!
//! Why: asked "what is the event service?", an assistant had nothing to read
//! and guessed. The answer must come from a tool call in that turn, and the
//! service's health must stay apart from what this assistant may do with it.
//! What: [`SERVICES`] is the table of ids, everyday names and purposes.
//! [`ServiceDirectory`] answers one JSON object: per service its `health`
//! (read in this call; `trusty-events` through `events.health`, every other
//! row second-hand through `console.fleet_status`) and its `may_do` (this
//! turn's registered `mcp__<id>__*` tools). It prints no environment value,
//! URL, hint, peer error text or absolute path; an unreachable socket is named
//! relative to the data directory. One exception (#12972): a refused
//! `TRUSTY_EVENTS_SOCKET` is named with the helper's bounded reason, which
//! quotes that variable's value only when it is an absolute path.
//! Test: `super::tests::service_directory_tests` — the whole module.

pub(crate) mod health;

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};
use trusty_common::console_rpc::{ConsoleFleetStatus, METHOD_FLEET_STATUS};
use trusty_common::control_bus::{
    EVENTS_HEALTH_OK, EVENTS_SERVICE, EventsHealth, METHOD_EVENTS_HEALTH, TRUSTY_EVENTS_SOCKET_ENV,
};

use health::{EventsSocket, Probe, ReadFailure, read_unary};

/// The tool's name.
pub(crate) const SERVICE_DIRECTORY_TOOL_NAME: &str = "service_directory";

/// The event bus socket, named relative to the data directory.
pub(crate) const EVENTS_SOCKET_LABEL: &str = "<data dir>/trusty-events/trusty-events.sock";

/// The console socket, named relative to the data directory.
const CONSOLE_SOCKET_LABEL: &str = "<data dir>/trusty-console/trusty-console.sock";

/// One known local service.
pub(crate) struct Service {
    /// The service id, as the console roster and MCP server names spell it.
    pub id: &'static str,
    /// The everyday names a user may say for it.
    pub names: &'static [&'static str],
    /// One line on what it is.
    pub purpose: &'static str,
}

/// Every service the tool knows. Public product descriptions only.
pub(crate) const SERVICES: &[Service] = &[
    Service {
        id: EVENTS_SERVICE,
        names: &["event service", "event bus", "events daemon"],
        purpose: "Trusty's local event bus: producers publish harness events, and readers \
                  subscribe to live or retained events.",
    },
    Service {
        id: "trusty-console",
        names: &["console", "service console"],
        purpose: "Keeps the roster of local Trusty services and their observed status.",
    },
    Service {
        id: "trusty-memory",
        names: &["memory service", "memory"],
        purpose: "Stores and retrieves memories scoped to a palace.",
    },
    Service {
        id: "trusty-search",
        names: &["search service", "code search"],
        purpose: "Indexes project content and searches the configured indexes.",
    },
    Service {
        id: "trusty-mpm",
        names: &["project manager", "mpm", "fleet manager"],
        purpose: "Manages projects, PM sessions and the local fleet.",
    },
    Service {
        id: "trusty-review",
        names: &["review service", "code review"],
        purpose: "Provides code review.",
    },
    Service {
        id: "trusty-analyze",
        names: &["analysis service", "code analysis"],
        purpose: "Provides source code analysis.",
    },
];

/// The read-only `service_directory` tool, built for one ask.
///
/// Why: registered inside [`super::tools::build_registry_bound`], so the gate
/// that governs every ask tool governs it, and it sees that turn's registry.
/// What: holds the registry's tool names (the route `about_me` takes) and the
/// [`Probe`]; each call reads health afresh and answers [`render`].
/// Test: `super::tests::service_directory_tests::may_do_lists_this_registrys_tools_for_the_service`,
/// `super::tests::service_directory_tests::a_turn_asking_for_the_event_service_records_the_call`.
pub(crate) struct ServiceDirectory {
    tools: Vec<String>,
    probe: Probe,
}

impl ServiceDirectory {
    /// The tool over `registry`, reading this process's sockets.
    pub(crate) fn live(registry: &ToolRegistry) -> Self {
        Self::new(registry, Probe::live())
    }

    /// The tool over `registry`, reading through `probe`.
    ///
    /// Test: `super::tests::service_directory_tests::may_do_lists_this_registrys_tools_for_the_service`.
    pub(crate) fn new(registry: &ToolRegistry, probe: Probe) -> Self {
        let mut tools: Vec<String> = registry
            .schemas()
            .iter()
            .filter_map(|s| s["function"]["name"].as_str().map(str::to_string))
            .collect();
        tools.sort();
        tools.dedup();
        Self { tools, probe }
    }

    /// Read both sources once, concurrently, and render the reply.
    async fn read(&self) -> Value {
        let events = async {
            let at = now();
            let read = match &self.probe.events {
                EventsSocket::At(path) => {
                    read_unary::<EventsHealth>(path, METHOD_EVENTS_HEALTH, self.probe.timeout).await
                }
                EventsSocket::Unresolved => Err(ReadFailure::SocketPathUnresolved),
                // #12972: a refused setting is its own state, never dialed.
                EventsSocket::SettingRefused(_) => Err(ReadFailure::SocketSettingRefused),
            };
            (read, at)
        };
        let console = async {
            let at = now();
            let read = match &self.probe.console {
                Some(path) => {
                    read_unary::<ConsoleFleetStatus>(path, METHOD_FLEET_STATUS, self.probe.timeout)
                        .await
                }
                None => Err(ReadFailure::SocketPathUnresolved),
            };
            (read, at)
        };
        let (events, console) = tokio::join!(events, console);
        let reason = match &self.probe.events {
            EventsSocket::SettingRefused(reason) => Some(reason.as_str()),
            EventsSocket::At(_) | EventsSocket::Unresolved => None,
        };
        render(
            &self.tools,
            self.probe.overridden,
            &events,
            reason,
            &console,
        )
    }
}

/// The current time, RFC 3339, for a `read_at` field.
fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}

/// The whole reply.
///
/// What: one row per [`SERVICES`] entry with `id`, `names`, `purpose`,
/// `health` and `may_do`, plus a `runtime` object that says whether the data
/// directory is overridden (never the directory itself). `events_reason` is
/// the bounded reason for a refused event socket setting.
/// Test: `super::tests::service_directory_tests::a_healthy_bus_is_up_with_its_source_and_time`,
/// `super::tests::service_directory_tests::an_overridden_runtime_says_so_without_the_path`.
pub(crate) fn render(
    tools: &[String],
    overridden: bool,
    events: &(Result<EventsHealth, ReadFailure>, String),
    events_reason: Option<&str>,
    console: &(Result<ConsoleFleetStatus, ReadFailure>, String),
) -> Value {
    let services: Vec<Value> = SERVICES
        .iter()
        .map(|service| {
            let health = if service.id == EVENTS_SERVICE {
                events_health(&events.0, &events.1, events_reason)
            } else {
                console_health(service.id, &console.0, &console.1)
            };
            json!({
                "id": service.id,
                "names": service.names,
                "purpose": service.purpose,
                "health": health,
                "may_do": may_do(service.id, tools),
            })
        })
        .collect();
    let mut runtime = json!({ "data_dir_overridden": overridden });
    if overridden {
        runtime["note"] = json!(
            "this runtime uses an overridden data directory; a service listening in the \
             normal data directory is not visible here"
        );
    }
    json!({
        "services": services,
        "runtime": runtime,
        "how_to_read": "`health` is read in this call and names its source; `may_do` lists \
                        the tools this assistant has in this turn. A service being up does \
                        not give this assistant a tool for it.",
    })
}

/// Printed in place of a peer `version` that is not a short plain token.
pub(crate) const UNREADABLE_VERSION: &str = "unreadable";

/// The longest peer `version` printed as is.
const MAX_VERSION_CHARS: usize = 32;

/// `version` when it is a short plain token, else [`UNREADABLE_VERSION`].
///
/// Why: the version is the one peer string printed; it must not carry text.
/// What: 1 to [`MAX_VERSION_CHARS`] ASCII letters, digits, `.`, `-` or `+`.
/// Test: `super::tests::service_directory_tests::a_hostile_version_is_replaced_by_a_fixed_word`.
fn version_token(version: &str) -> &str {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+');
    if !version.is_empty() && version.len() <= MAX_VERSION_CHARS && version.chars().all(plain) {
        version
    } else {
        UNREADABLE_VERSION
    }
}

/// The `health` part of the `trusty-events` row, read directly.
///
/// What: `up` only for an ok reply that names the event service; a reply
/// naming another service is `wrong_service`, a non-ok one
/// `reported_not_ok`. Neither echoes the peer's status or service text. A
/// refused setting names [`TRUSTY_EVENTS_SOCKET_ENV`] and `reason`.
/// Test: `super::tests::service_directory_tests::a_not_ok_reply_is_never_up`,
/// `super::tests::service_directory_tests::an_ok_reply_from_another_service_is_never_up`,
/// `super::tests::service_directory_tests::a_bad_events_socket_setting_is_named`.
fn events_health(
    read: &Result<EventsHealth, ReadFailure>,
    at: &str,
    reason: Option<&str>,
) -> Value {
    let mut out = json!({ "source": METHOD_EVENTS_HEALTH, "read": "direct", "read_at": at });
    match read {
        // #12453: only the event bus itself may report the event bus up.
        Ok(h) if h.service != EVENTS_SERVICE => {
            out["state"] = json!("wrong_service");
            out["meaning"] = json!("the socket answered as a different service");
        }
        Ok(h) if h.status == EVENTS_HEALTH_OK => {
            out["state"] = json!("up");
            // #12453: a peer string is printed only as a short plain token.
            out["version"] = json!(version_token(&h.version));
            out["uptime_secs"] = json!(h.uptime_secs);
        }
        Ok(_) => {
            out["state"] = json!("reported_not_ok");
            out["meaning"] = json!("the service answered but did not report itself healthy");
        }
        Err(failure) => {
            failure_into(&mut out, *failure, EVENTS_SOCKET_LABEL);
            // #12972: name the refused setting and the helper's bounded reason.
            if *failure == ReadFailure::SocketSettingRefused {
                out["setting"] = json!(TRUSTY_EVENTS_SOCKET_ENV);
                if let Some(reason) = reason {
                    out["reason"] = json!(reason);
                }
            }
        }
    }
    out
}

/// The `health` part of any other row, second-hand from the console.
fn console_health(id: &str, read: &Result<ConsoleFleetStatus, ReadFailure>, at: &str) -> Value {
    let mut out = json!({ "source": METHOD_FLEET_STATUS, "read": "second_hand", "read_at": at });
    match read {
        Err(failure) => {
            out["state"] = json!("console_unreachable");
            out["meaning"] =
                json!("the console could not be read, so this service was not checked");
            out["console_failure"] = json!(failure.as_str());
            if let ReadFailure::RpcError { code } = failure {
                out["rpc_error_code"] = json!(code);
            }
            if failure_names_socket(*failure) {
                out["socket"] = json!(CONSOLE_SOCKET_LABEL);
            }
        }
        Ok(status) if !status.ready => {
            out["state"] = json!("console_not_ready");
            out["meaning"] =
                json!("the console has no snapshot yet, so this service was not checked");
        }
        Ok(status) => match status.services.iter().find(|row| row.id == id) {
            None => {
                out["state"] = json!("not_in_roster");
                out["meaning"] = json!("the console's roster has no row for this service");
            }
            Some(row) => {
                out["state"] = json!("observed");
                out["observed_status"] =
                    serde_json::to_value(&row.status).unwrap_or_else(|_| json!("unknown"));
            }
        },
    }
    out
}

/// Write `failure`'s state, meaning and, where it helps, the socket label.
fn failure_into(out: &mut Value, failure: ReadFailure, socket: &str) {
    out["state"] = json!(failure.as_str());
    out["meaning"] = json!(failure.meaning());
    if let ReadFailure::RpcError { code } = failure {
        out["rpc_error_code"] = json!(code);
    }
    if failure_names_socket(failure) {
        out["socket"] = json!(socket);
    }
}

/// Whether the reader needs to know which socket was looked at.
fn failure_names_socket(failure: ReadFailure) -> bool {
    !matches!(
        failure,
        ReadFailure::SocketPathUnresolved
            | ReadFailure::SocketSettingRefused
            | ReadFailure::RpcError { .. }
            | ReadFailure::Undecodable
    )
}

/// The `may_do` part: this turn's tools served by `id` (`mcp__<id>__*`).
fn may_do(id: &str, tools: &[String]) -> Value {
    let prefix = format!("mcp__{id}__");
    let own: Vec<&str> = tools
        .iter()
        .filter(|t| t.starts_with(&prefix))
        .map(String::as_str)
        .collect();
    let summary = if own.is_empty() {
        "this assistant has no tool for this service in this turn"
    } else {
        "this assistant may call these tools for this service in this turn"
    };
    json!({ "tools": own, "summary": summary })
}

#[async_trait]
impl ToolExecutor for ServiceDirectory {
    fn name(&self) -> &str {
        SERVICE_DIRECTORY_TOOL_NAME
    }

    fn schema(&self) -> Value {
        json!({ "type": "function", "function": {
            "name": SERVICE_DIRECTORY_TOOL_NAME,
            "description": "Resolve the everyday name of a local Trusty service: what it is, its \
                            live health read in this call (with source and time), and which of \
                            your tools in this turn act on it. Read-only. Takes no arguments.",
            "parameters": { "type": "object", "properties": {}, "additionalProperties": false }
        }})
    }

    async fn execute(&self, args: Value) -> ToolResult {
        // #12453: no argument; a non-empty object is refused.
        if !args.is_null() && !args.as_object().is_some_and(|a| a.is_empty()) {
            return ToolResult::err("service_directory takes no arguments");
        }
        ToolResult::ok(self.read().await.to_string())
    }
}
