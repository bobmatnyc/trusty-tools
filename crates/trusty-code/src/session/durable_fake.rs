//! A stateful stand-in trusty-memory for the durable-session tests (#12518).
//!
//! Why: the restart tests need a daemon that REMEMBERS — a slot written by
//! one registry must list back to the next one, and a chat turn appended by
//! the turn recorder must come back from `chat_session_get`. `uds_mock`
//! answers per call and keeps no state.
//! What: [`spawn_fake_memory`] mounts a handler over [`FakeMemory`] on a
//! `uds_mock` socket. It models only what the durable path calls:
//! `palace_info`/`palace_create`, `memory_remember` with ADR-0028 slot
//! retirement, `memory_list` by tag (with the real byte-cap fold),
//! `chat_turn_append`, `chat_session_get`, plus knobs for a truncated listing,
//! a failing `palace_info`, a held slot write, failing slot writes, a held
//! `memory_list` and an oversize `memory_list` reply.
//! Test-only (`#[cfg(test)]` in `session/mod.rs`).
//! Test: `session::durable_tests::*`, `task::protocol::durable_tests::*`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::uds_mock::{self, MockFuture, MockMemoryDaemon, RpcError};

/// One stored drawer.
#[derive(Debug, Clone)]
pub(crate) struct FakeDrawer {
    pub content: String,
    pub tags: Vec<String>,
    pub fact_key: Option<String>,
    pub expires_at: Option<String>,
}

/// Everything the fake daemon holds.
#[derive(Debug, Default)]
pub(crate) struct FakeMemory {
    pub drawers: Vec<FakeDrawer>,
    /// session id -> (prompt, response) turns, in order.
    pub chats: HashMap<String, Vec<(String, String)>>,
    /// Tool names called, in order.
    pub calls: Vec<String>,
    /// `memory_list`'s serialized-response ceiling when the call does not send
    /// `full: true`; tail entries are dropped to fit (the real daemon's
    /// `tools/byte_cap.rs` fold). `None` keeps every entry.
    pub list_cap_bytes: Option<usize>,
    /// Mark every `memory_list` reply `truncated`, even under `full: true`.
    pub force_truncated: bool,
    /// Answer `palace_info` with this JSON-RPC error (code, message).
    pub palace_info_error: Option<(i64, String)>,
    /// When set, every slot write's reply waits for one permit, so a test can
    /// hold a write in flight. The drawer is stored before the wait.
    pub write_gate: Option<Arc<tokio::sync::Semaphore>>,
    /// #12518: fail this many upcoming slot writes with a JSON-RPC error,
    /// storing nothing, then answer normally again (memory recovers).
    pub fail_slot_writes: usize,
    /// #12518 (S2b): when set, every `memory_list` reply waits for one
    /// permit, so a test can act while a lookup is in flight.
    pub list_gate: Option<Arc<tokio::sync::Semaphore>>,
    /// #12518 (S2b): pad every `memory_list` reply past the memory client's
    /// frame cap (deferred finding 6: an oversize boot listing).
    pub oversize_list: bool,
}

impl FakeMemory {
    /// How many `memory_remember` calls carried a `fact_key`.
    pub fn slot_writes(&self) -> usize {
        self.calls.iter().filter(|c| *c == "slot_write").count()
    }

    /// The live drawer holding `fact_key`, if any.
    pub fn slot(&self, fact_key: &str) -> Option<&FakeDrawer> {
        self.drawers
            .iter()
            .find(|d| d.fact_key.as_deref() == Some(fact_key))
    }
}

/// Shared handle to the fake's state.
pub(crate) type FakeState = Arc<Mutex<FakeMemory>>;

/// Spawn the fake on a temp socket. Keep the returned daemon alive.
pub(crate) async fn spawn_fake_memory(state: FakeState) -> MockMemoryDaemon {
    uds_mock::spawn(move |method: &str, params: Value| -> MockFuture {
        let answer = if method == "tools/call" {
            let tool = params["name"].as_str().unwrap_or_default().to_string();
            let args = params["arguments"].clone();
            let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
            let gate = match tool.as_str() {
                "memory_remember" => guard.write_gate.clone(),
                "memory_list" => guard.list_gate.clone(),
                _ => None,
            };
            let answer =
                handle(&mut guard, &tool, &args).map(|inner| uds_mock::tools_call_envelope(&inner));
            (answer, gate)
        } else {
            (
                Err(RpcError::new(-32601, format!("fake: no method {method}"))),
                None,
            )
        };
        Box::pin(async move {
            let (answer, gate) = answer;
            if let Some(gate) = gate {
                let _permit = gate.acquire().await;
            }
            answer
        })
    })
    .await
}

