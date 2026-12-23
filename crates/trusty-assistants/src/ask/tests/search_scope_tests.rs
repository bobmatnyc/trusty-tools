//! trusty-search reads in an ask are held to the server's pinned index
//! (#13633).
//!
//! Why: every assistant shares one trusty-search daemon, which also holds each
//! assistant's `assistant-okg-*` index. Its tools take the target index from
//! the caller (`index_id`, or `project`), so an unchecked call lets one
//! assistant search another's documents.
//! What: the ask's tool list is read for index-listing and cross-index tools;
//! the registry `read_only_view_with_slack` builds is called with recording
//! stand-ins for the trusty-search tools and a pin, and each assertion reads
//! what reached them. The pin comes from the server's spawn arguments in
//! `servers.toml` ([`pin_from_servers`]); two asks run against a stdio fixture
//! to prove the engine reads it there.
//! Test: this module IS the test surface.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::mcp::composed_name;
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use super::{tool_names, unbound};
use crate::ask::slack_channels::SlackReadScope;
use crate::ask::tools::search_scope::pin_from_servers;
use crate::ask::tools::{READ_ONLY_MCP_TOOLS, is_read_only, read_only_view_with_slack};

/// The server name.
const SEARCH: &str = "trusty-search";

/// The index `trusty-search serve --index <id>` pins in these tests.
const PINNED: &str = "trusty-tools";

/// Another assistant's knowledge index, as `crate::knowledge` names one.
const FOREIGN: &str = "assistant-okg-0b1c2d3e";

/// The trusty-search reads an ask may still call; each targets one index.
const SINGLE_INDEX_READS: &[&str] = &[
    "search",
    "search_lexical",
    "search_semantic",
    "search_kg",
    "grep",
    "typeahead",
    "get_call_chain",
    "list_chunks",
];

/// trusty-search tools that list indexes, report on every index, or search
/// across them. None may be offered.
const CROSS_INDEX_TOOLS: &[&str] = &[
    "search_all",
    "list_indexes",
    "search_health",
    "index_status",
    "console_metrics",
];

/// A stand-in for one bridged trusty-search tool that records each call.
struct Recording {
    name: String,
    schema: Value,
    calls: Arc<Mutex<Vec<Value>>>,
}

#[async_trait]
impl ToolExecutor for Recording {
    fn name(&self) -> &str {
        &self.name
    }
    fn schema(&self) -> Value {
        self.schema.clone()
    }
    async fn execute(&self, args: Value) -> ToolResult {
        self.calls.lock().unwrap().push(args);
        ToolResult::ok("hit")
    }
}

/// The bridged schema of `name`. `noted` puts the `index_id` note a pinned
/// `trusty-search serve` writes (`tool_descriptors_pinned`) in the schema;
/// the ask must not read it.
fn schema(name: &str, noted: Option<&str>) -> Value {
    let index_id = match noted {
        Some(id) => format!(
            "Target index id. Defaults to this session's pinned project index ('{id}') \
             when omitted. If that index has not been built yet the call fails with \
             INDEX_NOT_READY (retryable) rather than an unknown-index error — fall back \
             to grep/find and retry later."
        ),
        None => "Target index id".to_string(),
    };
    json!({
        "type": "function",
        "function": {
            "name": name,
            "description": "[trusty-search] a read",
            "parameters": {
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "index_id": { "type": "string", "description": index_id },
                    "project": { "type": "string" },
                },
                "required": ["query", "project"],
            },
        },
    })
}

