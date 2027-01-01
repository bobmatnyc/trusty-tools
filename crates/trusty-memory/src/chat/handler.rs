//! The streaming chat handler (`chat_stream`).
//!
//! Why: the OpenRouter/Ollama tool-calling loop is by far the largest single
//! concern in the chat surface; isolating it keeps the other handlers readable
//! (split out of the former monolithic `chat.rs`, issue #607).
//!
//! Why it streams at all (#6286): this handler used to answer
//! `POST /api/v1/chat` with `Content-Type: text/event-stream`, pushing LLM
//! tokens off a `ReceiverStream` as the model produced them. ADR-0032 retired
//! that listener, and a one-frame-per-connection JSON-RPC call cannot carry a
//! token stream — so `trusty_common::uds::server`'s multi-frame extension
//! landed for exactly this method rather than chat degrading to a single
//! buffered blob. The producer shape is unchanged: a background task fills an
//! `mpsc::Sender` and this function hands back the receiver.
//!
//! What: [`chat_stream`], registered as `memory.chat` with
//! `RpcRouter::typed_stream`. Each `data: {…}` line the SSE version wrote is
//! now one `"stream":"item"` frame carrying the same object — `{session_id}`,
//! `{delta}`, `{tool_call}`, `{tool_result}`. `data: [DONE]` becomes the
//! stream's terminal `end` frame.
//!
//! **A mid-stream provider failure is the terminal ERROR frame, not an item.**
//! The SSE version wrote `data: {"error": …}` and then ended normally, which a
//! reader could not tell from a completed answer — the Fail-Open branch
//! `rpc_chat_reports_a_provider_failure_as_the_terminal_error_frame` closes.
//!
//! Tool-loop building blocks (`all_tools`, `execute_tool`, `MAX_TOOL_ROUNDS`,
//! `ChatBody`) come from the sibling `tools` submodule.
//! Test: `crate::transport::uds::tests` — `rpc_chat_*`.

use crate::AppState;
use crate::engine::PalaceRegistry;
use crate::service::core_recall::RankedRecall;
use crate::service::{MemoryService, ServiceError, load_user_config};
use crate::tools::recall_open::{PalaceOpening, open_for_recall};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use trusty_common::uds::server::{RpcError, RpcStreamItems};
use trusty_common::{ChatEvent, ChatMessage};

// ---------------------------------------------------------------------------

use super::tools::{ChatBody, MAX_TOOL_ROUNDS, all_tools, execute_get_dream_status, execute_tool};

/// The "relevant memories" lines chat context injection adds to the prompt.
///
/// Why (#8246): ranked through the service, so a stale snapshot is demoted
/// before it can fill one of the five context lines.
/// What: the service's checked recall for `message`, top 5, one
/// `- (L<layer>) <content>` line per hit; empty when nothing matches. A failed
/// recall is one [`recall_unavailable`] line instead (#11255). #14232: when
/// the message holds a number or name, or some memories could not be checked,
/// one more line carries `text_search.note`.
/// Test: `chat_recall_surfaces_rank_a_ruling_above_a_stale_snapshot`,
/// `chat_context_says_a_stalled_palace_is_still_opening`,
/// `the_chat_context_ends_with_the_note`.
pub(crate) async fn recall_context(state: &AppState, palace_id: &str, message: &str) -> String {
    let ranked = MemoryService::new(state.clone())
        .recall_ranked_checked(palace_id, message, 5, false)
        .await;
    match ranked {
        Ok(ranked) => context_lines(&ranked),
        Err(e) => {
            let opening = matches!(e, ServiceError::PalaceOpening(_));
            recall_unavailable(palace_id, opening, &e)
        }
    }
}