fn handle(mem: &mut FakeMemory, tool: &str, args: &Value) -> Result<Value, RpcError> {
    let str_arg = |key: &str| args[key].as_str().map(str::to_string);
    match tool {
        "palace_info" | "palace_create" => {
            mem.calls.push(tool.to_string());
            if let (Some((code, message)), "palace_info") = (&mem.palace_info_error, tool) {
                return Err(RpcError::new(*code, message.clone()));
            }
            Ok(json!({"name": args["palace"]}))
        }
        "memory_remember" => {
            let fact_key = str_arg("fact_key");
            if fact_key.is_some() && mem.fail_slot_writes > 0 {
                mem.fail_slot_writes -= 1;
                mem.calls.push("slot_write_failed".to_string());
                return Err(RpcError::new(-32603, "fake: memory is down"));
            }
            mem.calls.push(if fact_key.is_some() {
                "slot_write".to_string()
            } else {
                tool.to_string()
            });
            if let Some(key) = &fact_key {
                // ADR-0028: a write to an occupied slot retires the occupant.
                for d in mem.drawers.iter_mut() {
                    if d.fact_key.as_deref() == Some(key.as_str()) {
                        d.fact_key = None;
                    }
                }
            }
            let tags = args["tags"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|t| t.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            mem.drawers.push(FakeDrawer {
                content: str_arg("text").unwrap_or_default(),
                tags,
                expires_at: str_arg("expires_at"),
                fact_key: fact_key.clone(),
            });
            let tier = if fact_key.is_some() { "C" } else { "E" };
            Ok(json!({"status": "stored", "tier": tier}))
        }
        "memory_list" => {
            mem.calls.push(tool.to_string());
            let tag = str_arg("tag");
            let limit = args["limit"].as_u64().unwrap_or(50) as usize;
            // trusty-memory `drawer_listing_order`: importance desc (constant
            // for these writes), then newest first; limit and fold drop the oldest.
            let mut drawers: Vec<Value> = mem
                .drawers
                .iter()
                .rev()
                .filter(|d| tag.as_ref().is_none_or(|t| d.tags.contains(t)))
                .take(limit)
                .map(|d| {
                    json!({
                        "content": d.content,
                        "tags": d.tags,
                        "fact_key": d.fact_key,
                        "expires_at": d.expires_at,
                    })
                })
                .collect();
            let full = args["full"].as_bool().unwrap_or(false);
            let mut truncated = mem.force_truncated;
            if let (Some(cap), false) = (mem.list_cap_bytes, full) {
                // The real fold: drop whole entries from the tail, never to empty.
                while drawers.len() > 1 && Value::Array(drawers.clone()).to_string().len() > cap {
                    drawers.pop();
                    truncated = true;
                }
            }
            if mem.oversize_list {
                let pad = trusty_common::memory_rpc::MAX_FRAME_BYTES as usize + 1;
                drawers.push(json!({"content": "x".repeat(pad), "tags": [], "fact_key": null}));
            }
            let mut reply = json!({"palace": args["palace"], "drawers": drawers});
            if truncated {
                reply["truncated"] = json!(true);
            }
            Ok(reply)
        }
        "chat_turn_append" => {
            mem.calls.push(tool.to_string());
            let id = str_arg("session_id").unwrap_or_default();
            let turn = (
                str_arg("prompt").unwrap_or_default(),
                str_arg("response").unwrap_or_default(),
            );
            mem.chats.entry(id).or_default().push(turn);
            Ok(json!({"ok": true}))
        }
        "chat_session_get" => {
            mem.calls.push(tool.to_string());
            let id = str_arg("session_id").unwrap_or_default();
            let Some(turns) = mem.chats.get(&id) else {
                return Err(RpcError::new(
                    -32603,
                    format!("chat_session_get: session not found: {id}"),
                ));
            };
            let history: Vec<Value> = turns
                .iter()
                .flat_map(|(p, r)| {
                    [
                        json!({"role": "user", "content": p}),
                        json!({"role": "assistant", "content": r}),
                    ]
                })
                .collect();
            Ok(json!({"id": id, "history": history}))
        }
        other => {
            mem.calls.push(other.to_string());
            Ok(json!({"ok": true}))
        }
    }
}
