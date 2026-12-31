//! `tm savings` command group — read the tool-output savings ledgers (#11033).
//!
//! Why: `compress` and opportunity rows were written but never shown, so the
//! owner could not see how much tool output was compressed.
//! What: [`SavingsAction`] — `status`, and `record` for the summarizer
//! reader's rows (#13629).
//! Test: `cli_parses_savings_status`, `cli_parses_savings_record_read_and_build`
//! in `divert_cli_tests.rs`.

use clap::{Subcommand, ValueEnum};

/// Grouping for `tm savings status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum SavingsGroupArg {
    /// Group by tool type (bash, mcp, read, …).
    Tool,
    /// Group by the subagent the hook event named (#10973); `main` is the main
    /// thread and `unknown` a row with no name.
    Subagent,
}

#[derive(Debug, Subcommand)]
pub(crate) enum SavingsAction {
    /// Per-day tool-output tokens seen, compressed and saved, and why the rest
    /// was skipped.
    ///
    /// Reads `usage/savings.jsonl` (`compress` rows) and
    /// `usage/opportunity/<day>.jsonl`. Tokens are bytes/4. The would-save
    /// column is an upper bound: opportunity rows are a dry run. A day whose
    /// `<day>.dropped` marker exists gets its own line naming the dry-run
    /// opportunity rows dropped and their share of the day; savings totals are
    /// not affected. `--by subagent` groups by the subagent the hook event
    /// or the `compress` row names; a row with no name, as every older one, is
    /// `unknown`.
    Status {
        /// How to group each day's rows.
        #[arg(long, value_enum, default_value_t = SavingsGroupArg::Tool)]
        by: SavingsGroupArg,
        /// Days to show, ending today (UTC).
        #[arg(long, default_value_t = 7)]
        days: u32,
        /// Print the report as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Record one Trusty Summarizer measurement on the savings ledger.
    ///
    /// The document reader runs this once per read and once per summary
    /// build; nothing else should. A read is written once per `--read-id` and
    /// a build once per `--doc-version`; a repeat writes nothing. Ids are
    /// opaque (1-128 of `A-Za-z0-9-_.:`), never a path, title or text.
    Record {
        /// Which measurement to record.
        #[command(subcommand)]
        kind: SavingsRecordKind,
    },
}

/// The two summarizer row kinds `tm savings record` takes (#13629).
#[derive(Debug, Subcommand)]
pub(crate) enum SavingsRecordKind {
    /// One read: the whole document against what the reader returned.
    ///
    /// `--read-id` must be unique across sessions: a second read with the
    /// same id, from any session, is taken as a retry and not written.
    Read {
        /// The session the read ran in.
        #[arg(long)]
        session_id: String,
        /// Opaque id of this read, unique across sessions.
        #[arg(long)]
        read_id: String,
        /// Opaque version id of the document (a content hash).
        #[arg(long)]
        doc_version: String,
        /// The form returned: full, summary, outline, not_ready or passage.
        #[arg(long)]
        form: String,
        /// Tokens of the whole document.
        #[arg(long)]
        full_tokens: u64,
        /// Tokens the reader returned.
        #[arg(long)]
        returned_tokens: u64,
        /// Input price of the session's model, USD per million tokens.
        ///
        /// Default: the price of the model `--session-id` runs, from the
        /// sources the divert and compress rows use. A model with no known
        /// price, or an unreadable model record, is an error and writes
        /// nothing.
        // #13629: the reader knows neither the model nor its price.
        #[arg(long)]
        input_per_million: Option<f64>,
        /// Which source named the model `--input-per-million` prices.
        ///
        /// Refused without `--input-per-million`: the row then names the
        /// source the resolver used (env, statusline or config-fallback).
        // #13629: clap ignores the default value here, so only a given flag
        // needs the price.
        #[arg(long, default_value = "", requires = "input_per_million")]
        model_source: String,
        /// The token counts are estimates, not tokenizer counts.
        #[arg(long)]
        estimated: bool,
    },
    /// One summary build: the model tokens and cost it took.
    Build {
        /// The session the build ran in.
        #[arg(long)]
        session_id: String,
        /// Opaque version id of the document the summary is for.
        #[arg(long)]
        doc_version: String,
        /// Model input tokens the build used.
        #[arg(long)]
        input_tokens: u64,
        /// Model output tokens the build produced.
        #[arg(long)]
        output_tokens: u64,
        /// What the build cost, USD.
        #[arg(long)]
        cost_usd: f64,
        /// Which source named the model.
        #[arg(long, default_value = "")]
        model_source: String,
        /// The token counts are estimates, not tokenizer counts.
        #[arg(long)]
        estimated: bool,
    },
}
