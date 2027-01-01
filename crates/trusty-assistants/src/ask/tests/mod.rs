//! Tests for the ask engine (#11650).
//!
//! Why: every test runs offline — a scripted `InferenceAdapter`, a temp
//! `servers.toml` through `McpToolSet::load_at`, and the crate's process-start
//! HOME sandbox. No MCP server is spawned and no network call is made.
//! What: the shared fixtures; the tests live in the submodules.
//! Test: this module IS the test surface.

// #12945: the read-only `about_me` tool and the display-only client surface.
mod about_me_tests;
// #14492: messages to the Architect on the owner's request.
mod architect_messages_tests;
// #12841: no unbacked creation claim, no source file as an artifact.
mod artifact_claims_tests;
// #12453 M48: timing spans for cold-start measurement.
// #13441: `capture` is shared with the daemon's turn-timing tests.
pub(crate) mod ask_timing_tests;
// #14330: attached files: the checks, and whole asks that carry them.
mod attachments_engine_tests;
mod attachments_guard_tests;
pub(crate) mod attachments_input_tests;
mod attachments_notes_tests;
mod attachments_writes_tests;
// #12869: a catch-up search keeps files holding fewer of its terms.
mod catch_up_retrieval_tests;
// #12831: a cited file must exist.
mod cited_sources_tests;
// #14110: an offset from a clock time is calculated, with its day.
mod clock_offset_tests;
mod config_tests;
// #12881: a coverage total must be stated by a source read in the ask.
mod coverage_totals_tests;
// #13773: a tool that reads nothing backs no claim in any answer guard.
mod reads_nothing_tests;
// #12453 M39: an instance-scoped connector (`trusty-things`).
mod connector_scope_tests;
// #13350: the owner's chat reply that declines a handoff proposal.
mod decline_reply_tests;
mod engine_tests;
// #13526: the printed answer is the final message; notices only when due.
mod final_message_tests;
// #14169: call markup the model wrote as text never reaches the answer.
mod tool_markup_tests;
// #14169: the sandbox-only fixed clock behind the date line.
mod prompt_clock_tests;
// #14169: the sandbox-only fixture tool layer.
mod fixture_tools_tests;
// #12453 M24: event and unknown-origin turns get a read-only registry.
mod event_turn_tools_tests;
// #13317: Google writes behind the approved-write wrapper, per-call classes.
mod google_writes_tests;
// #12453: every gworkspace tool runs as the bound account.
mod gw_scope_tests;
// #12797: an owner turn reads a keyed handoff's state without dispatching.
mod handoff_status_tool_tests;
// #14745: the declared AWS profile and region of an assistant.
mod declared_aws_tests;
// #12453 M1.4: `lemonade/` models over a loopback Lemonade stub.
mod lemonade_tests;
// #14751: `[ask] local_only`, over a loopback stub runtime.
mod local_only_tests;
// #12830: live-state answers after replayed turns.
mod live_state_tests;
mod live_state_unit_tests;
// #12453: `send_email`, sent only after the owner's typed yes.
mod mail_tests;
// #12453 M42: trusty-memory reads held to the own palace.
mod memory_read_tests;
// #12453 M47: own-palace memory writes on an owner-channel ask.
mod memory_write_tests;
// #12453 G3: the manifest's memory scopes and allow list on the ask path.
mod memory_permissions_tests;
// #13600: a memory change waits for the owner's yes, and the engine runs it.
mod memory_change_tests;
// #13600: only the owner's typed words are saved without his yes.
mod memory_source_tests;
// #13152: a forget matching several drawers asks first.
mod memory_forget_tests;
// #13892: a save, a list and a forget reach the palace that was checked.
mod memory_hold_tests;
// #14051: the write-only prompts room is never listed on the ask's reads.
mod prompts_room_tests;
// #14324: the daemon leaves that room out, over the real MCP client.
#[cfg(unix)]
mod exclude_room_tests;
// #13178: no save claim stands without a successful write tool call.
mod store_claims_tests;
// #12453: the instance's `[mcp]` table in an ask.
mod mcp_scope_tests;
// #12655: MCP startup before the first model request.
mod mcp_startup_tests;
// #14134: a server that did not connect is retried on a later ask.
mod mcp_retry_tests;
// #12981: the `metro-north` read-only MCP server, exactly two tools.
mod metro_north_scope_tests;
// #12800: the turn of a routine check has no tool.
mod check_turn_tests;
mod recall_tests;
// #12453 R11: the persistent state block.
mod state_tests;
// #12881: a relayed task's status comes only from the source.
mod relayed_status_tests;
// #14169: the offline replay harness.
mod replay_tests;
// #14169: a replay runs only on a model proven local.
mod replay_local_tests;
// #14169: the tools a replay shows, and the verdict on the model's choice.
mod replay_tools_tests;
// #12518: the per-request usage log.
mod request_usage_tests;
// #13525: the `digest` kind cuts every send, draft-creating and handoff tool.
mod digest_kind_tests;
// #13525: reply drafts, filter A over the fixture corpus, and no send tool.
mod reply_drafts_tests;
// #12832 crit 7: `read_saved_markdown` and the reread of an edited article.
mod read_saved_tests;
// #12832: the one write tool, `save_markdown`.
mod save_markdown_tests;
// #13633: trusty-search reads held to the pinned index.
mod search_scope_tests;
// #13461: a non-owner console (`chat`) turn reads only.
mod chat_read_only_tests;
// The line the presence dialog shows for each kind of write action.
mod approval_prompt_tests;
// The present title of an event or task that a proposed write names by its id.
mod approval_item_tests;
// #12975: an owner chat turn and the write-approval gate (2b slice A).
pub(crate) mod chat_owner_presence_tests;
// #13321: a chat yes after unlock grants the PR-1 kinds with no prompt.
mod chat_yes_tests;
// #12795: `save_markdown` with `replace` revises a saved file in place.
mod revise_saved_tests;
// #12795: approval-gated category saves and revision restores.
mod approved_save_tests;
// #13321: the approved-write wrapper and its `ta approve` step.
mod approved_write_tests;
// #13369: declining a pending write action (`pa-` id).
mod approved_write_decline_tests;
// #13772: the archive-eligibility rule and its proposal screen.
mod archive_eligibility_tests;
// #13772: archive and label proposals through the approved-write wrapper.
mod archive_proposal_gate_tests;
// #13772: eligibility reads only code-built facts, never the model's.
mod archive_facts_source_tests;
// #13772: the provider facts source, bound to account and preview.
mod provider_facts_tests;
// #13772: unresolved transactions, and delete, trash and send, are refused.
mod archive_transaction_tests;
// #13772: the `gmail_archive` review rule, its owner-facing text and its run.
mod gmail_archive_tests;
// #12453: `service_directory`, its health states and what it never prints.
mod service_directory_tests;
// #12453 M66: the shared instruction rules, once and first, in every prompt.
mod shared_rules_tests;
// #12453: the Slack read tools without direct messages.
mod slack_read_tests;
// #13538: the per-instance `[slack_read]` channel allowlist.
mod slack_allowlist_tests;
// #12841: a request built on a named document searches the OKG first.
mod source_lookup_tests;
// #12860: a source label must name a known source.
mod source_labels_tests;
// #13419: per-step timing of a thread ask; one line for a slow one.
mod step_timing_tests;
// #12453 M23: origin-labelled threads.
mod thread_tests;
// #13322: the untrusted fence on outside tool results.
// #13437: the read-only native task lists tool.
mod task_lists_tests;
mod tool_fence_engine_tests;
mod tool_fence_tests;
// #13197: the Rust name-line rule against the shared case file.
mod name_line_tests;
// #13620: documents come from the bound index, never a walk.
mod okg_index_tests;
mod tools_tests;
// #13309: a failed or Slack-qualified plain-ask turn stays out of the turn log.
mod turn_left_out_tests;
mod turn_log_tests;
// #13309: a source request no call served gets one line.
mod source_calls_tests;
// #13309: the 2026-12-21 false-match and restated-count cases.
mod unbacked_claim_cases_tests;
// #14561: a typed decline with the chat window's notes, and its lookalikes.
mod window_decline_tests;
// #14560: a typed yes with the chat window's notes, and its lookalikes.
mod window_yes_tests;
// #12453: the read-only web search, HTTP stubbed on loopback.
mod web_search_tests;
// #12832: the writing flow: search by title, multi-word search, handoff replies.
mod writing_tests;
mod writing_unit_tests;
// #12832 crit 10: the article and the teaser both saved in this thread.
mod writing_flow_tests;
mod writing_flow_unit_tests;
// #12921: the own-write tools are opt-in per instance.
mod write_grants_tests;

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use trusty_code::llm::{
    AssistantMessage, ChatChoice, ChatRequest, ChatResponse, FunctionCall, InferenceAdapter,
    InferenceError, ToolCall,
};
use trusty_common::inference::{ProviderCapabilities, ProviderId, capabilities};

