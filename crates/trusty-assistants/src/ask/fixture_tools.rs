//! A sandbox-only tool layer that replays recorded results (#14169).
//!
//! Why: a rerun of a recorded turn must offer the assistant's real tool list
//! and answer each call as the source answered at that turn, with no send, no
//! write and no network. A live tool would read today's mailbox or act.
//! What: [`replace_if_fixture`] runs where the ask's registry is built. With
//! `TRUSTY_SANDBOX` exactly `1` and [`TOOL_FIXTURE_ENV`] naming a JSON
//! [`Fixture`], every registered tool is replaced by a [`FixtureTool`] with the
//! same schema, so no real executor is reachable. A call is answered, in
//! order: a call whose name and arguments equal a recorded read gets that
//! result (so a read through a tool that also writes is replayed); a fixture
//! write tool gets [`PENDING_APPROVAL`]; `okg_search` searches
//! the sandbox home's OKG copy ([`okg_lines`]); anything else gets
//! [`NO_RECORD`]. A fixture that cannot be read, has another version, holds
//! an unverified read, or whose path is empty leaves every tool answering
//! [`FIXTURE_UNREADABLE`]; fixture mode never falls back to the real tools.
//! Outside a sandbox the variable is ignored with a warning.
//! Test: `super::tests::fixture_tools_tests` — the whole module.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::Value;
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};
use trusty_common::credentials::{SANDBOX_ENV_VAR, sandbox_flag_set};

use super::OKG_SEARCH_TOOL_NAME;
use super::tools::AskTools;

/// The variable naming the fixture file, honoured only in a sandbox.
pub const TOOL_FIXTURE_ENV: &str = "TA_ASK_TOOL_FIXTURE";
/// The only fixture format version read.
pub const FIXTURE_VERSION: u32 = 1;
/// What a write tool answers: proposed, nothing done.
pub const PENDING_APPROVAL: &str =
    "pending approval: this sandbox recorded the request; nothing was sent or written";
/// What a call with no recorded result answers.
pub const NO_RECORD: &str =
    "sandbox fixture: no verified result is recorded for this call; nothing ran";
/// What every tool answers when the fixture is unusable.
pub const FIXTURE_UNREADABLE: &str = "sandbox fixture could not be used; no tool runs";
/// Most OKG lines one search returns.
const MAX_OKG_LINES: usize = 40;
/// Most OKG files one search reads.
const MAX_OKG_FILES: usize = 400;

/// One replayed case's tool answers.
/// Test: `super::tests::fixture_tools_tests::a_recorded_read_is_replayed_and_a_write_is_pending`,
/// `super::tests::fixture_tools_tests::a_recorded_read_wins_over_the_write_answer_of_the_same_tool`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fixture {
    /// Must be [`FIXTURE_VERSION`].
    pub version: u32,
    /// The case id, for the run record.
    pub case: String,
    /// The recorded read results.
    #[serde(default)]
    pub reads: Vec<RecordedRead>,
    /// Tool names that write or send; each answers [`PENDING_APPROVAL`].
    #[serde(default)]
    pub writes: Vec<String>,
}

/// One read call and the result its source gave at the turn's time.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordedRead {
    /// The registered tool name.
    pub tool: String,
    /// The exact arguments; a call matches only when equal.
    pub args: Value,
    /// The text the tool returned.
    pub result: String,
    /// Whether the result was a tool error.
    #[serde(default)]
    pub error: bool,
    /// Set only after the result was checked against its source.
    pub verified: bool,
}

/// The fixture file path for `value` when `sandbox` is the sandbox flag.
///
/// What: `None` (fixture mode off) when `value` is absent, and when `sandbox`
/// is not exactly `1` (a non-empty value is warned: a live assistant never
/// replays). In a sandbox, `Some(Err(_))` for an empty value, else the path.
/// Test: `super::tests::fixture_tools_tests::the_fixture_is_honoured_only_in_a_sandbox`.
pub fn fixture_path(
    sandbox: Option<&OsStr>,
    value: Option<&OsStr>,
) -> Option<Result<PathBuf, &'static str>> {
    let value = value?;
    if !sandbox_flag_set(sandbox) {
        if !value.is_empty() {
            tracing::warn!("ask: {TOOL_FIXTURE_ENV} is set outside a sandbox and is ignored");
        }
        return None;
    }
    // #14169: fixture mode with an empty path refuses; never the real tools.
    if value.is_empty() {
        return Some(Err("the path is empty"));
    }
    Some(Ok(PathBuf::from(value)))
}