/// The context lines of a finished recall, and the note under them (#14232).
/// Test: `every_failure_reaches_the_chat_tool_and_the_context`.
pub(super) fn context_lines(ranked: &RankedRecall) -> String {
    let mut context = String::new();
    // #14699: the matches, then the L0/L1 rows, which take no match slot.
    let matches = ranked.hits.iter().map(|h| &h.result).take(5);
    for r in matches.chain(&ranked.context) {
        context.push_str(&format!("- (L{}) {}\n", r.layer, r.drawer.content()));
    }
    if let Some(report) = &ranked.text_search
        && report.has_something_to_say()
    {
        context.push_str(&format!("- (memory search: {})\n", report.note));
    }
    context
}

/// The context line that stands in for the memories when the recall failed.
///
/// Why (#11255): a failed recall left the context empty, which the prompt
/// shows exactly like a palace with nothing relevant. Like the #5384
/// `kg_triple_count` line, the prompt says so instead.
/// What: logs the failure at WARN, then returns one line: "still opening,
/// ask again shortly" when `opening`, else "the recall failed". The line
/// never carries the error text, which can name a path and goes to the
/// chat provider.
/// Test: `chat_context_says_a_stalled_palace_is_still_opening`.
fn recall_unavailable(palace_id: &str, opening: bool, e: &dyn std::fmt::Display) -> String {
    tracing::warn!(palace = %palace_id, "chat context recall unavailable: {e:#}");
    if opening {
        format!(
            "- (unavailable this turn: palace '{palace_id}' is still opening; ask again shortly)\n"
        )
    } else {
        "- (unavailable this turn: the recall failed; see the daemon log)\n".to_string()
    }
}

