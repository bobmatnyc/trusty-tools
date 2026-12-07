//! Converse `reasoningContent` <-> [`ReasoningBlock`] (#12453).
//!
//! Why: a Bedrock reasoning model (live trial: `us.amazon.ergo-1.0`) returns
//! reasoning blocks, one of them an encrypted `redactedContent`, next to its
//! text and tool use, and the Converse API wants them back unchanged on the
//! next turn. The adapter dropped them on parse, so they were never replayed.
//! What: [`from_converse`] maps a reply block to a [`ReasoningBlock`];
//! [`to_converse`] maps it back to a request block; [`StreamedReasoning`]
//! rebuilds whole blocks from `ConverseStream` reasoning deltas.
//! Test: `super::reasoning_tests::*`.

use std::collections::BTreeMap;

use aws_sdk_bedrockruntime::types::{
    ContentBlock, ReasoningContentBlock, ReasoningContentBlockDelta, ReasoningTextBlock,
};
use aws_smithy_types::Blob;
use base64::Engine;

use crate::inference::error::InferenceError;
use crate::inference::types::ReasoningBlock;

fn encode(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// The neutral form of one Converse reply reasoning block.
///
/// What: reasoning text keeps its signature; redacted content becomes the
/// base64 of its bytes. `None` for an SDK variant this build does not know.
/// Test: `super::reasoning_tests::reply_with_reasoning_text_and_tool_use_keeps_all_three`.
pub(super) fn from_converse(block: &ReasoningContentBlock) -> Option<ReasoningBlock> {
    match block {
        ReasoningContentBlock::ReasoningText(t) => Some(ReasoningBlock::Text {
            text: t.text().to_string(),
            signature: t.signature().map(str::to_string),
        }),
        ReasoningContentBlock::RedactedContent(blob) => Some(ReasoningBlock::Redacted {
            data: encode(blob.as_ref()),
        }),
        _ => None,
    }
}

/// The Converse request block that replays `block` unchanged.
///
/// What: text with its signature, or redacted content decoded back to the
/// provider's bytes.
/// Errors: [`InferenceError::Provider`] when stored redacted data is not
/// base64 or the SDK refuses the text block.
/// Test: `super::reasoning_tests::replayed_assistant_turn_sends_reasoning_first_and_unchanged`.
pub(super) fn to_converse(block: &ReasoningBlock) -> Result<ContentBlock, InferenceError> {
    let reasoning = match block {
        ReasoningBlock::Text { text, signature } => {
            let text_block = ReasoningTextBlock::builder()
                .text(text)
                .set_signature(signature.clone())
                .build()
                .map_err(|e| InferenceError::Provider(format!("build ReasoningTextBlock: {e}")))?;
            ReasoningContentBlock::ReasoningText(text_block)
        }
        ReasoningBlock::Redacted { data } => {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(data)
                .map_err(|e| InferenceError::Provider(format!("redacted reasoning: {e}")))?;
            ReasoningContentBlock::RedactedContent(Blob::new(bytes))
        }
    };
    Ok(ContentBlock::ReasoningContent(reasoning))
}

/// One reasoning block being rebuilt from its stream deltas.
#[derive(Debug, Default)]
struct PartialReasoning {
    text: String,
    signature: Option<String>,
    redacted: Vec<u8>,
}

/// Reasoning blocks rebuilt from `ConverseStream` deltas.
///
/// Why: a streamed reply spreads one reasoning block over several deltas
/// (text fragments, then a signature; or a redacted blob), keyed by the
/// block's `contentBlockIndex`; the next turn needs the whole block.
/// What: [`Self::push`] folds a delta into its block; [`Self::finish`]
/// returns the blocks in content-block order.
/// Test: `super::reasoning_tests::streamed_reasoning_reaches_the_assembled_response`.
#[derive(Debug, Default)]
pub(super) struct StreamedReasoning {
    blocks: BTreeMap<i32, PartialReasoning>,
}

impl StreamedReasoning {
    /// Fold one reasoning delta into the block at `index`.
    pub(super) fn push(&mut self, index: i32, delta: &ReasoningContentBlockDelta) {
        let block = self.blocks.entry(index).or_default();
        match delta {
            ReasoningContentBlockDelta::Text(text) => block.text.push_str(text),
            ReasoningContentBlockDelta::Signature(sig) => block.signature = Some(sig.clone()),
            ReasoningContentBlockDelta::RedactedContent(blob) => {
                block.redacted.extend_from_slice(blob.as_ref())
            }
            _ => {}
        }
    }

    /// The rebuilt blocks, in content-block order.
    ///
    /// What: a block with redacted bytes is [`ReasoningBlock::Redacted`];
    /// any other is [`ReasoningBlock::Text`].
    pub(super) fn finish(&self) -> Vec<ReasoningBlock> {
        self.blocks
            .values()
            .map(|b| {
                if b.redacted.is_empty() {
                    ReasoningBlock::Text {
                        text: b.text.clone(),
                        signature: b.signature.clone(),
                    }
                } else {
                    ReasoningBlock::Redacted {
                        data: encode(&b.redacted),
                    }
                }
            })
            .collect()
    }
}
