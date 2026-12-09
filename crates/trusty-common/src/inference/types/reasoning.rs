//! [`ReasoningBlock`] — a model's reasoning content, kept so it can be replayed.
//!
//! Why (#12453): a Bedrock reasoning model returns `reasoningContent` blocks
//! (readable text with a signature, or an encrypted `redactedContent` blob)
//! next to its text and tool use. The Converse API wants those blocks sent
//! back unchanged on the next turn, and the neutral types had no place to
//! keep them, so the adapter dropped them.
//! What: one provider-neutral enum. Only the Bedrock adapter reads or writes
//! it today; every other adapter ignores it.
//! Test: `inference::bedrock::reasoning_tests::*`.

use serde::{Deserialize, Serialize};

/// One reasoning block of an assistant turn.
///
/// Why: see the module doc.
/// What: [`Self::Text`] is readable reasoning plus the provider's signature
/// when it sent one; [`Self::Redacted`] is encrypted reasoning, held as the
/// base64 of the provider's bytes (the Converse JSON wire form) and replayed
/// byte for byte.
/// Test: `inference::bedrock::reasoning_tests::reply_with_reasoning_text_and_tool_use_keeps_all_three`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ReasoningBlock {
    /// Readable reasoning text.
    Text {
        /// The reasoning text.
        text: String,
        /// The provider's signature over `text`, when it sent one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signature: Option<String>,
    },
    /// Encrypted reasoning the provider returns instead of text.
    Redacted {
        /// Base64 of the provider's encrypted bytes.
        data: String,
    },
}
