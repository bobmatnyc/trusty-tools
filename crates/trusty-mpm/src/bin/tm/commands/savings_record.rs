//! `tm savings record` runner — the summarizer reader's writer (#13629).
//!
//! Why: tm stays the only savings-ledger writer, so the document reader in
//! trusty-summarizer records its read and build rows by spawning this command
//! rather than writing the ledger itself.
//! What: [`run`] builds the row with `read_row` or `build_row` and writes it
//! through `record_once`, which writes a read once per `read_id` and a build
//! once per `doc_version`. A refused id or form, an unreadable ledger or key
//! index, and a failed write are errors (exit non-zero); the caller logs and
//! drops them.
//! Test: `record_writes_a_read_once_per_read_id`,
//! `record_writes_a_build_once_per_doc_version`,
//! `record_refuses_a_row_it_cannot_write`; parsing by
//! `cli_parses_savings_record_read_and_build`.

use std::path::Path;

use anyhow::Context;
use trusty_mpm::core::savings::{AppendOnce, default_savings_log};
use trusty_mpm::core::savings_summarizer::{
    BuildMeasure, ReadMeasure, build_row, read_row, record_once,
};

use crate::cli::SavingsRecordKind;

/// Record one measurement on the default ledger and say what happened.
pub(crate) fn run(kind: SavingsRecordKind) -> anyhow::Result<()> {
    let ledger = default_savings_log().context("resolve the savings ledger")?;
    match record(&ledger, &kind)? {
        AppendOnce::AlreadyPresent => println!("already recorded; nothing written"),
        _ => println!("recorded"),
    }
    Ok(())
}

/// Write `kind` to `ledger` once.
///
/// Why: a ledger path argument lets a test write a temp ledger.
/// What: builds the row, then `record_once`; returns `Appended` or
/// `AlreadyPresent`. A row the builder refuses, an unreadable ledger or key
/// index (`LedgerUnreadable`), and an IO error are `Err`.
/// Test: `record_writes_a_read_once_per_read_id`,
/// `record_writes_a_build_once_per_doc_version`,
/// `record_refuses_a_row_it_cannot_write`.
pub(crate) fn record(ledger: &Path, kind: &SavingsRecordKind) -> anyhow::Result<AppendOnce> {
    let row = match kind {
        SavingsRecordKind::Read {
            session_id,
            read_id,
            doc_version,
            form,
            full_tokens,
            returned_tokens,
            input_per_million,
            model_source,
            estimated,
        } => read_row(&ReadMeasure {
            session_id: session_id.as_str(),
            read_id: read_id.as_str(),
            doc_version: doc_version.as_str(),
            form: form.as_str(),
            full_tokens: *full_tokens,
            returned_tokens: *returned_tokens,
            input_per_million: *input_per_million,
            model_source: model_source.as_str(),
            estimated: *estimated,
        })
        .context("refused the read row")?,
        SavingsRecordKind::Build {
            session_id,
            doc_version,
            input_tokens,
            output_tokens,
            cost_usd,
            model_source,
            estimated,
        } => build_row(&BuildMeasure {
            session_id: session_id.as_str(),
            doc_version: doc_version.as_str(),
            input_tokens: *input_tokens,
            output_tokens: *output_tokens,
            cost_usd: *cost_usd,
            model_source: model_source.as_str(),
            estimated: *estimated,
        })
        .context("refused the build row")?,
    };
    match record_once(ledger, &row).context("write the summarizer row")? {
        AppendOnce::LedgerUnreadable => anyhow::bail!(
            "could not read the savings ledger or its key index at {}; nothing written",
            ledger.display()
        ),
        outcome => Ok(outcome),
    }
}

#[cfg(test)]
#[path = "savings_record_tests.rs"]
mod tests;