/// Open a `memory.chat` stream (#6286).
///
/// # Errors
///
/// Before any item is produced: no chat provider is configured, or the
/// palace's session store will not open. Both become the stream's terminal
/// error frame with zero items ahead of it, which is what an `Err` from
/// `RpcStreamMethod::call` means.
///
/// Test: `rpc_chat_refuses_a_unary_call_naming_the_stream_requirement`,
/// `rpc_chat_reports_a_provider_failure_as_the_terminal_error_frame`.
pub async fn chat_stream(state: &AppState, body: ChatBody) -> Result<RpcStreamItems, RpcError> {
    let state = state.clone();
    // Select the active provider (Ollama auto-detect, else OpenRouter).
    let Some(provider) = state.chat_provider().await else {
        return Err(RpcError::internal(
            "No chat provider configured (no local Ollama detected and no OpenRouter key set)",
        ));
    };

    // Resolve palace id (explicit > default).
    let palace_id = body
        .palace_id
        .clone()
        .or_else(|| state.default_palace.clone())
        .unwrap_or_default();

    // Resolve / create chat session when a palace is bound.
    let (session_id, mut history): (Option<String>, Vec<ChatMessage>) = if !palace_id.is_empty() {
        let store = match state.session_store(&palace_id) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(palace = %palace_id, "session_store open failed: {e:#}");
                return Err(RpcError::internal(format!("session store: {e:#}")));
            }
        };
        match body.session_id.clone() {
            Some(sid) => match store.get_session(&sid) {
                Ok(Some(s)) => (
                    Some(sid),
                    s.history
                        .into_iter()
                        .map(|m| ChatMessage {
                            role: m.role,
                            content: m.content,
                            tool_call_id: None,
                            tool_calls: None,
                        })
                        .collect(),
                ),
                _ => (Some(sid), body.history.clone()),
            },
            None => {
                let new_id = store.create_session(None).unwrap_or_else(|e| {
                    tracing::warn!("create_session failed: {e:#}");
                    String::new()
                });
                (
                    if new_id.is_empty() {
                        None
                    } else {
                        Some(new_id)
                    },
                    body.history.clone(),
                )
            }
        }
    } else {
        (None, body.history.clone())
    };

    // Full palace roster for the identity block — names + ids, not just count,
    // so the model can pick the right one when the user names a palace.
    let all_palaces = PalaceRegistry::list_palaces(&state.data_root).unwrap_or_default();
    let palace_count = all_palaces.len();
    let palace_roster: String = all_palaces
        .iter()
        .map(|p| format!("- {} (id: {})", p.name, p.id.0))
        .collect::<Vec<_>>()
        .join("\n");

    // Config + global dream snapshot — give the model an honest view of what's
    // available so it doesn't invent tools or providers that aren't there.
    let cfg = load_user_config().unwrap_or_default();
    let active_provider_name = state
        .chat_provider()
        .await
        .map(|p| p.name().to_string())
        .unwrap_or_else(|| "none".to_string());
    let dream_snapshot = execute_get_dream_status(&state).await;

    // Look up the selected palace's metadata (name/description) and open its
    // handle for live counts + recall context.
    let selected_palace_meta = if palace_id.is_empty() {
        None
    } else {
        all_palaces.iter().find(|p| p.id.0 == palace_id).cloned()
    };

    let mut palace_block = String::new();
    let mut context = String::new();
    let mut palace_display_name = palace_id.clone();

    let opened = if palace_id.is_empty() {
        None
    } else {
        // #11255: off the worker and bounded, as every single-palace recall.
        Some(open_for_recall(&state, &palace_id).await)
    };
    if let Some(Err(e)) = &opened {
        let opening = PalaceOpening::find(e).is_some();
        context = recall_unavailable(&palace_id, opening, e);
    }
    if let Some(Ok(handle)) = opened {
        // Live counts from the opened handle.
        let drawer_count = handle.drawers.read().len();
        let vector_count = handle.vector_store.index_size();
        // #5384: the prompt claims to be an honest view of the palace, so a
        // failed count says so rather than printing a 0 the model repeats.
        let kg_triple_count = match handle.kg.count_active_triples() {
            Ok(n) => n.to_string(),
            Err(e) => {
                tracing::warn!(palace = %palace_id, "kg_triple_count unavailable: {e:#}");
                "unknown (read failed)".to_string()
            }
        };

        // Prefer the on-disk palace.json name/description; fall back to id.
        let (name, description) = match &selected_palace_meta {
            Some(p) => (p.name.clone(), p.description.clone()),
            None => (palace_id.clone(), None),
        };
        palace_display_name = name.clone();

        palace_block.push_str(&format!(
            "Currently selected palace:\n\
                 - id: {id}\n\
                 - name: {name}\n",
            id = palace_id,
            name = name,
        ));
        if let Some(desc) = description.as_deref().filter(|s| !s.is_empty()) {
            palace_block.push_str(&format!("- description: {desc}\n"));
        }
        palace_block.push_str(&format!(
            "- drawers: {drawer_count}\n\
                 - vectors: {vector_count}\n\
                 - kg_triples: {kg_triple_count}\n",
        ));
        let identity_trimmed = handle.identity.trim();
        if !identity_trimmed.is_empty() {
            palace_block.push_str(&format!("- identity:\n{identity_trimmed}\n",));
        }

        context = recall_context(&state, &palace_id, &body.message).await;
    }

    // Build the grounded system prompt with identity, palace, RAG, config,
    // dream-snapshot, and behavior blocks so the LLM never confuses
    // trusty-memory palaces with real-world architectural palaces.
    let mut system = String::new();
    system.push_str(&format!(
        "You are the assistant for trusty-memory, a machine-wide AI memory \
         service running locally on this user's machine. trusty-memory stores \
         knowledge in named \"palaces\" — isolated memory namespaces, each with \
         its own vector index (usearch HNSW) and temporal knowledge graph \
         (redb). Memories are organized as Palace -> Wing -> Room -> Drawer, \
         where a Drawer is an atomic memory unit. A \"closet\" is not a level \
         in that hierarchy — it is a keyword index over drawers.\n\
         There are currently {palace_count} palace(s) on this machine.\n",
    ));
    if !palace_roster.is_empty() {
        system.push_str(&format!("Palaces:\n{palace_roster}\n"));
    }
    system.push('\n');

    // Config block — what providers/models are wired up right now.
    system.push_str(&format!(
        "System configuration:\n\
         - active chat provider: {active_provider_name}\n\
         - openrouter model: {or_model}\n\
         - local model: {local_model} ({local_url}, enabled={local_enabled})\n\
         - data root: {data_root}\n\n",
        or_model = cfg.openrouter_model,
        local_model = cfg.local_model.model,
        local_url = cfg.local_model.base_url,
        local_enabled = cfg.local_model.enabled,
        data_root = state.data_root.display(),
    ));

    // Dream snapshot — give the model a sense of how stale memory state is.
    system.push_str(&format!(
        "Global dream status (background memory maintenance):\n{}\n\n",
        dream_snapshot,
    ));

    if !palace_block.is_empty() {
        system.push_str(&palace_block);
        system.push('\n');
    }

    if !context.is_empty() {
        system.push_str(&format!(
            "Relevant memories from the '{palace_display_name}' palace \
             (L0 = identity, L1 = essentials, L2 = topic-filtered, L3 = deep):\n\
             {context}\n",
        ));
    }

    system.push_str(
        "You have a set of tools to introspect and modify this trusty-memory \
         daemon. Prefer calling a tool over guessing — e.g. call \
         `list_palaces` rather than relying on the roster above if you need \
         live counts, and call `recall_memories` to search for facts you \
         don't have in context. When the user asks about \"palaces\", they \
         mean trusty-memory palaces (memory namespaces on this machine), not \
         architectural palaces like Versailles. If a tool returns an error, \
         report it honestly and don't fabricate results.",
    );

    // Append the new user message to the in-memory history we'll persist.
    history.push(ChatMessage {
        role: "user".to_string(),
        content: body.message.clone(),
        tool_call_id: None,
        tool_calls: None,
    });

    let mut messages: Vec<ChatMessage> = Vec::with_capacity(history.len() + 1);
    messages.push(ChatMessage {
        role: "system".to_string(),
        content: system,
        tool_call_id: None,
        tool_calls: None,
    });
    messages.extend(history.iter().cloned());

    let tools = all_tools();
    // Same capacity the SSE channel had: enough that a fast model does not
    // block on a reader one frame behind, small enough that a reader which
    // stopped reading stops the producer rather than buffering forever.
    let (frames, items) = mpsc::channel::<Result<Value, RpcError>>(64);

    // Capture session-persistence inputs.
    let session_store = if !palace_id.is_empty() && session_id.is_some() {
        state.session_store(&palace_id).ok()
    } else {
        None
    };
    let persist_session_id = session_id.clone();

    // Drive the tool-execution loop in a background task so the response can
    // start streaming immediately.
    let loop_state = state.clone();
    tokio::spawn(async move {
        // Emit a leading session_id frame so the SPA can correlate this stream
        // with a persisted session row.
        if let Some(sid) = persist_session_id.as_deref()
            && frames.send(Ok(json!({ "session_id": sid }))).await.is_err()
        {
            return;
        }

        let mut final_assistant_text = String::new();
        let mut stream_err: Option<String> = None;

        for round in 0..MAX_TOOL_ROUNDS {
            let (event_tx, mut event_rx) = tokio::sync::mpsc::channel::<ChatEvent>(256);
            let messages_clone = messages.clone();
            let tools_clone = tools.clone();
            let provider_clone = provider.clone();
            let stream_handle = tokio::spawn(async move {
                provider_clone
                    .chat_stream(messages_clone, tools_clone, event_tx)
                    .await
            });

            let mut tool_calls_this_round: Vec<trusty_common::ToolCall> = Vec::new();
            let mut round_assistant_text = String::new();

            while let Some(event) = event_rx.recv().await {
                match event {
                    ChatEvent::Delta(text) => {
                        round_assistant_text.push_str(&text);
                        // A send failure is the client having hung up: the
                        // connection handler drops the receiver on a write
                        // error, which is how the producer learns to stop.
                        if frames.send(Ok(json!({ "delta": text }))).await.is_err() {
                            return;
                        }
                    }
                    ChatEvent::ToolCall(tc) => {
                        let _ = frames
                            .send(Ok(json!({ "tool_call": {
                                "id": tc.id,
                                "name": tc.name,
                                "arguments": tc.arguments,
                            }})))
                            .await;
                        tool_calls_this_round.push(tc);
                    }
                    ChatEvent::Done => break,
                    // #3767: no usage-accounting consumer wired up here yet;
                    // ignore rather than let the match go non-exhaustive.
                    ChatEvent::Usage(_) => {}
                    ChatEvent::Error(e) => {
                        stream_err = Some(e);
                        break;
                    }
                    // `ChatEvent` is `#[non_exhaustive]` (trusty-common 0.27.0): a wildcard
                    // keeps a future variant from breaking this crate's build.
                    _ => {}
                }
            }

            // Drain the spawned stream task; surface any error.
            match stream_handle.await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => stream_err = Some(e.to_string()),
                Err(e) => stream_err = Some(format!("join: {e}")),
            }

            if stream_err.is_some() {
                break;
            }

            final_assistant_text.push_str(&round_assistant_text);

            if tool_calls_this_round.is_empty() {
                // Model produced a plain answer — we're done.
                break;
            }

            // Build the assistant message that requested these tool calls.
            let assistant_tool_calls_json: Vec<Value> = tool_calls_this_round
                .iter()
                .map(|tc| {
                    json!({
                        "id": tc.id,
                        "type": "function",
                        "function": { "name": tc.name, "arguments": tc.arguments },
                    })
                })
                .collect();
            messages.push(ChatMessage {
                role: "assistant".to_string(),
                content: round_assistant_text,
                tool_call_id: None,
                tool_calls: Some(assistant_tool_calls_json),
            });

            // Execute each tool and append its result as a `role: "tool"`
            // message. The next loop iteration feeds these back to the model.
            for tc in &tool_calls_this_round {
                let result = execute_tool(&tc.name, &tc.arguments, &loop_state).await;
                let result_str = result.to_string();
                let _ = frames
                    .send(Ok(json!({ "tool_result": {
                        "id": tc.id,
                        "name": tc.name,
                        "content": &result_str,
                    }})))
                    .await;
                messages.push(ChatMessage {
                    role: "tool".to_string(),
                    content: result_str,
                    tool_call_id: Some(tc.id.clone()),
                    tool_calls: None,
                });
            }

            // Safety net: log when we walk off the round limit.
            if round + 1 == MAX_TOOL_ROUNDS {
                tracing::warn!(
                    "chat: hit MAX_TOOL_ROUNDS={} — terminating tool loop",
                    MAX_TOOL_ROUNDS
                );
            }
        }

        // Persist the completed conversation regardless of streaming error
        // (partial assistant reply still better than nothing).
        if let (Some(store), Some(sid)) = (session_store, persist_session_id.as_deref()) {
            if !final_assistant_text.is_empty() {
                history.push(ChatMessage {
                    role: "assistant".into(),
                    content: final_assistant_text,
                    tool_call_id: None,
                    tool_calls: None,
                });
            }
            let core_history: Vec<crate::engine::store::chat_sessions::ChatMessage> = history
                .iter()
                .map(|m| crate::engine::store::chat_sessions::ChatMessage {
                    attachments: vec![],
                    role: m.role.clone(),
                    content: m.content.clone(),
                })
                .collect();
            if let Err(e) = store.upsert_session(sid, &core_history) {
                tracing::warn!("upsert_session failed: {e:#}");
            }
        }

        // The conversation is persisted above whether or not the provider
        // failed, so a partial answer is not lost. What differs is how the
        // stream ENDS: a failure is the terminal error frame, so a reader
        // cannot mistake a cut-off answer for a finished one. Dropping
        // `frames` without sending is the success path — `write_stream` reads
        // the closed channel as the `end` frame.
        if let Some(e) = stream_err {
            let _ = frames.send(Err(RpcError::internal(e))).await;
        }
    });

    Ok(items)
}