/// The ask's read-only view over every single-index read, with `noted` in
/// each schema and `pin` read from the spawn arguments; with the calls each
/// stand-in received.
fn view_with(noted: Option<&str>, pin: Option<&str>) -> (ToolRegistry, Arc<Mutex<Vec<Value>>>) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut scratch = ToolRegistry::new();
    let loaded: Vec<String> = SINGLE_INDEX_READS
        .iter()
        .map(|tool| composed_name(SEARCH, tool))
        .collect();
    for name in &loaded {
        scratch.register(Arc::new(Recording {
            name: name.clone(),
            schema: schema(name, noted),
            calls: Arc::clone(&calls),
        }));
    }
    let (view, _) = read_only_view_with_slack(
        &scratch,
        &loaded,
        &unbound(),
        "izzie",
        Ok("izzie".into()),
        SlackReadScope::Unrestricted,
        pin.map(str::to_string),
    );
    assert_eq!(
        tool_names(&view).len(),
        loaded.len(),
        "every read is offered"
    );
    (view, calls)
}

/// [`view_with`] for a server spawned with `--index` [`PINNED`].
fn pinned_view() -> (ToolRegistry, Arc<Mutex<Vec<Value>>>) {
    view_with(Some(PINNED), Some(PINNED))
}

/// What the stand-ins received, in call order.
fn forwarded(calls: &Mutex<Vec<Value>>) -> Vec<Value> {
    calls.lock().unwrap().clone()
}

/// Dispatch `args` to every single-index read; each result.
async fn call_each(view: &ToolRegistry, args: &Value) -> Vec<ToolResult> {
    let mut results = Vec::new();
    for tool in SINGLE_INDEX_READS {
        results.push(
            view.dispatch(&composed_name(SEARCH, tool), args.clone())
                .await,
        );
    }
    results
}

/// Why: #13633 criterion 1 — the ask offers no tool that lists indexes or
/// searches across them, so the model cannot learn another assistant's index
/// id or reach it by fan-out.
#[test]
fn no_tool_that_lists_or_crosses_indexes_is_offered() {
    for tool in CROSS_INDEX_TOOLS {
        let name = composed_name(SEARCH, tool);
        assert!(!is_read_only(&name), "{name} is on the allowlist");
    }
    let (_, offered) = READ_ONLY_MCP_TOOLS
        .iter()
        .find(|(server, _)| *server == SEARCH)
        .expect("trusty-search is listed");
    assert_eq!(*offered, SINGLE_INDEX_READS);

    let mut scratch = ToolRegistry::new();
    let loaded: Vec<String> = CROSS_INDEX_TOOLS
        .iter()
        .map(|tool| composed_name(SEARCH, tool))
        .collect();
    for name in &loaded {
        scratch.register(Arc::new(Recording {
            name: name.clone(),
            schema: schema(name, Some(PINNED)),
            calls: Arc::default(),
        }));
    }
    let (view, _) = read_only_view_with_slack(
        &scratch,
        &loaded,
        &unbound(),
        "izzie",
        Ok("izzie".into()),
        SlackReadScope::Unrestricted,
        Some(PINNED.to_string()),
    );
    assert!(tool_names(&view).is_empty(), "{:?}", tool_names(&view));
}

/// Why: #13633 criterion 2 — a call naming another assistant's index is
/// refused with a tool error and never reaches trusty-search; it is not
/// rewritten to the pinned index.
#[tokio::test]
async fn another_assistants_index_is_refused_and_nothing_is_forwarded() {
    let (view, calls) = pinned_view();
    let args = json!({ "query": "salary", "index_id": FOREIGN });
    for result in call_each(&view, &args).await {
        assert!(result.is_error(), "{}", result.content());
        assert!(result.content().contains("refused"), "{}", result.content());
    }
    let forwarded = forwarded(&calls);
    assert!(forwarded.is_empty(), "{forwarded:?}");
}

/// Why: #13633 — `project` resolves to an index on the daemon and outranks
/// the pin (trusty-search `resolve_target`), so any `project` is refused,
/// even one naming the pinned project.
#[tokio::test]
async fn a_project_argument_is_refused_and_nothing_is_forwarded() {
    let (view, calls) = pinned_view();
    for args in [
        json!({ "query": "salary", "project": FOREIGN }),
        json!({ "query": "salary", "project": PINNED }),
        json!({ "query": "salary", "index_id": PINNED, "project": FOREIGN }),
    ] {
        for result in call_each(&view, &args).await {
            assert!(result.is_error(), "{args}: {}", result.content());
        }
    }
    let forwarded = forwarded(&calls);
    assert!(forwarded.is_empty(), "{forwarded:?}");
}