/// The fixture at `path`, or why it cannot be used (no content quoted).
/// Test: `super::tests::fixture_tools_tests::an_unverified_or_unreadable_fixture_refuses_every_tool`.
pub fn load(path: &Path) -> Result<Fixture, &'static str> {
    let text = std::fs::read_to_string(path).map_err(|_| "the file cannot be read")?;
    let fixture: Fixture = serde_json::from_str(&text).map_err(|_| "the file is not a fixture")?;
    if fixture.version != FIXTURE_VERSION {
        return Err("the fixture version is not 1");
    }
    if fixture.reads.iter().any(|r| !r.verified) {
        return Err("a recorded read is not verified");
    }
    Ok(fixture)
}

/// Replace `tools`' registry with fixture tools when this process names a
/// fixture in a sandbox; otherwise change nothing. `okg` is the home's OKG.
/// What: logs once per ask that fixture mode is on, with counts only (no
/// fixture content), or why every tool refuses.
/// Test: `super::tests::fixture_tools_tests::every_offered_tool_is_replaced_and_keeps_its_schema`,
/// `super::tests::fixture_tools_tests::an_empty_fixture_path_in_a_sandbox_refuses_every_tool`.
pub(crate) fn replace_if_fixture(tools: &mut AskTools, okg: &Path) {
    let sandbox = std::env::var_os(SANDBOX_ENV_VAR);
    let value = std::env::var_os(TOOL_FIXTURE_ENV);
    let Some(path) = fixture_path(sandbox.as_deref(), value.as_deref()) else {
        return;
    };
    // #14169: an empty path is an unusable fixture, not fixture mode off.
    let fixture = path.and_then(|p| load(&p));
    match &fixture {
        Ok(f) => tracing::info!(
            "ask: tool fixture mode on: reads={} writes={}",
            f.reads.len(),
            f.writes.len()
        ),
        Err(why) => tracing::warn!(
            "ask: tool fixture mode on: {TOOL_FIXTURE_ENV}: {why}; every tool refuses"
        ),
    }
    tools.registry = registry(&tools.registry.schemas(), fixture.ok(), okg);
}

/// A registry of one [`FixtureTool`] per schema in `schemas`.
/// Test: `super::tests::fixture_tools_tests::every_offered_tool_is_replaced_and_keeps_its_schema`.
pub fn registry(schemas: &[Value], fixture: Option<Fixture>, okg: &Path) -> ToolRegistry {
    let answers = Arc::new(Answers {
        fixture,
        okg: okg.to_path_buf(),
    });
    let mut out = ToolRegistry::new();
    for schema in schemas {
        let Some(name) = schema["function"]["name"].as_str() else {
            continue;
        };
        out.register(Arc::new(FixtureTool {
            name: name.to_string(),
            schema: schema.clone(),
            answers: Arc::clone(&answers),
        }));
    }
    out
}

/// What every fixture tool of one ask answers from.
struct Answers {
    /// `None`: the fixture was unusable, so every call refuses.
    fixture: Option<Fixture>,
    /// The sandbox home's OKG copy.
    okg: PathBuf,
}

/// One offered tool in a fixture replay; it never reaches a real executor.
struct FixtureTool {
    name: String,
    schema: Value,
    answers: Arc<Answers>,
}

#[async_trait]
impl ToolExecutor for FixtureTool {
    fn name(&self) -> &str {
        &self.name
    }

    fn schema(&self) -> Value {
        self.schema.clone()
    }

