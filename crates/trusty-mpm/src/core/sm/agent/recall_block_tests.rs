//! What the memory block says about the exact lookup and a failed recall
//! (#14232), in the chat turn and in the delegation loop.

use std::sync::Arc;

use tempfile::TempDir;
use trusty_memory::engine::retrieval::seed_shared_embedder_with_mock;

use super::super::mock::{MockChatProvider, MockResolver};
use super::super::{AgentRuntime, SessionManagerAgent};
use super::NOT_ANSWERED;
use crate::core::sm::config::{SessionManagerConfig, SmMemoryConfig};
use crate::core::sm::memory::SmMemory;

/// A memory with one fact about `#5290`, exact lookup set to `on`.
async fn memory(dir: &TempDir, on: bool) -> SmMemory {
    seed_shared_embedder_with_mock();
    let memory = SmMemory::open(dir.path().join("palace"), &SmMemoryConfig::default())
        .expect("open SM memory")
        .with_exact_lookup(on);
    memory
        .remember("The login rework of last week closes issue #5290 for good")
        .await
        .expect("remember a fact");
    memory
}

/// An agent over `memory`, and the provider that records its prompts.
fn agent(dir: &TempDir, memory: SmMemory) -> (SessionManagerAgent, MockChatProvider) {
    let provider = MockChatProvider::new("noted", 0.0);
    let config = SessionManagerConfig {
        enabled: true,
        ..SessionManagerConfig::default()
    };
    let resolver = Arc::new(MockResolver::with_provider(provider.clone()));
    let root = dir.path().to_path_buf();
    let agent = SessionManagerAgent::with_runtime(config, resolver, root, Some(memory));
    (agent, provider)
}

/// The block for `message`, as the chat and the delegation loop get it.
async fn block(agent: &SessionManagerAgent, message: &str) -> Option<String> {
    let runtime: &AgentRuntime = agent.runtime_ref().expect("a runtime");
    agent.recall_block(runtime, message).await
}

/// Why: the block held the hits only, so the model could not tell "no memory
/// holds #7777" from "the search failed".
/// What: the note is the last line for a number that a memory holds and for one
/// that none holds, and reaches the chat prompt. A question without a number or
/// name adds no line.
/// Test: itself.
#[tokio::test]
async fn the_block_ends_with_the_note_of_the_exact_lookup() {
    let dir = TempDir::new().expect("tempdir");
    let (agent, provider) = agent(&dir, memory(&dir, true).await);

    for (message, note) in [
        ("what closed #5290?", "1 shown of 1 that holds #5290."),
        ("what closed #7777?", "No memory in this store holds #7777."),
    ] {
        let block = block(&agent, message).await.expect("a block");
        assert_eq!(block.lines().last(), Some(note), "{block}");
        agent.chat(message, Some("c")).await.expect("a chat turn");
        let prompt = provider.last_request().expect("a request").system;
        assert!(prompt.contains(note), "{prompt}");
    }
    let plain = block(&agent, "what about the login rework")
        .await
        .expect("the fact");
    assert_eq!(plain.lines().count(), 1, "the fact and no note: {plain}");
}

/// Why: with the switch off the block must be what it was: the contents only.
/// Test: itself.
#[tokio::test]
async fn with_the_switch_off_the_block_is_the_contents_only() {
    let dir = TempDir::new().expect("tempdir");
    let (agent, _provider) = agent(&dir, memory(&dir, false).await);

    let block = block(&agent, "what closed #5290?").await;

    assert_eq!(
        block.as_deref(),
        Some("The login rework of last week closes issue #5290 for good")
    );
}

/// Why: a failed recall looked like an empty memory, and the delegation loop
/// did not even log it.
/// What: a palace that cannot be opened again gives one line with the switch
/// on, which names no path and no error, and nothing with it off.
/// Test: itself.
#[tokio::test]
async fn a_failed_recall_is_one_line_only_with_the_switch_on() {
    for (on, want) in [(true, Some(NOT_ANSWERED)), (false, None)] {
        let dir = TempDir::new().expect("tempdir");
        let memory = memory(&dir, on).await;
        memory.break_palace();
        assert!(memory.recall("what closed #5290?").await.is_err());
        let (agent, provider) = agent(&dir, memory);

        let block = block(&agent, "what closed #5290?").await;
        assert_eq!(block.as_deref(), want, "switch {on}");

        agent
            .chat("what closed #5290?", Some("c"))
            .await
            .expect("a chat turn");
        let prompt = provider.last_request().expect("a request").system;
        assert_eq!(prompt.contains(NOT_ANSWERED), on, "{prompt}");
        assert_eq!(prompt.contains("Relevant memory:"), on, "{prompt}");
    }
}
