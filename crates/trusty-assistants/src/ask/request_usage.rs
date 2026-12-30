//! Per-request token usage for `ta ask`, as JSON Lines (#12518).
//!
//! Why: a study counts a run only when the provider reports cache-read tokens
//! after the run's first LLM request. Account-wide totals cannot separate
//! requests or runs, so `ta ask` writes one line per LLM request.
//! What: [`wrap`] puts a [`RequestUsageAdapter`] around the engine's adapter
//! when a log path is set, and returns the adapter unchanged when it is not.
//! The path comes from [`USAGE_LOG_ENV`] in the `ta ask` client process and
//! travels to the daemon inside the ask request (`AskRequest::usage_log`).
//!
//! Consumer contract:
//! - One path is one run. `request_index` restarts at 0 for every ask, so
//!   give each ask its own path.
//! - A lost write is a warn-only gap: the index is spent and no line is
//!   written. Key on `request_index` and require it to run 0..n with no gap;
//!   a gap means the run's usage is incomplete.
//! - A missing file is an error, not "no requests". An ask daemon from a
//!   build before #12518 that is still running ignores `usage_log` without a
//!   word, and so does a failed first write.
//!
//! Test: `tests::request_usage_tests`.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use async_trait::async_trait;
use futures::StreamExt as _;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use trusty_code::llm::{
    ChatRequest, ChatResponse, ChatStream, ChatStreamEvent, InferenceAdapter, InferenceError,
};
use trusty_common::inference::{ProviderCapabilities, ToolChoice, Usage};

/// The environment variable naming the usage log file. Unset or empty: off.
pub const USAGE_LOG_ENV: &str = "TA_ASK_USAGE_LOG";

/// One line of the usage log: one LLM request's provider-reported usage.
///
/// Why: the study reads cache-read tokens per request, per run; the line
/// carries counts and the model id only, never prompt text or credentials.
/// What: `request_index` is 0-based and counts the requests of one ask that
/// returned a response. The token fields are the adapter's normalized usage
/// (`UsageBlock::into_usage`), which is the provider's own response usage.
/// Limit (#12518, owner decision): trusty-common maps a cache field Bedrock
/// omits to 0, so a missing cache field is written as 0, not null. A run rule
/// of "cache-read > 0" treats both the same.
/// Test: `tests::request_usage_tests::each_request_writes_one_line_with_its_usage`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestUsageLine {
    pub request_index: u32,
    pub model: String,
    pub input_tokens: u32,
    pub output_tokens: u32,
    pub cache_read_tokens: u32,
    pub cache_write_tokens: u32,
}

impl RequestUsageLine {
    /// The line for request `request_index` of `model` with `usage`.
    fn new(request_index: u32, model: &str, usage: &Usage) -> Self {
        Self {
            request_index,
            model: model.to_string(),
            input_tokens: usage.prompt_tokens,
            output_tokens: usage.completion_tokens,
            cache_read_tokens: usage.cache_read_tokens,
            cache_write_tokens: usage.cache_creation_tokens,
        }
    }
}

/// The usage log path in `value` (the env var's value), made absolute against
/// `cwd`; `None` when unset or empty.
///
/// Why: the daemon's working directory is not the client's, so a relative
/// path must be resolved where the user typed it.
/// Test: `tests::request_usage_tests::the_env_value_is_made_absolute_in_the_client`.
pub fn usage_log_from(value: Option<std::ffi::OsString>, cwd: &Path) -> Option<PathBuf> {
    let value = PathBuf::from(value?);
    if value.as_os_str().is_empty() {
        return None;
    }
    Some(if value.is_absolute() {
        value
    } else {
        cwd.join(value)
    })
}

/// [`usage_log_from`] over this process's [`USAGE_LOG_ENV`] and working
/// directory. A working directory that cannot be read leaves a relative path
/// as typed.
pub fn usage_log_from_env() -> Option<PathBuf> {
    let cwd = std::env::current_dir().unwrap_or_default();
    usage_log_from(std::env::var_os(USAGE_LOG_ENV), &cwd)
}

/// `inner` wrapped to log each request's usage to `path`; `inner` itself,
/// unchanged, when `path` is `None`.
///
/// Why: with the option off `ta ask` must behave exactly as before, so no
/// wrapper is built at all.
/// Test: `tests::request_usage_tests::option_off_returns_the_adapter_unwrapped`.
pub fn wrap(inner: Arc<dyn InferenceAdapter>, path: Option<PathBuf>) -> Arc<dyn InferenceAdapter> {
    match path {
        Some(path) => Arc::new(RequestUsageAdapter {
            inner,
            log: Arc::new(UsageLog {
                path,
                thread: None,
                next_index: AtomicU32::new(0),
            }),
        }),
        None => inner,
    }
}

/// Always meter the model loop, independently of the optional study log.
/// The enclosing assistant home scopes the file. Only opaque keys are stored.
pub(super) fn metered(
    inner: Arc<dyn InferenceAdapter>,
    path: PathBuf,
    thread: String,
) -> Arc<dyn InferenceAdapter> {
    Arc::new(RequestUsageAdapter {
        inner,
        log: Arc::new(UsageLog {
            path,
            thread: Some(thread),
            next_index: AtomicU32::new(0),
        }),
    })
}

struct UsageLog {
    thread: Option<String>,
    path: PathBuf,
    next_index: AtomicU32,
}