    async fn execute(&self, args: Value) -> ToolResult {
        let refuse = |message: &str| ToolResult::Error {
            message: message.to_string(),
            recoverable: true,
        };
        let Some(fixture) = &self.answers.fixture else {
            return refuse(FIXTURE_UNREADABLE);
        };
        if let Some(read) = fixture
            .reads
            .iter()
            .find(|r| r.tool == self.name && r.args == args)
        {
            return match read.error {
                true => refuse(&read.result),
                false => ToolResult::ok(read.result.clone()),
            };
        }
        if fixture.writes.contains(&self.name) {
            return ToolResult::ok(PENDING_APPROVAL);
        }
        if self.name == OKG_SEARCH_TOOL_NAME {
            let query = args["query"].as_str().unwrap_or_default();
            return match okg_lines(&self.answers.okg, query) {
                Ok(text) => ToolResult::ok(text),
                Err(why) => refuse(&why),
            };
        }
        refuse(NO_RECORD)
    }
}

/// `path:line: text` for each line under `okg` holding every word of `query`
/// (case ignored), in path order, at most [`MAX_OKG_LINES`]; a fixed line
/// when none match. Only `.md` files are read, at most [`MAX_OKG_FILES`].
/// #14169: fails closed, as the live `okg_search` does (#11650). A missing or
/// unreadable copy is an error; so is no match when any file went unread
/// (unreadable, or past [`MAX_OKG_FILES`]). Matches with unread files carry a
/// closing line saying how many were not read.
/// Test: `super::tests::fixture_tools_tests::okg_search_reads_the_sandbox_copy_only`,
/// `super::tests::fixture_tools_tests::okg_search_fails_closed_on_a_missing_or_partial_copy`.
pub fn okg_lines(okg: &Path, query: &str) -> Result<String, String> {
    let terms: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    if terms.is_empty() {
        return Err("okg_search needs a query".into());
    }
    let mut files = Vec::new();
    let mut unread = 0usize;
    // #14169: the copy itself must be readable; a missing one is no "no match".
    let top = std::fs::read_dir(okg)
        .map_err(|_| "okg_search: the sandbox OKG copy is missing or cannot be read".to_string())?;
    collect_md(top, &mut files, &mut unread);
    files.sort();
    unread += files.len().saturating_sub(MAX_OKG_FILES);
    let mut out = Vec::new();
    for file in files.iter().take(MAX_OKG_FILES) {
        let Ok(text) = std::fs::read_to_string(file) else {
            unread += 1;
            continue;
        };
        let shown = file.strip_prefix(okg).unwrap_or(file).display().to_string();
        for (n, line) in text.lines().enumerate() {
            let lower = line.to_lowercase();
            if terms.iter().all(|t| lower.contains(t.as_str())) {
                out.push(format!("{shown}:{}: {}", n + 1, line.trim()));
            }
            if out.len() == MAX_OKG_LINES {
                return Ok(out.join("\n"));
            }
        }
    }
    match (out.is_empty(), unread) {
        (true, 0) => Ok(format!("no OKG line matches {query:?}")),
        (true, n) => Err(format!(
            "okg_search: no match in the files read, but {n} OKG files were not read"
        )),
        (false, 0) => Ok(out.join("\n")),
        (false, n) => Ok(format!("{}\n({n} OKG files were not read)", out.join("\n"))),
    }
}

/// Every `.md` file under the directory `entries` lists, symlinks not
/// followed; each entry that cannot be read adds one to `unread` (#14169).
fn collect_md(entries: std::fs::ReadDir, out: &mut Vec<PathBuf>, unread: &mut usize) {
    for entry in entries {
        let Ok(entry) = entry else {
            *unread += 1;
            continue;
        };
        let Ok(kind) = entry.file_type() else {
            *unread += 1;
            continue;
        };
        let path = entry.path();
        if kind.is_dir() {
            match std::fs::read_dir(&path) {
                Ok(sub) => collect_md(sub, out, unread),
                Err(_) => *unread += 1,
            }
        } else if kind.is_file() && path.extension().is_some_and(|e| e == "md") {
            out.push(path);
        }
    }
}
