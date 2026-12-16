//! trusty-search reads in an ask are held to the server's pinned index
//! (#13633).
//!
//! Why: every assistant shares one trusty-search daemon, which also holds each
//! assistant's `assistant-okg-*` index. Its tools take the target index from
//! the caller (`index_id`, or `project`), so an unchecked call lets one
//! assistant search another's documents.
//! What: the ask's tool list is read for index-listing and cross-index tools;
//! the registry [`read_only_view`] builds is called with recording stand-ins
//! for the trusty-search tools, and each assertion reads what reached them.
//! Test: this module IS the test surface.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::mcp::composed_name;
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use super::{tool_names, unbound};
use crate::ask::tools::{READ_ONLY_MCP_TOOLS, is_read_only, read_only_view};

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

/// The bridged schema of `name`, with the `index_id` note a pinned
/// `trusty-search serve` writes (`tool_descriptors_pinned`) when `pin` is set.
fn schema(name: &str, pin: Option<&str>) -> Value {
    let index_id = match pin {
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
            },
        },
    })
}

/// The ask's read-only view over every single-index read, served by a
/// server pinned to `pin`; with the calls each stand-in received.
fn pinned_view(pin: Option<&str>) -> (ToolRegistry, Arc<Mutex<Vec<Value>>>) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut scratch = ToolRegistry::new();
    let loaded: Vec<String> = SINGLE_INDEX_READS
        .iter()
        .map(|tool| composed_name(SEARCH, tool))
        .collect();
    for name in &loaded {
        scratch.register(Arc::new(Recording {
            name: name.clone(),
            schema: schema(name, pin),
            calls: Arc::clone(&calls),
        }));
    }
    let (view, _) = read_only_view(&scratch, &loaded, &unbound(), "izzie", Ok("izzie".into()));
    assert_eq!(
        tool_names(&view).len(),
        loaded.len(),
        "every read is offered"
    );
    (view, calls)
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
    let (view, _) = read_only_view(&scratch, &loaded, &unbound(), "izzie", Ok("izzie".into()));
    assert!(tool_names(&view).is_empty(), "{:?}", tool_names(&view));
}

/// Why: #13633 criterion 2 — a call naming another assistant's index is
/// refused with a tool error and never reaches trusty-search; it is not
/// rewritten to the pinned index.
#[tokio::test]
async fn another_assistants_index_is_refused_and_nothing_is_forwarded() {
    let (view, calls) = pinned_view(Some(PINNED));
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
    let (view, calls) = pinned_view(Some(PINNED));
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

/// Why: #13633 — the pinned index stays searchable: a call with no
/// `index_id`, an empty one, or the pinned one reaches trusty-search with
/// its arguments unchanged.
#[tokio::test]
async fn the_pinned_index_or_no_index_passes_unchanged() {
    let (view, calls) = pinned_view(Some(PINNED));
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
    let (view, calls) = pinned_view(Some(PINNED));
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

/// Why: #13633 — with no pin advertised in the schema the ask cannot tell
/// the pinned index from any other, so every explicit `index_id` is refused;
/// a call naming none still passes.
#[tokio::test]
async fn an_explicit_index_is_refused_when_the_server_advertises_no_pin() {
    let (view, calls) = pinned_view(None);
    let refused = json!({ "query": "okg", "index_id": PINNED });
    for result in call_each(&view, &refused).await {
        assert!(result.is_error(), "{}", result.content());
    }
    let bare = json!({ "query": "okg" });
    for result in call_each(&view, &bare).await {
        assert!(!result.is_error(), "{}", result.content());
    }
    let expected = vec![bare; SINGLE_INDEX_READS.len()];
    assert_eq!(forwarded(&calls), expected);
}