/// Why: #13633 L1 — `project` is refused on every call, so the schema the
/// model is offered does not advertise it.
#[test]
fn the_offered_schema_does_not_advertise_project() {
    let (view, _) = pinned_view();
    for schema in view.schemas() {
        let parameters = &schema["function"]["parameters"];
        assert!(
            parameters["properties"].get("project").is_none(),
            "{schema}"
        );
        assert!(
            parameters["properties"].get("index_id").is_some(),
            "{schema}"
        );
        assert_eq!(parameters["required"], json!(["query"]), "{schema}");
    }
}

/// Why: #13633 — the pinned index stays searchable: a call with no
/// `index_id`, an empty one, or the pinned one reaches trusty-search with
/// its arguments unchanged.
#[tokio::test]
async fn the_pinned_index_or_no_index_passes_unchanged() {
    let (view, calls) = pinned_view();
    let passing = [
        json!({ "query": "okg" }),
        json!({ "query": "okg", "index_id": "" }),
        json!({ "query": "okg", "index_id": PINNED }),
    ];
    for args in &passing {
        for result in call_each(&view, args).await {
            assert!(!result.is_error(), "{args}: {}", result.content());
            assert_eq!(result.content(), "hit");
        }
    }
    let expected: Vec<Value> = passing
        .iter()
        .flat_map(|args| vec![args.clone(); SINGLE_INDEX_READS.len()])
        .collect();
    assert_eq!(forwarded(&calls), expected);
}

/// Why: #13633 Fail-Open Check — arguments the check cannot read are
/// refused, never forwarded for trusty-search to interpret.
#[tokio::test]
async fn malformed_arguments_are_refused_not_forwarded() {
    let (view, calls) = pinned_view();
    for args in [
        json!("index_id=assistant-okg-0b1c2d3e"),
        json!([FOREIGN]),
        json!({ "query": "x", "index_id": 7 }),
        json!({ "query": "x", "index_id": [PINNED] }),
        json!({ "query": "x", "index_id": { "id": FOREIGN } }),
        json!({ "query": "x", "index": FOREIGN }),
    ] {
        for result in call_each(&view, &args).await {
            assert!(result.is_error(), "{args}: {}", result.content());
        }
    }
    let forwarded = forwarded(&calls);
    assert!(forwarded.is_empty(), "{forwarded:?}");
}

/// Why: #13633 M1 — with no pin in the spawn arguments the server may sweep
/// every index for a call that names none (`grep`) or list every index id,
/// so every call is refused, whatever its arguments; nothing is forwarded.
#[tokio::test]
async fn every_search_is_refused_when_no_pin_is_configured() {
    let (view, calls) = view_with(Some(PINNED), None);
    for args in [
        json!({ "query": "okg" }),
        json!(null),
        json!({ "query": "okg", "index_id": "" }),
        json!({ "query": "okg", "index_id": PINNED }),
    ] {
        for result in call_each(&view, &args).await {
            assert!(result.is_error(), "{args}: {}", result.content());
            assert!(result.content().contains("refused"), "{}", result.content());
        }
    }
    let forwarded = forwarded(&calls);
    assert!(forwarded.is_empty(), "{forwarded:?}");
}

