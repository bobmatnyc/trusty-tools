//! Synthetic trusty-memory rows and a mock daemon that serves them (#13543).
//!
//! Why: the remember guard reads `memory_list` and `memory_recall` rows, so a
//! test must feed it rows with the field shapes the real daemon sends, not
//! hand-built ones.
//! What: [`LIST_RESULT`] and [`RECALL_RESULT`] are `result` objects with the
//! field shapes trusty-memory 1.1.4 answers (recorded for #13543). Ids,
//! timestamps and scores are synthetic. [`fixture_daemon`] serves them and
//! records every save and forget; [`ask_calling`] runs one owner ask against it.
//! Test: `super::memory_list_pin_tests`.

use std::path::Path;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::{Scripted, empty_servers, text, tool_call};
use crate::ask::memory_write::TEST_SOCKET;
use crate::ask::{AskEngine, AskOrigin, ThreadRef};
use crate::assistants::AssistantHome;
use crate::tools::assistant_memory::m47_tests::Drawers;
use crate::uds_mock::{self, RpcError};

/// A `memory_list` `result`: three drawers, the first in a slot.
pub(super) const LIST_RESULT: &str = r#"{"drawers":[{"access_count":0,"accumulated_boost":0.0,"content":"The synthetic daughter is named Wren.","created_at":"2026-01-01T00:00:03.000000+00:00","drawer_id":"00000000-0000-4000-8000-000000000001","drawer_type":"Unknown","expires_at":"2036-01-01T00:00:00+00:00","fact_key":"person:daughter/name","importance":0.5,"last_accessed_at":null,"tags":["family","synthetic","creator:client=trusty-memory-mcp","creator:version=1.1.4","creator:source=mcp"],"verify":null},{"access_count":0,"accumulated_boost":0.0,"content":"Favourite colour: teal","created_at":"2026-01-01T00:00:02.000000+00:00","drawer_id":"00000000-0000-4000-8000-000000000002","drawer_type":"Unknown","expires_at":null,"fact_key":null,"importance":0.5,"last_accessed_at":null,"tags":["creator:client=trusty-memory-mcp","creator:version=1.1.4","creator:source=mcp"],"verify":null},{"access_count":0,"accumulated_boost":0.0,"content":"The sandbox team standup is held every weekday at nine thirty.","created_at":"2026-01-01T00:00:01.000000+00:00","drawer_id":"00000000-0000-4000-8000-000000000003","drawer_type":"Unknown","expires_at":null,"fact_key":null,"importance":0.5,"last_accessed_at":null,"tags":["creator:client=trusty-memory-mcp","creator:version=1.1.4","creator:source=mcp"],"verify":null}],"palace":"sbx-assist","truncated":false}"#;

/// A `memory_recall` `result` over the same three drawers.
pub(super) const RECALL_RESULT: &str = r#"{"dropped_below_floor":0,"palace":"sbx-assist","query":"what is the favourite colour","results":[{"access_count":0,"accumulated_boost":0.0,"content":"Favourite colour: teal","drawer_id":"00000000-0000-4000-8000-000000000002","drawer_type":"Unknown","importance":0.5,"last_accessed_at":null,"layer":2,"score":0.75,"tags":[]},{"access_count":0,"accumulated_boost":0.0,"content":"The sandbox team standup is held every weekday at nine thirty.","drawer_id":"00000000-0000-4000-8000-000000000003","drawer_type":"Unknown","importance":0.5,"last_accessed_at":null,"layer":2,"score":0.25,"tags":[]},{"access_count":0,"accumulated_boost":0.0,"content":"The synthetic daughter is named Wren.","drawer_id":"00000000-0000-4000-8000-000000000001","drawer_type":"Unknown","importance":0.5,"last_accessed_at":null,"layer":2,"score":0.0,"tags":["family","synthetic"]}],"truncated":false}"#;

/// The slotted drawer of [`LIST_RESULT`] (`person:daughter/name`).
pub(super) const DAUGHTER_ID: &str = "00000000-0000-4000-8000-000000000001";
/// The unslotted "Favourite colour: teal" drawer of [`LIST_RESULT`].
pub(super) const COLOUR_ID: &str = "00000000-0000-4000-8000-000000000002";
/// The slot of [`DAUGHTER_ID`].
pub(super) const DAUGHTER_SLOT: &str = "person:daughter/name";

/// A mock daemon serving the fixture rows, with what it was asked to change.
pub(super) struct Fixture {
    daemon: uds_mock::MockMemoryDaemon,
    /// `(palace, drawer id, fact_key, text)` of every save it stored.
    pub(super) saved: Drawers,
    /// The drawer id of every forget it received.
    pub(super) forgets: Arc<Mutex<Vec<String>>>,
}

