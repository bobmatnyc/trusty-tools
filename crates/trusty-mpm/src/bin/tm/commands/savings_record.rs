//! `tm savings record` runner — the summarizer reader's writer (#13629).
//!
//! Why: tm stays the only savings-ledger writer, so the document reader in
//! trusty-summarizer records its read and build rows by spawning this command
//! rather than writing the ledger itself.
//! What: [`run`] builds the row with `read_row` or `build_row` and writes it
//! through `record_once`, which writes a read once per `read_id` and a build
//! once per `doc_version`. A read without a caller price is priced by
//! [`price_session_model`], from the sources and table the divert and compress
//! rows use. A refused id or form, a model with no known price, an unreadable
//! model record, ledger or key index, and a failed write are errors (exit
//! non-zero); the caller logs and drops them.
//! Test: `record_writes_a_read_once_per_read_id`,
//! `record_writes_a_build_once_per_doc_version`,
//! `record_refuses_a_row_it_cannot_write`,
//! `record_writes_nothing_when_the_price_lookup_fails`; parsing by
//! `cli_parses_savings_record_read_and_build` and
//! `cli_savings_record_read_price_is_optional`; the built binary by
//! `tests/tm_savings_record_price_13629.rs`.

use std::path::Path;

use anyhow::Context;
use trusty_mpm::core::savings::{AppendOnce, default_savings_log};
use trusty_mpm::core::savings_divert::{ParentModel, price_session_model};
use trusty_mpm::core::savings_summarizer::{
    BuildMeasure, ReadMeasure, build_row, read_row, record_once,
};

use crate::cli::SavingsRecordKind;

/// Record one measurement on the default ledger and say what happened.
pub(crate) fn run(kind: SavingsRecordKind) -> anyhow::Result<()> {
    let ledger = default_savings_log().context("resolve the savings ledger")?;
    match record(&ledger, &kind, session_price)? {
        AppendOnce::AlreadyPresent => println!("already recorded; nothing written"),
        _ => println!("recorded"),
    }
    Ok(())
}

/// The model `session_id` runs and its input price (#13629).
///
/// Why: the statusline hook writes the session's model record under the
/// managed root (`TRUSTY_MPM_ROOT`, config chain), so it is read from there.
/// What: [`price_session_model`] on that root; an unresolved root, an
/// unreadable model record or a model with no known price is `Err`.
/// Test: `a_read_without_a_price_takes_the_session_models_price`,
/// `a_model_with_no_known_price_writes_nothing_and_is_named`,
/// `an_unreadable_model_record_writes_nothing`.
fn session_price(session_id: &str) -> anyhow::Result<ParentModel> {
    let root = super::managed_root::resolve_managed_paths(None)?.root;
    Ok(price_session_model(&root, session_id)?)
}

/// Write `kind` to `ledger` once.
///
/// Why: the ledger path and `price` arguments let a test write a temp ledger
/// without the machine's model sources.
/// What: builds the row, then `record_once`; returns `Appended` or
/// `AlreadyPresent`. `price` is asked only for a read with no caller price.
/// A row the builder refuses, a failed `price`, an unreadable ledger or key
/// index (`LedgerUnreadable`), and an IO error are `Err`.
/// Test: `record_writes_a_read_once_per_read_id`,
/// `record_writes_a_build_once_per_doc_version`,
/// `record_refuses_a_row_it_cannot_write`,
/// `record_writes_nothing_when_the_price_lookup_fails`.
pub(crate) fn record(
    ledger: &Path,
    kind: &SavingsRecordKind,
    price: impl FnOnce(&str) -> anyhow::Result<ParentModel>,
) -> anyhow::Result<AppendOnce> {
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
        } => {
            // #13629: the price and the label naming its model come from one
            // place; clap refuses a caller label without a caller price.
            let (input_per_million, model_source) = match input_per_million {
                Some(rate) => (*rate, model_source.as_str()),
                None => {
                    let model =
                        price(session_id.as_str()).context("could not price the read row")?;
                    // #11034: a model can have no rate; a read without one is refused.
                    let rate = model
                        .input_per_million
                        .with_context(|| format!("no input price for model {:?}", model.id))?;
                    (rate, model.source)
                }
            };
            read_row(&ReadMeasure {
                session_id: session_id.as_str(),
                read_id: read_id.as_str(),
                doc_version: doc_version.as_str(),
                form: form.as_str(),
                full_tokens: *full_tokens,
                returned_tokens: *returned_tokens,
                input_per_million,
                model_source,
                estimated: *estimated,
            })
            .context("refused the read row")?
        }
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
