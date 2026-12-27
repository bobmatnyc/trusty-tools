//! The adapter that puts an ask's files on its model requests (#14330).
//!
//! Why: file content must reach the model and nothing else. The transcript,
//! the turn log, the approval gate and the claim guards all read the
//! question; content added there could pose as the owner's words.
//! What: [`wrap`] returns the adapter unchanged for an ask without files. With
//! files, each request is copied and its current question, the last `user`
//! message whose text is exactly the question, gets the images and the
//! fenced block of [`Attached`]. A request without that message is an error,
//! never a request that drops the files.
//! Test: `super::tests::attachments_engine_tests` — the whole module.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use async_trait::async_trait;
use serde_json::Value;
use trusty_code::llm::{ChatRequest, ChatResponse, ChatStream, InferenceAdapter, InferenceError};
use trusty_common::inference::{ProviderCapabilities, ToolChoice};

use super::attachments_input::Attached;

/// `inner`, sending `attached` with `question`; `inner` itself for `None`.
/// Test: `super::tests::attachments_engine_tests::an_ask_without_files_sends_the_same_request`.
pub(super) fn wrap(
    inner: Arc<dyn InferenceAdapter>,
    attached: Option<&Arc<Attached>>,
    question: &str,
) -> Arc<dyn InferenceAdapter> {
    match attached {
        Some(attached) => Arc::new(AttachmentsAdapter {
            inner,
            attached: Arc::clone(attached),
            question: question.to_string(),
        }),
        None => inner,
    }
}

/// See [`wrap`]. Every other trait method is forwarded unchanged.
struct AttachmentsAdapter {
    inner: Arc<dyn InferenceAdapter>,
    attached: Arc<Attached>,
    question: String,
}

impl AttachmentsAdapter {
    /// `request` with the files on its current question.
    fn with_files(&self, request: &ChatRequest) -> Result<ChatRequest, InferenceError> {
        let mut request = request.clone();
        let current = request
            .messages
            .iter_mut()
            .rev()
            .find(|m| m.role == "user" && m.content.as_deref() == Some(self.question.as_str()));
        let Some(message) = current else {
            return Err(InferenceError::Provider(
                "the attached files have no question to go with".into(),
            ));
        };
        message.content = Some(format!("{}{}", self.question, self.attached.block));
        message.images.clone_from(&self.attached.images);
        self.attached.delivered.store(true, Ordering::SeqCst);
        Ok(request)
    }
}

#[async_trait]
impl InferenceAdapter for AttachmentsAdapter {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn capabilities(&self) -> &ProviderCapabilities {
        self.inner.capabilities()
    }

    fn capabilities_for(&self, model: &str) -> &ProviderCapabilities {
        self.inner.capabilities_for(model)
    }

    async fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, InferenceError> {
        self.inner.chat(&self.with_files(request)?).await
    }

    async fn chat_stream(&self, request: &ChatRequest) -> Result<ChatStream, InferenceError> {
        self.inner.chat_stream(&self.with_files(request)?).await
    }

    fn map_tool_choice(&self, choice: ToolChoice) -> Value {
        self.inner.map_tool_choice(choice)
    }

    fn supports_native_tools(&self) -> bool {
        self.inner.supports_native_tools()
    }

    fn supports_prompt_caching(&self) -> bool {
        self.inner.supports_prompt_caching()
    }

    fn supports_structured_output(&self) -> bool {
        self.inner.supports_structured_output()
    }

    fn ensure_structured_output_supported(
        &self,
        request: &ChatRequest,
    ) -> Result<(), InferenceError> {
        self.inner.ensure_structured_output_supported(request)
    }

    fn wants_detailed_usage(&self) -> bool {
        self.inner.wants_detailed_usage()
    }

    fn context_window(&self, model: &str) -> usize {
        self.inner.context_window(model)
    }
}