impl UsageLog {
    /// Append the line for `model` and `usage` under the next index.
    ///
    /// What: one `write_all` of the whole line to a file opened in append
    /// mode. A write failure is logged at warn and never fails the ask: the
    /// model call already happened, and an error here could trigger a retry.
    /// The index is spent either way, so a lost line shows as a gap. A lost
    /// metered row is also counted in [`LOST_METERED`] and written as a
    /// `{"lost": n}` row ahead of the next good row to the same ledger. Only
    /// the metered ledger gets a missing folder created: it is the home's own
    /// `stores/`, while a study path is the caller's.
    /// Test: `tests::request_usage_tests::a_failed_write_answers_and_leaves_an_index_gap`,
    /// `tests::request_usage_tests::a_home_without_a_stores_folder_records_every_request`,
    /// `tests::request_usage_tests::a_lost_metered_write_is_counted_on_the_next_good_write`,
    /// `tests::request_usage_tests::a_metered_row_stamps_at_with_six_fraction_digits`.
    fn record(&self, model: &str, usage: &Usage) {
        let index = self.next_index.fetch_add(1, Ordering::SeqCst);
        let line = RequestUsageLine::new(index, model, usage);
        let Some(thread) = &self.thread else {
            let written = serde_json::to_string(&line)
                .map_err(std::io::Error::other)
                .and_then(|text| self.append(text));
            if let Err(error) = written {
                tracing::warn!(path = %self.path.display(), %error, "ask: usage line not written");
            }
            return;
        };
        let tokens = [
            line.input_tokens,
            line.output_tokens,
            line.cache_read_tokens,
            line.cache_write_tokens,
        ];
        let cost = crate::usage::pricing::metered_cost_usd(model, tokens);
        // See #12453: microseconds, which Python 3.9 `fromisoformat` reads.
        let at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
        let row = serde_json::json!({
            "id": uuid::Uuid::new_v4(),
            "at": at,
            "thread": thread,
            "usage": line,
            "estimated_usd": cost,
        });
        // See #12453: a lost metered row is counted, never silent. The lock
        // also keeps the count and the append of one ledger in step.
        let mut counts = LOST_METERED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let pending = counts.get(&self.path).copied().unwrap_or(0);
        let mut text = String::new();
        if pending > 0 {
            let marker = serde_json::json!({ "lost": pending, "at": at, "thread": thread });
            text.push_str(&marker.to_string());
            text.push('\n');
        }
        text.push_str(&row.to_string());
        // #14364: a fresh home can have no `stores/` yet; the turn log makes
        // it only after the model has answered.
        let folder = self.path.parent().map_or(Ok(()), std::fs::create_dir_all);
        match folder.and_then(|()| self.append(text)) {
            Ok(()) => {
                counts.remove(&self.path);
            }
            Err(error) => {
                counts.insert(self.path.clone(), pending.saturating_add(1));
                tracing::warn!(
                    path = %self.path.display(),
                    %error,
                    lost = pending.saturating_add(1),
                    "ask: metered usage row not written"
                );
            }
        }
    }

    /// Append `text` and a newline to the log in one `write_all`.
    fn append(&self, mut text: String) -> std::io::Result<()> {
        text.push('\n');
        let mut opts = std::fs::OpenOptions::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        opts.create(true)
            .append(true)
            .open(&self.path)?
            .write_all(text.as_bytes())
    }
}

/// Metered rows lost per ledger path since that ledger's last good write.
///
/// Why: each ask builds its own [`UsageLog`], so the count must outlive one
/// ask to reach the next good write (#12453). A daemon restart drops it; the
/// warn line stays.
static LOST_METERED: std::sync::Mutex<std::collections::BTreeMap<PathBuf, u32>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

/// The model id for a line: what the provider served, else what was asked.
fn model_of<'a>(response_model: &'a str, request: &'a ChatRequest) -> &'a str {
    if response_model.is_empty() {
        &request.model
    } else {
        response_model
    }
}

/// An adapter that forwards every call and logs each response's usage.
///
/// Why/What: see [`wrap`]. Every trait method is forwarded, so the wrapped
/// backend's identity and capabilities are unchanged.
/// Test: `tests::request_usage_tests`.
struct RequestUsageAdapter {
    inner: Arc<dyn InferenceAdapter>,
    log: Arc<UsageLog>,
}

#[async_trait]
impl InferenceAdapter for RequestUsageAdapter {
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
        let response = self.inner.chat(request).await?;
        let usage = response.usage.clone().into_usage();
        self.log.record(model_of(&response.model, request), &usage);
        Ok(response)
    }

    /// Forward the stream and log the usage its terminal `Done` carries.
    ///
    /// What: the line names the requested model. Unlike [`Self::chat`], no
    /// resolved model is available: the stream's `Done` carries none. `ta ask`
    /// takes the `chat` path; this one exists so a streaming caller is logged.
    async fn chat_stream(&self, request: &ChatRequest) -> Result<ChatStream, InferenceError> {
        let stream = self.inner.chat_stream(request).await?;
        let log = Arc::clone(&self.log);
        let model = request.model.clone();
        Ok(Box::pin(stream.map(move |event| {
            if let Ok(ChatStreamEvent::Done(done)) = &event {
                log.record(&model, &done.usage);
            }
            event
        })))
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