impl Fixture {
    /// The socket to scope [`TEST_SOCKET`] to.
    pub(super) fn socket(&self) -> &Path {
        self.daemon.socket()
    }

    /// The text of every stored save, oldest first.
    pub(super) fn texts(&self) -> Vec<String> {
        let rows = self.saved.lock().unwrap_or_else(|e| e.into_inner());
        rows.iter().map(|r| r.3.clone()).collect()
    }

    /// The id of every forget received so far.
    pub(super) fn forgotten(&self) -> Vec<String> {
        let ids = self.forgets.lock().unwrap_or_else(|e| e.into_inner());
        ids.clone()
    }
}

/// A daemon that answers `memory_list` and `memory_recall` with the fixture
/// results (their `palace` set to the one asked), stores each save, applies a
/// `fact_key` slot as the real daemon does, and records every forget.
pub(super) async fn fixture_daemon() -> Fixture {
    let saved: Drawers = Arc::new(Mutex::new(Vec::new()));
    let forgets: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let (rows, gone) = (saved.clone(), forgets.clone());
    let daemon = uds_mock::spawn(move |method: &str, params: Value| {
        let (rows, gone) = (rows.clone(), gone.clone());
        let method = method.to_string();
        Box::pin(async move {
            let palace = params["palace"].as_str().unwrap_or_default().to_string();
            match method.as_str() {
                "palace_list" => Ok(json!({ "palaces": [] })),
                "palace_create" => Ok(json!({"status":"created"})),
                "memory_remember" => {
                    let mut rows = rows.lock().map_err(|_| RpcError::internal("poisoned"))?;
                    let key = params["fact_key"].as_str().map(str::to_string);
                    if key.is_some() {
                        rows.retain(|r| !(r.0 == palace && r.2 == key));
                    }
                    let id = format!("new-{}", rows.len() + 1);
                    let text = params["text"].as_str().unwrap_or_default().to_string();
                    rows.push((palace.clone(), id.clone(), key.clone(), text));
                    let tier = if key.is_some() { "C" } else { "E" };
                    Ok(json!({"drawer_id":id,"palace":palace,"status":"stored","tier":tier}))
                }
                "memory_list" | "memory_recall" => {
                    let captured = if method == "memory_list" {
                        LIST_RESULT
                    } else {
                        RECALL_RESULT
                    };
                    let mut result: Value = serde_json::from_str(captured)
                        .map_err(|_| RpcError::internal("fixture"))?;
                    result["palace"] = json!(palace);
                    // #13617: a recall hit names its source palace (#13776 contract).
                    if let Some(hits) = result["results"].as_array_mut() {
                        for hit in hits {
                            hit["palace_id"] = json!(palace);
                        }
                    }
                    Ok(result)
                }
                "memory_forget" => {
                    let id = params["drawer_id"].as_str().unwrap_or_default().to_string();
                    gone.lock()
                        .map_err(|_| RpcError::internal("poisoned"))?
                        .push(id.clone());
                    Ok(json!({"status":"deleted","drawer_id":id,"palace":palace}))
                }
                _ => Err(RpcError::method_not_found(&method, &[])),
            }
        })
    })
    .await;
    Fixture {
        daemon,
        saved,
        forgets,
    }
}

/// One owner (`cli`) ask of `home`, in `thread` when given, whose current
/// message is `question`: the scripted model makes each of `calls`, then
/// replies `reply`. Returns the tool results the model saw, in call order,
/// and the answer.
pub(super) async fn ask_calling(
    tmp: &tempfile::TempDir,
    home: &AssistantHome,
    socket: &Path,
    thread: Option<ThreadRef>,
    question: &str,
    calls: &[(&str, Value)],
    reply: &str,
) -> (Vec<String>, String) {
    let mut script: Vec<_> = calls
        .iter()
        .map(|(name, args)| tool_call(name, args.clone()))
        .collect();
    script.push(text(reply));
    let llm = Arc::new(Scripted::new(script));
    let engine = AskEngine::new(home.clone(), llm.clone())
        .with_mcp_config(empty_servers(tmp))
        .with_thread(thread)
        .with_origin(Some(AskOrigin::Cli));
    let answer = TEST_SOCKET
        .scope(socket.to_path_buf(), engine.ask(question))
        .await
        .expect("the ask answers");
    let results = llm
        .requests()
        .last()
        .map(|r| {
            r.messages
                .iter()
                .filter(|m| m.role == "tool")
                .filter_map(|m| m.content.clone())
                .collect()
        })
        .unwrap_or_default();
    (results, answer)
}