use crate::ask::bound_account::{AccountBinding, AccountError};
use crate::ask::gw_scope::SharedBinding;
use crate::assistants::{AssistantHome, AssistantInstanceId};

/// An adapter that replays queued replies and records every request.
pub(crate) struct Scripted {
    replies: Mutex<VecDeque<ChatResponse>>,
    seen: Mutex<Vec<ChatRequest>>,
    on_call: Option<Box<dyn Fn() + Send + Sync>>,
    on_reply: Option<Box<dyn Fn() + Send + Sync>>,
    delay: Option<std::time::Duration>,
}

impl Scripted {
    pub(crate) fn new(replies: Vec<ChatResponse>) -> Self {
        Self {
            replies: Mutex::new(replies.into()),
            seen: Mutex::new(Vec::new()),
            on_call: None,
            on_reply: None,
            delay: None,
        }
    }

    /// Sleep `delay` inside every `chat` call before replying.
    pub(crate) fn delayed(mut self, delay: std::time::Duration) -> Self {
        self.delay = Some(delay);
        self
    }

    /// Run `hook` inside every `chat` call, after the request is recorded.
    pub(crate) fn on_call(mut self, hook: impl Fn() + Send + Sync + 'static) -> Self {
        self.on_call = Some(Box::new(hook));
        self
    }