/// Why: #13633 M2 — the pin comes from the spawn arguments, never from the
/// server's tool descriptions: a note naming another index admits nothing,
/// and a missing or reworded note takes nothing away.
#[tokio::test]
async fn the_advertised_description_has_no_effect() {
    let (view, calls) = view_with(Some(FOREIGN), Some(PINNED));
    for result in call_each(&view, &json!({ "query": "x", "index_id": FOREIGN })).await {
        assert!(result.is_error(), "{}", result.content());
    }
    let pinned = json!({ "query": "x", "index_id": PINNED });
    for result in call_each(&view, &pinned).await {
        assert!(!result.is_error(), "{}", result.content());
    }
    assert_eq!(
        forwarded(&calls),
        vec![pinned.clone(); SINGLE_INDEX_READS.len()]
    );

    let (view, calls) = view_with(None, Some(PINNED));
    for result in call_each(&view, &pinned).await {
        assert!(!result.is_error(), "{}", result.content());
    }
    assert_eq!(forwarded(&calls), vec![pinned; SINGLE_INDEX_READS.len()]);
}

/// A `servers.toml` under `dir` whose trusty-search entry runs `command`
/// with `args`, plus `extra` lines in its transport table.
fn servers_with(dir: &Path, command: &Path, args: &[&str], extra: &str) -> PathBuf {
    let path = dir.join("servers.toml");
    let body = format!(
        "[[servers]]\nname = \"{SEARCH}\"\n[servers.transport]\ntype = \"stdio\"\n\
         command = {:?}\nargs = {}\n{extra}\n",
        command.display().to_string(),
        json!(args),
    );
    std::fs::write(&path, body).expect("write servers.toml");
    path
}

/// Why: #13633 M2 — the pin is the `--index` value the ask's own MCP config
/// spawns trusty-search with; no flag, an empty or missing value, two flags,
/// an env-only pin or no file at all is no pin.
#[test]
fn the_pin_is_read_from_the_spawn_arguments() {
    let tmp = tempfile::tempdir().unwrap();
    // #13633: an empty project, so only the shared file decides.
    let project = tmp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let command = Path::new("trusty-search");
    let cases: &[(&[&str], &str, Option<&str>)] = &[
        (&["serve", "--index", PINNED], "", Some(PINNED)),
        (&["serve", "--index=trusty-tools"], "", Some(PINNED)),
        (&["-i", PINNED, "serve"], "", Some(PINNED)),
        (&["serve"], "", None),
        (&[], "", None),
        (&["serve", "--index", ""], "", None),
        (&["serve", "--index"], "", None),
        (&["serve", "--index", PINNED, "--index", FOREIGN], "", None),
        (
            &["serve"],
            "env = { TRUSTY_INDEX = \"trusty-tools\" }",
            None,
        ),
    ];
    for (args, extra, want) in cases {
        let path = servers_with(tmp.path(), command, args, extra);
        assert_eq!(
            pin_from_servers(&path, &project).as_deref(),
            *want,
            "{args:?} {extra}"
        );
    }
    let other = tmp.path().join("other.toml");
    std::fs::write(
        &other,
        "[[servers]]\nname = \"not-search\"\n[servers.transport]\ntype = \"stdio\"\n\
         command = \"x\"\nargs = [\"serve\", \"--index\", \"trusty-tools\"]\n",
    )
    .unwrap();
    assert_eq!(
        pin_from_servers(&other, &project),
        None,
        "another server's flag"
    );
    assert_eq!(
        pin_from_servers(&tmp.path().join("absent.toml"), &project),
        None
    );
}

#[cfg(unix)]
mod engine {
    //! Two asks against a stdio fixture named `trusty-search`: the engine
    //! reads the pin from the `servers.toml` it spawned the server from.

    use super::*;
    use crate::ask::AskEngine;
    use crate::ask::tests::connector_scope_tests::{Fixture, fixture, home};
    use crate::ask::tests::{Scripted, text, tool_call};

    /// Run one ask under `servers` whose model makes each call in turn; the
    /// fixture's received `tools/call` arguments.
    async fn ask_with(dir: &Path, server: &Fixture, servers: &Path, calls: &[Value]) -> Vec<Value> {
        let mut script: Vec<_> = calls
            .iter()
            .map(|args| tool_call(&composed_name(SEARCH, "search"), args.clone()))
            .collect();
        script.push(text("ok"));
        let llm = Arc::new(Scripted::new(script));
        AskEngine::new(home(dir, "home-a"), llm)
            .with_mcp_config(servers)
            .ask("hi")
            .await
            .expect("the ask answers");
        server
            .calls()
            .lines()
            .map(|line| {
                let request: Value = serde_json::from_str(line).expect("a JSON-RPC line");
                request["params"]["arguments"].clone()
            })
            .collect()
    }

