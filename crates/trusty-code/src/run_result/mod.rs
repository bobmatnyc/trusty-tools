//! The trusty-cloud run result file, `metrics.json`, schema 1 (#14139).
//!
//! Why: the Cloud Sessions page reads one file per run and nothing else. The
//! format is fixed in `docs/reference/tc-run-result-format.md`; this type is
//! its machine-checked copy, so a renamed or dropped field fails a test rather
//! than a page.
//! What: [`RunResult`](crate::run_result::RunResult) and its parts. Every
//! struct refuses unknown keys and requires every key, because the format never
//! leaves a key out: a value that is not measured is the string `"unknown"`
//! ([`Figure`](crate::run_result::Figure)). The driver (#14140) is the only
//! writer of the file; `tcode` supplies the model and turn figures through its
//! transcript and the `LlmRequested`/`LlmResponded` events.
//! [`RunResult::from_json`](crate::run_result::RunResult::from_json) also
//! checks `schema_version`. The driver's
//! idempotent `--finalize <run-dir>` step lands in #14140.
//! Test: `run_result::tests::the_reference_example_parses`,
//! `run_result::tests::a_renamed_field_is_refused`,
//! `run_result::tests::another_schema_version_is_refused`.

mod figure;

#[cfg(test)]
mod tests;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub use figure::{Figure, UNKNOWN};

/// The `schema_version` this type reads and writes.
pub const SCHEMA_VERSION: u32 = 1;

/// Why [`RunResult::from_json`] refused a file.
#[derive(Debug, thiserror::Error)]
pub enum RunResultError {
    #[error("run result is not schema {SCHEMA_VERSION}: {0}")]
    Json(#[from] serde_json::Error),
    #[error("run result has schema_version {0}, this reader knows {SCHEMA_VERSION}")]
    Version(u32),
}

/// One run's result file. See the module docs and the reference doc.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunResult {
    pub schema_version: u32,
    pub updated_at: DateTime<Utc>,
    pub run: Run,
    pub times: Times,
    pub models: Models,
    pub usage: Usage,
    /// One entry per model call: `tcode` events, matched with signer entries.
    pub calls: Figure<Vec<Call>>,
    pub cost: Cost,
    pub test: TestOutcome,
    pub teardown: Teardown,
    pub reconciliation: Reconciliation,
}

impl RunResult {
    /// Parse a `metrics.json` text, refusing any other schema version.
    ///
    /// Test: `run_result::tests::the_reference_example_parses`,
    /// `run_result::tests::another_schema_version_is_refused`.
    pub fn from_json(text: &str) -> Result<Self, RunResultError> {
        let result: Self = serde_json::from_str(text)?;
        if result.schema_version != SCHEMA_VERSION {
            return Err(RunResultError::Version(result.schema_version));
        }
        Ok(result)
    }
}

/// What the run is, where it runs, and how far it got.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Run {
    pub run_id: String,
    /// The `tcode` session; follow-up tasks reuse it.
    pub session_id: Figure<String>,
    pub repo: String,
    /// The pinned commit the run checked out.
    pub sha: String,
    pub task: String,
    pub mode: RunMode,
    /// The state of the WORK, kept apart from the node's state.
    pub work_status: WorkStatus,
    /// Whether a reviewer or owner accepted the result; unknown until one decides.
    pub accepted: Figure<bool>,
    pub node: Node,
}

/// How the run is driven.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunMode {
    /// One driver runs one task list. The only mode built today.
    Directed,
    /// Reserved for a later design; no producer writes it yet.
    Factory,
    /// Reserved: trusty-hive delegation and control across sessions.
    Hive,
}

/// The state of the run's work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkStatus {
    Queued,
    Running,
    Done,
    Failed,
    Cancelled,
}

/// The machine the run uses. Holds no account, profile or role name.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Node {
    pub provider: String,
    pub instance_type: String,
    pub region: String,
    pub status: Figure<NodeStatus>,
}

/// The state of the node: active until the work stops, then decommissioned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeStatus {
    Provisioning,
    Active,
    Decommissioning,
    Decommissioned,
    Failed,
}

