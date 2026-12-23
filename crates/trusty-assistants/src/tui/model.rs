//! The chat server's JSON, as `ta tui` reads it (#12453 I6).
//!
//! Why: the web page and the terminal render from the same server JSON; these
//! types are the terminal's reading of it, and nothing else.
//! What: serde types for `GET /api/assistants`, `GET /api/threads`, one
//! thread with its turns, `GET <prefix>/projects`, the turn-start answer and
//! the stream's events. Every field the server may leave out is optional or
//! defaulted, as the page's script treats it.
//! Test: `the_fixture_parses_into_the_view_types` (`tests/tui_contract.rs`),
//! which reads the JSON captured from the server's routes.

use serde::Deserialize;
use serde_json::Value;

/// `GET /api/assistants`.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct AssistantList {
    /// The id the unprefixed routes answer for.
    #[serde(default)]
    pub default: String,
    /// The assistants the server serves.
    #[serde(default)]
    pub assistants: Vec<AssistantInfo>,
}

/// One assistant of [`AssistantList`].
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct AssistantInfo {
    pub id: String,
    #[serde(default)]
    pub name: String,
}

/// `GET /api/threads[?assistant=<id>]`: every thread without its turns, newest first.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct ThreadList {
    #[serde(default)]
    pub threads: Vec<ThreadSummary>,
    #[serde(default)]
    pub assistants: Vec<String>,
}

/// One thread without its turns; also the answer of the thread POST routes.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct ThreadSummary {
    pub id: String,
    pub assistant: String,
    pub name: String,
    pub project: String,
    #[serde(default)]
    pub project_source: String,
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default)]
    pub updated: f64,
}

/// `GET <prefix>/threads/<id>`: the whole thread, turns included.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct Thread {
    pub id: String,
    pub assistant: String,
    pub name: String,
    pub project: String,
    #[serde(default)]
    pub project_source: String,
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default)]
    pub turns: Vec<Turn>,
}

impl Thread {
    /// Take the name and project a `thread` event or a POST answer carries.
    pub fn rename(&mut self, name: &str, project: &str, project_source: &str) {
        self.name = name.to_string();
        self.project = project.to_string();
        self.project_source = project_source.to_string();
    }
}

/// One turn: the owner's message and the assistant's saved reply with its work record.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct Turn {
    #[serde(default)]
    pub turn_id: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    /// The whole shown reply; the result when the turn predates the work record.
    #[serde(default)]
    pub reply: String,
    /// `open` while streaming, then `done`, `failed` or `interrupted`.
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub work: Vec<WorkStep>,
    /// The text after the last tool step.
    #[serde(default)]
    pub result: Option<String>,
    #[serde(default)]
    pub files: Vec<ProducedFile>,
    #[serde(default)]
    pub worked_ms: Option<f64>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub viz: Option<Value>,
}

/// One file the owner attached to a turn.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct Attachment {
    #[serde(default)]
    pub id: String,
    pub name: String,
}

/// One step of a turn's work: `text` said before a tool step, or a `tool` step.
///
/// `running` is the terminal's own kind for a tool step still in flight; the
/// server never sends it.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct WorkStep {
    pub kind: String,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub ms: Option<f64>,
}

/// A file a turn produced: a `file` event, and an entry of a turn's `files`.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct ProducedFile {
    pub name: String,
    #[serde(default)]
    pub size: u64,
    /// `image`, `text` or `file`.
    #[serde(default)]
    pub kind: String,
    /// A server path, `/api/...`.
    #[serde(default)]
    pub url: String,
    /// A text file's first lines.
    #[serde(default)]
    pub preview: Option<String>,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
}

/// `GET <prefix>/projects`.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct ProjectList {
    #[serde(default)]
    pub projects: Vec<String>,
}

/// `POST <prefix>/chat/turn`'s answer.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct TurnStarted {
    pub turn_id: String,
    pub thread: ThreadSummary,
}

/// The `thread` stream event: the name the reply gave the thread.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct ThreadEvent {
    pub id: String,
    pub name: String,
    pub project: String,
    #[serde(default)]
    pub project_source: String,
}

/// One event of `GET <prefix>/chat/stream/<turn id>`.
#[derive(Debug, Clone, PartialEq)]
pub enum StreamEvent {
    /// Conversational text.
    Chunk(String),
    /// A tool step started (`true`) or finished (`false`); its content never leaves the server.
    Tool {
        running: bool,
    },
    File(ProducedFile),
    Viz(Value),
    Thread(ThreadEvent),
    Failure(String),
    Done,
}

impl StreamEvent {
    /// The event one SSE record names; `None` for an event `ta tui` does not read.
    ///
    /// Test: `stream_events_parse_from_the_fixture` (`tests/tui_contract.rs`).
    pub fn from_record(event: &str, data: &str) -> Option<Self> {
        let v: Value = serde_json::from_str(data).ok()?;
        let text = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
        Some(match event {
            "chunk" => Self::Chunk(text("text")?),
            "tool" => Self::Tool {
                running: text("state").as_deref() == Some("running"),
            },
            "file" => Self::File(serde_json::from_value(v).ok()?),
            "viz" => Self::Viz(v),
            "thread" => Self::Thread(serde_json::from_value(v).ok()?),
            "failure" => Self::Failure(text("error").unwrap_or_default()),
            "done" => Self::Done,
            _ => return None,
        })
    }
}