    /// Why: #13276, a test can time the model call alone, without the
    /// turn-log write and fsync that follow it.
    /// What: runs `hook` inside every `chat` call, after the delay and
    /// before the reply is returned.
    /// Test: `asks_to_two_instances_overlap`.
    pub(crate) fn on_reply(mut self, hook: impl Fn() + Send + Sync + 'static) -> Self {
        self.on_reply = Some(Box::new(hook));
        self
    }

    pub(crate) fn requests(&self) -> Vec<ChatRequest> {
        self.seen.lock().expect("lock").clone()
    }
}

#[async_trait]
impl InferenceAdapter for Scripted {
    fn name(&self) -> &str {
        "scripted"
    }

    fn capabilities(&self) -> &ProviderCapabilities {
        capabilities(ProviderId::OpenRouter)
    }

    async fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, InferenceError> {
        self.seen.lock().expect("lock").push(request.clone());
        if let Some(hook) = &self.on_call {
            hook();
        }
        if let Some(delay) = self.delay {
            tokio::time::sleep(delay).await;
        }
        if let Some(hook) = &self.on_reply {
            hook();
        }
        self.replies
            .lock()
            .expect("lock")
            .pop_front()
            .ok_or_else(|| InferenceError::Provider("script exhausted".into()))
    }
}

fn response(message: AssistantMessage, finish: &str) -> ChatResponse {
    ChatResponse {
        id: "scripted".into(),
        model: String::new(),
        choices: vec![ChatChoice {
            message,
            finish_reason: Some(finish.into()),
        }],
        usage: Default::default(),
    }
}

/// A final text reply.
pub(crate) fn text(body: &str) -> ChatResponse {
    response(
        AssistantMessage {
            content: Some(body.into()),
            tool_calls: vec![],
            reasoning: Vec::new(),
        },
        "stop",
    )
}