/// Wall-clock times, ISO-8601 UTC.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Times {
    pub started: DateTime<Utc>,
    pub checkout_done: Figure<DateTime<Utc>>,
    /// From the signer log, written at call end: an upper bound.
    pub first_response: Figure<DateTime<Utc>>,
    pub ended: Figure<DateTime<Utc>>,
    pub duration_ms: Figure<u64>,
    pub tasks: Figure<Vec<TaskTime>>,
}

/// One task of the run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskTime {
    pub started: DateTime<Utc>,
    pub ended: Figure<DateTime<Utc>>,
    pub duration_ms: Figure<u64>,
    pub status: WorkStatus,
}

/// The model id each role ran on (`TurnRecord.model`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Models {
    pub pm: Figure<String>,
    pub coder: Figure<String>,
}

/// Transcript usage grouped by role: `pm`, and every other role as `coder`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Usage {
    pub pm: RoleUsage,
    pub coder: RoleUsage,
}

/// One role's turns and tokens.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoleUsage {
    pub turns: Figure<u32>,
    pub input_tokens: Figure<u64>,
    pub output_tokens: Figure<u64>,
    pub cache_read_tokens: Figure<u64>,
    pub cache_write_tokens: Figure<u64>,
}

/// One model call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Call {
    /// Unknown on a call only the signer saw.
    pub role: Figure<CallRole>,
    /// The model `tcode` reported (`LlmResponded.model`).
    pub model: Figure<String>,
    /// The model on the signer's entry: the per-call proof of the effective model.
    pub signer_model: Figure<String>,
    pub input_tokens: Figure<u64>,
    pub output_tokens: Figure<u64>,
    pub cache_read_tokens: Figure<u64>,
    pub cache_write_tokens: Figure<u64>,
    pub latency_ms: Figure<u64>,
    pub result: Figure<CallResult>,
}

/// The role a call ran for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallRole {
    Pm,
    Coder,
}

/// How one model call ended. Also the `result` of `Event::LlmResponded`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallResult {
    Ok,
    Failed,
}

/// The run's cost, in USD.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cost {
    pub pm_usd: Figure<f64>,
    pub coder_usd: Figure<f64>,
    pub model_usd: Figure<f64>,
    /// The VM, counted once.
    pub compute_usd: Figure<f64>,
    /// The parts measured so far: a lower bound, shown as "at least".
    pub known_usd: Figure<f64>,
    pub total_usd: Figure<f64>,
    pub budget_usd: Figure<f64>,
    pub budget_left_usd: Figure<f64>,
    pub cost_basis: CostBasis,
    pub is_worst_case: Figure<bool>,
    /// False while `compute_usd` is an estimate.
    pub is_final: bool,
}

impl Cost {
    /// `model_usd` + `compute_usd`, unknown when either is.
    ///
    /// Test: `run_result::tests::the_example_cost_follows_the_rules`.
    pub fn derived_total(&self) -> Figure<f64> {
        Figure::total([self.model_usd, self.compute_usd])
    }

    /// The measured parts of the total. While `model_usd` is unknown, its
    /// measured part is whichever of `pm_usd` and `coder_usd` is known.
    ///
    /// Test: `run_result::tests::the_example_cost_follows_the_rules`.
    pub fn derived_known(&self) -> f64 {
        let model = match self.model_usd {
            Figure::Known(usd) => usd,
            Figure::Unknown => Figure::known_part([self.pm_usd, self.coder_usd]),
        };
        model + Figure::known_part([self.compute_usd])
    }
}

/// What `model_usd` was taken from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CostBasis {
    Signer,
    PriceTable,
}

/// The driver's own test run; the last one counts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TestOutcome {
    pub command: Figure<String>,
    pub exit_code: Figure<i32>,
}

/// The teardown check.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Teardown {
    pub result: Figure<TeardownResult>,
    /// `[]` only after a check found nothing.
    pub leftover: Figure<Vec<String>>,
}

/// What the teardown check found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TeardownResult {
    Clean,
    Leftovers,
    Failed,
}

/// Signer figures against transcript figures.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reconciliation {
    /// All four token kinds summed.
    pub signer_tokens: Figure<u64>,
    pub transcript_tokens: Figure<u64>,
    pub signer_usd: Figure<f64>,
    pub transcript_usd: Figure<f64>,
    /// Tokens differ, or USD differs by more than 0.01.
    pub mismatch: Figure<bool>,
}