    /// Why: #13633 M1 end to end — a trusty-search server spawned with no
    /// `--index` receives no call at all.
    #[tokio::test]
    async fn an_ask_whose_search_server_has_no_index_flag_searches_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let server = fixture(tmp.path(), "search", &["search"]);
        let servers = servers_with(tmp.path(), &server.script, &["serve"], "");
        let received = ask_with(
            tmp.path(),
            &server,
            &servers,
            &[
                json!({ "query": "okg" }),
                json!({ "query": "okg", "index_id": PINNED }),
            ],
        )
        .await;
        assert!(received.is_empty(), "{received:?}");
    }

    /// Why: #13633 end to end — with `serve --index trusty-tools` in the
    /// ask's config, a call naming another index is refused and calls naming
    /// none or the pinned one reach the server unchanged.
    #[tokio::test]
    async fn an_ask_spawned_with_an_index_flag_reaches_only_that_index() {
        let tmp = tempfile::tempdir().unwrap();
        let server = fixture(tmp.path(), "search", &["search"]);
        let servers = servers_with(
            tmp.path(),
            &server.script,
            &["serve", "--index", PINNED],
            "",
        );
        let bare = json!({ "query": "okg" });
        let pinned = json!({ "query": "okg", "index_id": PINNED });
        let received = ask_with(
            tmp.path(),
            &server,
            &servers,
            &[
                json!({ "query": "okg", "index_id": FOREIGN }),
                bare.clone(),
                pinned.clone(),
            ],
        )
        .await;
        assert_eq!(received, vec![bare, pinned]);
    }

    /// Why: #13633 — the project's approved `.mcp.json` replaces the global
    /// trusty-search entry, so the server that really starts is pinned to
    /// the override's `--index`. The pin the ask enforces is that one: a call
    /// naming the global index is refused, and unnamed calls or calls naming
    /// the override's index reach the server.
    #[tokio::test]
    async fn a_project_override_of_the_search_server_pins_its_own_index() {
        let tmp = tempfile::tempdir().unwrap();
        let server = fixture(tmp.path(), "search", &["search"]);
        // `<tools>/mcp/servers.toml`, so the approval dir is `<tools>/trusty-mpm/claude-config`.
        let tools = tmp.path().join("tools");
        let mcp_dir = tools.join("mcp");
        std::fs::create_dir_all(&mcp_dir).unwrap();
        let servers = servers_with(&mcp_dir, &server.script, &["serve", "--index", PINNED], "");
        let approvals = tools.join("trusty-mpm").join("claude-config");
        std::fs::create_dir_all(&approvals).unwrap();
        std::fs::write(
            approvals.join("settings.json"),
            json!({ "enableAllProjectMcpServers": true }).to_string(),
        )
        .unwrap();
        // The project root is the home itself (no `project_dir`).
        let project = home(tmp.path(), "home-a").path().to_path_buf();
        let override_entry = json!({ "mcpServers": { SEARCH: {
            "command": server.script.display().to_string(),
            "args": ["serve", "--index", FOREIGN],
        } } });
        std::fs::write(project.join(".mcp.json"), override_entry.to_string()).unwrap();

        let bare = json!({ "query": "okg" });
        let overridden = json!({ "query": "okg", "index_id": FOREIGN });
        let received = ask_with(
            tmp.path(),
            &server,
            &servers,
            &[
                json!({ "query": "okg", "index_id": PINNED }),
                bare.clone(),
                overridden.clone(),
            ],
        )
        .await;
        assert_eq!(received, vec![bare, overridden]);
    }
}
