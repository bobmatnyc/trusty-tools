//! Tests for Bedrock `reasoningContent` parsing and replay (#12453).
//!
//! Why: a reasoning model on Bedrock (live trial: `us.amazon.ergo-1.0`)
//! returns `reasoningContent` blocks, including an encrypted
//! `redactedContent`, next to its text and tool use. The adapter dropped
//! them, so the next turn went out without them.
//! What: drives the production converters (`convert`, `stream::drive`)
//! with SDK-built replies and scripted stream events; no AWS call.
//! Test: this module.

use std::collections::VecDeque;

use aws_sdk_bedrockruntime::operation::converse::ConverseOutput as ConverseOutputResponse;
use aws_sdk_bedrockruntime::types::{
    ContentBlock, ContentBlockDelta, ContentBlockDeltaEvent, ContentBlockStart,
    ContentBlockStartEvent, ConversationRole, ConverseOutput as ConverseOutputKind,
    ConverseStreamOutput as ConverseEvent, Message, MessageStopEvent, ReasoningContentBlock,
    ReasoningContentBlockDelta, ReasoningTextBlock, StopReason, ToolUseBlock, ToolUseBlockDelta,
    ToolUseBlockStart,
};
use aws_smithy_types::Blob;
use base64::Engine;
use futures_util::StreamExt;
use serde_json::json;

use super::convert::{build_converse_messages, converse_output_to_chat_response, json_to_document};
use super::stream::{ConverseEventSource, drive};
use crate::inference::error::InferenceError;
use crate::inference::streaming::StreamAssembly;
use crate::inference::types::{ChatMessage, ChatRequest, FunctionCall, ReasoningBlock, ToolCall};

/// Encrypted reasoning bytes, as an opaque provider blob.
const REDACTED: &[u8] = b"\x00\x01opaque-encrypted-reasoning\xff";
const THOUGHT: &str = "The user wants a file listing; call bash.";
const SIGNATURE: &str = "sig-abc123";

fn redacted_base64() -> String {
    base64::engine::general_purpose::STANDARD.encode(REDACTED)
}

/// The two reasoning blocks every test expects, in reply order.
fn expected_reasoning() -> Vec<ReasoningBlock> {
    vec![
        ReasoningBlock::Redacted {
            data: redacted_base64(),
        },
        ReasoningBlock::Text {
            text: THOUGHT.into(),
            signature: Some(SIGNATURE.into()),
        },
    ]
}

/// A Converse reply: redacted reasoning, signed reasoning text, text, tool use.
fn reply_with_reasoning() -> ConverseOutputResponse {
    let thought = ReasoningTextBlock::builder()
        .text(THOUGHT)
        .signature(SIGNATURE)
        .build()
        .expect("build ReasoningTextBlock");
    let tool_use = ToolUseBlock::builder()
        .tool_use_id("call_1")
        .name("bash")
        .input(json_to_document(&json!({"command": "ls"})).expect("doc"))
        .build()
        .expect("build ToolUseBlock");
    let msg = Message::builder()
        .role(ConversationRole::Assistant)
        .content(ContentBlock::ReasoningContent(
            ReasoningContentBlock::RedactedContent(Blob::new(REDACTED)),
        ))
        .content(ContentBlock::ReasoningContent(
            ReasoningContentBlock::ReasoningText(thought),
        ))
        .content(ContentBlock::Text("Listing the files.".into()))
        .content(ContentBlock::ToolUse(tool_use))
        .build()
        .expect("build Message");
    ConverseOutputResponse::builder()
        .output(ConverseOutputKind::Message(msg))
        .stop_reason(StopReason::ToolUse)
        .build()
        .expect("build ConverseOutput")
}

/// Why (#12453): a reply with reasoning plus text plus a tool use must parse
/// and keep all three, so the reasoning can go back next turn.
/// What: converts an SDK-built reply; asserts the text, the tool call and
/// both reasoning blocks (redacted bytes as base64, text with signature).
/// Test: this test.
#[test]
fn reply_with_reasoning_text_and_tool_use_keeps_all_three() {
    let resp = converse_output_to_chat_response(&reply_with_reasoning(), "bedrock/m");
    assert_eq!(resp.first_text().as_deref(), Some("Listing the files."));
    assert_eq!(resp.first_tool_calls().len(), 1);
    assert_eq!(resp.first_tool_calls()[0].id, "call_1");
    assert_eq!(resp.choices[0].message.reasoning, expected_reasoning());
}