/// A reply calling `name` with `args`.
pub(super) fn tool_call(name: &str, args: serde_json::Value) -> ChatResponse {
    response(
        AssistantMessage {
            content: None,
            tool_calls: vec![ToolCall {
                id: "call-1".into(),
                kind: "function".into(),
                function: FunctionCall {
                    name: name.into(),
                    arguments: args.to_string(),
                },
            }],
            reasoning: Vec::new(),
        },
        "tool_calls",
    )
}

/// A provisioned-looking home for `izzie` with instructions, under a temp root.
pub(super) fn instance(tmp: &tempfile::TempDir) -> AssistantHome {
    let id = AssistantInstanceId::new("izzie").expect("valid id");
    let home = AssistantHome::under(tmp.path().join("trusty-agents"), id);
    home.ensure().expect("ensure");
    std::fs::write(
        home.instructions_path(),
        "You are Izzie, the owner's assistant. INSTRUCTIONS-MARKER.\n",
    )
    .expect("write instructions");
    home
}

/// #12453: `prompt` without its `Current date and time:` line and, #13178,
/// its write-tools line, so a test can pin the rest of the system prompt byte
/// for byte. Panics when either line is absent, which is itself the
/// assertion that the model received both.
pub(super) fn without_turn_lines(prompt: &str) -> String {
    let prompt = without_line(prompt, "\nCurrent date and time:");
    without_line(
        &prompt,
        &format!("\n{}", crate::ask::store_claims::WRITE_LINE_PREFIX),
    )
}

/// `prompt` without the line `marker` (a newline, then the line's start) opens.
fn without_line(prompt: &str, marker: &str) -> String {
    let start = prompt
        .find(marker)
        .unwrap_or_else(|| panic!("the system prompt carries {marker:?}"));
    let end = prompt[start + 1..]
        .find('\n')
        .map_or(prompt.len(), |at| start + 1 + at);
    format!("{}{}", &prompt[..start], &prompt[end..])
}

/// #12453: grant `home` the `send_email` tool, as `[grants] send_email =
/// "approve"`. Call it at most once, and not beside another `[grants]` table.
pub(super) fn grant_send_email(home: &AssistantHome) {
    let path = home.config_path();
    let seeded = std::fs::read_to_string(&path).unwrap_or_default();
    let grant = "[grants]\nsend_email = \"approve\"\n";
    std::fs::write(&path, format!("{seeded}\n{grant}")).expect("write config.toml");
}

/// A temp `servers.toml` declaring no servers.
pub(crate) fn empty_servers(tmp: &tempfile::TempDir) -> PathBuf {
    let path = tmp.path().join("servers.toml");
    std::fs::write(&path, "").expect("write servers.toml");
    path
}

/// A fixed gworkspace binding: `Some(account)` resolves to it, `None` is unbound.
struct FixedBinding(Option<&'static str>);

impl AccountBinding for FixedBinding {
    fn resolve(&self, assistant: &str, provider: &str) -> Result<String, AccountError> {
        match self.0 {
            Some(account) => Ok(account.to_string()),
            None => Err(AccountError::NoBinding {
                assistant: assistant.to_string(),
                provider: provider.to_string(),
            }),
        }
    }
}

/// A shared binding that resolves every call to `account`.
pub(super) fn bound_to(account: &'static str) -> SharedBinding {
    Arc::new(FixedBinding(Some(account)))
}

/// A shared binding with no account bound.
pub(super) fn unbound() -> SharedBinding {
    Arc::new(FixedBinding(None))
}

/// The owner's (`cli`) turn with the crate defaults, for a test that builds
/// the registry a write-scoped turn gets.
// #12975: a turn with no origin is read-only, so the test names the owner.
pub(super) fn owner_turn() -> crate::ask::about_me::AboutTurn {
    crate::ask::about_me::AboutTurn {
        origin: Some(crate::ask::AskOrigin::Cli),
        ..crate::ask::about_me::AboutTurn::default()
    }
}

/// The name of every tool in a registry, sorted.
pub(super) fn tool_names(registry: &trusty_code::tools::ToolRegistry) -> Vec<String> {
    let mut names: Vec<String> = registry
        .schemas()
        .iter()
        .filter_map(|s| s["function"]["name"].as_str().map(str::to_string))
        .collect();
    names.sort();
    names
}
