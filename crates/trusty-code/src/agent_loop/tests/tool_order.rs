//! Regression guards for a deterministic request tool order (#12518).
//!
//! Why: a provider prompt cache keys on the exact request prefix, and the tool
//! list renders first. The registry once emitted its tools in `HashMap` order,
//! which differs between registry instances, so two requests in one session
//! carried the same tools in a different order and never read the cache.
//! What: builds the provider request twice — from one registry and from a
//! second registry built the same way, as a later session turn does — and
//! asserts the serialized `tools` array is byte-identical and sorted by name.
//! Test: this module is itself the test surface.

use super::*;

/// A tool whose only property is its name.
struct NamedTool {
    name: String,
}

#[async_trait]
impl ToolExecutor for NamedTool {
    fn name(&self) -> &str {
        &self.name
    }

    fn schema(&self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": self.name,
                "description": "order probe",
                "parameters": { "type": "object", "properties": {} }
            }
        })
    }

    async fn execute(&self, _args: Value) -> ToolResult {
        ToolResult::ok("ok")
    }
}

/// Tool names in a fixed, deliberately unsorted registration order.
const NAMES: [&str; 16] = [
    "write_file",
    "bash",
    "read_file",
    "grep",
    "delegate_to_agent",
    "edit",
    "glob",
    "list_dir",
    "finish_task",
    "use_skill",
    "web_search",
    "checklist",
    "recall_session",
    "goals",
    "write_files",
    "mcp__srv__lookup",
];

/// Build a registry the way a session turn does: same tools, same order.
fn session_registry() -> Arc<ToolRegistry> {
    let mut reg = ToolRegistry::new();
    for name in NAMES {
        reg.register(Arc::new(NamedTool {
            name: name.to_string(),
        }));
    }
    Arc::new(reg)
}

/// Serialize the `tools` array of the request a loop over `registry` builds.
fn request_tools_json(registry: Arc<ToolRegistry>) -> String {
    let llm = Arc::new(ScriptedLlm::from_json(&[]));
    let agent = make_loop(llm, registry, AgentLoopConfig::default());
    let transcript = Transcript::seed("system prompt", "task");
    let request = agent.build_request(&transcript, &agent.tool_definitions());
    serde_json::to_string(&request.tools).expect("serialize tools")
}

/// Two requests from one session carry a byte-identical, name-sorted tool list.
///
/// Why: #12518 — an unstable order defeats every provider's prompt cache.
/// What: builds request 1 and request 2 from one registry, then a third from a
/// second registry built the same way; asserts all three serialize to the
/// same bytes and that the names are in ascending order.
/// Test: this test.
#[test]
fn request_tool_list_is_byte_identical_and_sorted_across_requests() {
    let first_registry = session_registry();
    let request_1 = request_tools_json(Arc::clone(&first_registry));
    let request_2 = request_tools_json(first_registry);
    let request_3 = request_tools_json(session_registry());

    assert_eq!(request_1, request_2, "same registry, two requests");
    assert_eq!(request_1, request_3, "rebuilt registry, next request");

    let tools: Value = serde_json::from_str(&request_1).expect("tools json");
    let names: Vec<&str> = tools
        .as_array()
        .expect("tools array")
        .iter()
        .filter_map(|t| t["function"]["name"].as_str())
        .collect();
    let mut sorted = names.clone();
    sorted.sort_unstable();
    assert_eq!(names.len(), NAMES.len(), "every tool advertised");
    assert_eq!(names, sorted, "tool list must be sorted by name");
}