/// Why (#12453): Converse wants an assistant turn's reasoning blocks back
/// unchanged, ahead of its text and tool use, on the next request.
/// What: an assistant history message carrying both reasoning blocks plus
/// text and a tool call, answered by a tool result, builds a Converse
/// assistant message whose blocks are redacted reasoning (same bytes),
/// signed reasoning text, text, tool use, in that order.
/// Test: this test.
#[test]
fn replayed_assistant_turn_sends_reasoning_first_and_unchanged() {
    let mut assistant = ChatMessage::assistant("Listing the files.");
    assistant.tool_calls = Some(vec![ToolCall {
        id: "call_1".into(),
        kind: "function".into(),
        function: FunctionCall {
            name: "bash".into(),
            arguments: r#"{"command":"ls"}"#.into(),
        },
    }]);
    assistant.reasoning = expected_reasoning();
    let request = ChatRequest::new(
        "bedrock/m",
        vec![
            ChatMessage::user("list files"),
            assistant,
            ChatMessage::tool_result("call_1", "bash", "a.txt"),
        ],
    );

    let (_, messages) = build_converse_messages(&request).expect("build");
    let blocks = messages[1].content();
    assert_eq!(messages[1].role(), &ConversationRole::Assistant);
    assert_eq!(blocks.len(), 4, "blocks: {blocks:?}");
    match &blocks[0] {
        ContentBlock::ReasoningContent(ReasoningContentBlock::RedactedContent(blob)) => {
            assert_eq!(blob.as_ref(), REDACTED, "redacted bytes must round-trip")
        }
        other => panic!("block 0 must be redacted reasoning, got {other:?}"),
    }
    match &blocks[1] {
        ContentBlock::ReasoningContent(ReasoningContentBlock::ReasoningText(t)) => {
            assert_eq!(t.text(), THOUGHT);
            assert_eq!(t.signature(), Some(SIGNATURE));
        }
        other => panic!("block 1 must be reasoning text, got {other:?}"),
    }
    assert!(matches!(blocks[2], ContentBlock::Text(_)));
    assert!(matches!(blocks[3], ContentBlock::ToolUse(_)));
}

/// A scripted `ConverseStream`: yields each event, then ends cleanly.
struct Script(VecDeque<ConverseEvent>);

#[async_trait::async_trait]
impl ConverseEventSource for Script {
    async fn recv(&mut self) -> Result<Option<ConverseEvent>, InferenceError> {
        Ok(self.0.pop_front())
    }
}

fn delta(block: i32, delta: ContentBlockDelta) -> ConverseEvent {
    ConverseEvent::ContentBlockDelta(
        ContentBlockDeltaEvent::builder()
            .delta(delta)
            .content_block_index(block)
            .build()
            .expect("build ContentBlockDeltaEvent"),
    )
}

fn reasoning(block: i32, part: ReasoningContentBlockDelta) -> ConverseEvent {
    delta(block, ContentBlockDelta::ReasoningContent(part))
}

/// Why (#12453): the agent loop streams every Bedrock turn, so the stream
/// path must keep reasoning too, rebuilt whole from its deltas.
/// What: scripts redacted reasoning on block 0, reasoning text split over two
/// deltas plus a signature on block 1, text on block 2 and a tool use on
/// block 3; drives the production decoder and assembles the result.
/// Test: this test.
#[tokio::test]
async fn streamed_reasoning_reaches_the_assembled_response() {
    let (head, tail) = THOUGHT.split_at(10);
    let events = vec![
        reasoning(
            0,
            ReasoningContentBlockDelta::RedactedContent(Blob::new(REDACTED)),
        ),
        reasoning(1, ReasoningContentBlockDelta::Text(head.into())),
        reasoning(1, ReasoningContentBlockDelta::Text(tail.into())),
        reasoning(1, ReasoningContentBlockDelta::Signature(SIGNATURE.into())),
        delta(2, ContentBlockDelta::Text("Listing the files.".into())),
        ConverseEvent::ContentBlockStart(
            ContentBlockStartEvent::builder()
                .start(ContentBlockStart::ToolUse(
                    ToolUseBlockStart::builder()
                        .tool_use_id("call_1")
                        .name("bash")
                        .build()
                        .expect("build ToolUseBlockStart"),
                ))
                .content_block_index(3)
                .build()
                .expect("build ContentBlockStartEvent"),
        ),
        delta(
            3,
            ContentBlockDelta::ToolUse(
                ToolUseBlockDelta::builder()
                    .input(r#"{"command":"ls"}"#)
                    .build()
                    .expect("build ToolUseBlockDelta"),
            ),
        ),
        ConverseEvent::MessageStop(
            MessageStopEvent::builder()
                .stop_reason(StopReason::ToolUse)
                .build()
                .expect("build MessageStopEvent"),
        ),
    ];

    let mut stream = drive(Script(events.into()));
    let mut assembly = StreamAssembly::new();
    while let Some(event) = stream.next().await {
        assembly.push(event.expect("no stream error"));
    }
    let resp = assembly.into_response("", "bedrock/m");
    assert_eq!(resp.first_text().as_deref(), Some("Listing the files."));
    assert_eq!(resp.first_tool_calls().len(), 1);
    assert_eq!(resp.choices[0].message.reasoning, expected_reasoning());
}

/// Why (#12453): a consumer of the buffered default `chat_stream` must not
/// lose the reasoning a `chat` reply carried.
/// What: a response with reasoning, sent through `buffered_stream` and
/// re-assembled, still carries it.
/// Test: this test.
#[tokio::test]
async fn buffered_stream_round_trip_keeps_reasoning() {
    let resp = converse_output_to_chat_response(&reply_with_reasoning(), "bedrock/m");
    let mut stream = crate::inference::streaming::buffered_stream(resp);
    let mut assembly = StreamAssembly::new();
    while let Some(event) = stream.next().await {
        assembly.push(event.expect("no stream error"));
    }
    let rebuilt = assembly.into_response("", "bedrock/m");
    assert_eq!(rebuilt.choices[0].message.reasoning, expected_reasoning());
}
