//! The bulk-read diversion savings producer (#6959).
//!
//! Why: `tm divert bulk-read` (#6887) already answers a blocked read on a cheap
//! Haiku worker and prints a paragraph where the session would have ingested a
//! whole file. What it did not do was say what that was worth. This module is
//! the second producer for the #6958 ledger: one row per successful diversion,
//! so the `💸` statusline segment folds real diversion traffic alongside the
//! instruction-compression rows.
//!
//! What: [`record_divert`], called from `tm divert bulk-read`'s success arm. It
//! prices the token delta — the file bytes the parent never read, minus the
//! summary bytes it did — at the PARENT session's input rate, subtracts what the
//! worker itself billed, and appends one
//! [`crate::core::savings::SavingsRow`] with `technique = "divert"`.
//!
//! **The formula, in one sentence.** `tokens_saved` is the diverted files'
//! token count minus the returned summary's; `cost_saved_usd` is that delta at
//! the parent model's published input rate, minus the worker's own reported
//! cost.
//!
//! Three properties the feature depends on:
//!
//! - **Only a successful diversion writes.** A fall-through — no worker, a
//!   worker error, `is_error` in the child's JSON — never reaches this module,
//!   because the caller exits on that path before it is called.
//! - **A non-positive delta writes nothing.** A summary at least as large as the
//!   files it summarises saved nothing, and a worker that cost more than the
//!   avoided tokens were worth saved nothing either. Both decline rather than
//!   report a fabricated positive.
//! - **A ledger failure is not a diversion failure.** The summary is already on
//!   stdout by the time this runs. An unwritable ledger logs a `warn!` and
//!   nothing else — the agent still gets its answer.
//!
//! **Which model the row is priced at (#6972).** [`choose_parent_model`] takes
//! the first of three sources that answers: [`SESSION_MODEL_ENV`], then the id
//! the `statusLine` hook recorded for this session
//! ([`crate::core::session_model`]), then the launcher's config chain. Only the
//! middle one reflects what Claude Code is actually running, and only the last
//! one always answers — so a row that landed on it carries
//! [`MODEL_SOURCE_CONFIG_FALLBACK`] in its `model_source` and logged a `warn!`
//! when it was written.
//!
//! Test: the inline suite in `savings_divert_tests.rs` —
//! `a_hand_computed_delta_matches_the_row`,
//! `no_row_when_the_summary_is_not_smaller_than_the_files`,
//! `divert_row_carries_the_named_technique`,
//! `no_row_at_a_zero_rate`,
//! `an_unpriced_diversion_names_the_worker_cost_and_claims_no_saving`,
//! `a_fable_parent_session_produces_a_priced_row`,
//! `a_ledger_write_failure_does_not_fail_the_diversion`,
//! `parent_model_precedence_table`, `divert_row_names_the_model_source`.

use std::path::Path;

use crate::core::savings::{
    BYTES_PER_TOKEN, SURFACE_TM, SavingsRow, TECHNIQUE_DIVERT, append_row, now_ts,
};
use crate::core::session_model::{
    MODEL_SOURCE_CONFIG_FALLBACK, MODEL_SOURCE_ENV, MODEL_SOURCE_STATUSLINE, read_session_model,
    try_read_session_model,
};

/// The environment variable naming the model the PARENT session runs on.
///
/// Why (#6959): the row is attributed to the parent session, so it must be
/// priced at the parent's rate — pricing a diverted Opus read at Haiku's rate
/// would understate the saving several times over. Claude Code exports no
/// model variable of its own to a hook child (#6972), so in practice this is
/// present only when the operator pins a model through it — which is why it
/// stays the top of the precedence: an explicit pin outranks anything inferred.
/// What: `ANTHROPIC_MODEL`. Absent or blank falls through to the statusline
/// record and then the config chain; see [`choose_parent_model`].
/// Test: `env_wins_over_every_other_source`.
pub const SESSION_MODEL_ENV: &str = "ANTHROPIC_MODEL";

/// The parent session's model, its input rate, and where the model came from.
///
/// Why (#6972): the row needs all three — the slug for the `basis` string, the
/// rate for the arithmetic, and the source so a wrong price is diagnosable
/// without reproducing the machine's config.
/// What: `input_per_million` is USD per million input tokens, `None` for a model
/// with no certain price (#11034); `source` is one of the `MODEL_SOURCE_*`
/// constants.
/// Test: `divert_row_names_the_model_source`.
#[derive(Debug, Clone, PartialEq)]
pub struct ParentModel {
    /// The model slug the price table was queried with.
    pub id: String,
    /// That model's published input rate, USD per million tokens, when the
    /// table has one certain rate for it.
    pub input_per_million: Option<f64>,
    /// Which of the three sources named [`ParentModel::id`].
    pub source: &'static str,
}

/// Why [`price_session_model`] has no price for a session (#13629).
///
/// Why: a caller that must report the refusal has to name the model, which a
/// bare `None` loses.
/// Test: `an_unpriced_model_is_an_error_naming_the_model`,
/// `an_unreadable_model_record_writes_nothing`.
#[derive(Debug, thiserror::Error)]
pub enum SessionPriceError {
    /// The shared table has no single price for the model.
    #[error("no single known input price for model {model:?} (named by {named_by})")]
    Unpriced {
        /// The slug the price table was queried with.
        model: String,
        /// Which of the three sources named it.
        named_by: &'static str,
    },
    /// The session has a model record, and it could not be read.
    #[error("cannot read the model record of session {session_id:?}")]
    UnreadableRecord {
        /// The session whose record it is.
        session_id: String,
        /// The read error.
        source: std::io::Error,
    },
}

/// The smallest cost delta worth a row.
///
/// Why (#6959): a diversion whose worker billed EXACTLY what the avoided tokens
/// were worth does not compute to `0.0` — the subtraction leaves float residue
/// around `4e-17`, which a bare `> 0.0` test accepts. That row would then carry
/// its full `tokens_saved` into the statusline fold while claiming no money, so
/// a diversion that saved nothing would move the token figure. One micro-dollar
/// is the resolution the row's own `basis` prints at; below it there is no
/// measurement to report.
/// What: `1e-6` USD.
/// Test: `no_row_when_the_worker_cost_exceeds_the_saving`.
pub(crate) const MIN_COST_SAVED_USD: f64 = 1e-6;

/// Append one `divert` row for a diversion that answered.
///
/// Why: the caller has the three numbers and nothing else — it should not also
/// have to know the price table, the row shape, or which failures are worth a
/// row. Taking the framework `root` as an argument (rather than resolving
/// `FrameworkPaths::default()` here) is what keeps the writer and the statusline
/// reader on the SAME root: `tm` resolves `--root` / `TRUSTY_MPM_ROOT` at the
/// call site, and both the ledger and the #6972 model record hang off it.
/// What: declines on an empty `session_id` or a non-positive delta; otherwise
/// appends the row to
/// [`crate::core::savings::savings_log_in`]. Every failure is a `warn!` and a
/// return — never an error to the caller.
/// Test: `a_recorded_diversion_folds_into_the_session_total`,
/// `no_row_without_a_session_id`,
/// `a_ledger_write_failure_does_not_fail_the_diversion`.
pub fn record_divert(
    root: &Path,
    session_id: &str,
    file_bytes: usize,
    summary_bytes: usize,
    worker_cost_usd: f64,
) {
    record_divert_with(
        root,
        session_id,
        file_bytes,
        summary_bytes,
        worker_cost_usd,
        || resolve_session_price(root, session_id),
    );
}

/// [`record_divert`] with the price lookup injected.
///
/// Why: the decline branches and the fail-open write branch are both assertable
/// from a tempdir this way, with no configured model and no `set_var` — this
/// crate's bin target carries an env-mutation ratchet (#5544) and a process-wide
/// mutation corrupts sibling tests regardless.
/// What: see [`record_divert`]. `price` resolves the parent model, its
/// USD-per-million input rate, and which source named it.
/// Test: `a_ledger_write_failure_does_not_fail_the_diversion`,
/// `no_row_without_a_session_id`.
fn record_divert_with(
    root: &Path,
    session_id: &str,
    file_bytes: usize,
    summary_bytes: usize,
    worker_cost_usd: f64,
    price: impl FnOnce() -> ParentModel,
) {
    if session_id.trim().is_empty() {
        tracing::warn!("no parent session id: writing no divert savings row");
        return;
    }
    let ledger = crate::core::savings::savings_log_in(root);
    let Some(row) = divert_row(
        session_id,
        file_bytes,
        summary_bytes,
        worker_cost_usd,
        price,
    ) else {
        return;
    };
    // #6959: the answer is already on stdout — a ledger failure must not turn a
    // diversion that worked into one that failed.
    if let Err(source) = append_row(&ledger, &row) {
        tracing::warn!(
            ledger = %ledger.display(),
            %source,
            "could not append the divert savings row"
        );
    }
}

/// Build the row, or decline to.
///
/// Why: separating the arithmetic from the IO is what makes every decline a unit
/// test rather than a filesystem assertion, and it is where the "never fabricate
/// a positive" rule lives.
/// What: file tokens FLOOR and summary tokens CEIL, so rounding can only
/// understate the saving. Declines when the summary is not smaller than the
/// files, when the worker cost is not an amount, or when it eats the whole
/// delta. #11034: with no certain price for the parent model the row keeps its
/// tokens, is marked `cost_unknown`, and names the worker's own cost in `basis`.
/// Whether that worker cost ate the saving is then unknown too.
/// Test: `a_hand_computed_delta_matches_the_row`,
/// `no_row_when_the_summary_is_not_smaller_than_the_files`,
/// `no_row_when_the_worker_cost_exceeds_the_saving`,
/// `an_unpriced_diversion_names_the_worker_cost_and_claims_no_saving`.
fn divert_row(
    session_id: &str,
    file_bytes: usize,
    summary_bytes: usize,
    worker_cost_usd: f64,
    price: impl FnOnce() -> ParentModel,
) -> Option<SavingsRow> {
    let file_tokens = (file_bytes as f64 / BYTES_PER_TOKEN).floor() as i64;
    let summary_tokens = (summary_bytes as f64 / BYTES_PER_TOKEN).ceil() as i64;
    let tokens_saved = file_tokens - summary_tokens;
    if tokens_saved <= 0 {
        tracing::debug!(
            session_id,
            file_tokens,
            summary_tokens,
            "the diversion returned no smaller than it read; writing no savings row"
        );
        return None;
    }
    if !worker_cost_usd.is_finite() || worker_cost_usd < 0.0 {
        tracing::warn!(
            session_id,
            worker_cost_usd,
            "the worker cost is not an amount; writing no savings row"
        );
        return None;
    }
    let ParentModel {
        id: model,
        input_per_million,
        source,
    } = price();
    let (cost_saved_usd, priced) = match input_per_million {
        Some(rate) => {
            let cost = (tokens_saved as f64 / 1_000_000.0) * rate - worker_cost_usd;
            if !cost.is_finite() || cost < MIN_COST_SAVED_USD {
                tracing::debug!(
                    session_id,
                    tokens_saved,
                    worker_cost_usd,
                    "the worker cost the whole delta; writing no savings row"
                );
                return None;
            }
            let basis = format!(
                "priced at {model} ({source}) input ${rate}/Mtok, less worker \
                 ${worker_cost_usd:.6}"
            );
            (cost, basis)
        }
        // #11034: the tokens are real; the money is not known, so not claimed.
        None => (
            0.0,
            format!(
                "saving not priced: no certain price for {model} ({source}); \
                 worker cost ${worker_cost_usd:.6}"
            ),
        ),
    };
    Some(SavingsRow {
        ts: now_ts(),
        session_id: session_id.to_string(),
        technique: TECHNIQUE_DIVERT.to_string(),
        tokens_saved,
        // #7179: the percent segment's denominator — the diverted files'
        // token count before the worker ever ran. `file_tokens` is a floor of
        // a non-negative byte count, so it is never negative.
        tokens_before: file_tokens as u64,
        cost_saved_usd,
        basis: format!(
            "files {file_tokens} tok - summary {summary_tokens} tok, \
             at {BYTES_PER_TOKEN} B/token, {priced}"
        ),
        model_source: source.to_string(),
        surface: SURFACE_TM.to_string(),
        cost_unknown: input_per_million.is_none(),
    })
}

/// Pick the parent session's model from the three sources, most trusted first.
///
/// Why (#6972): this is the precedence the whole issue is about, and it is pure
/// so it can be driven with every combination of present and absent sources
/// without a `set_var`, a configured machine, or a written file. Before #6972
/// the middle rung did not exist: the env variable is absent on every machine
/// Claude Code has not been told to pin a model on, so every diversion fell
/// straight to the config chain's Sonnet default and an Opus session
/// under-reported by five times.
/// What: `env` outranks `statusline` outranks the config chain, because an
/// operator's explicit pin beats what the harness observed, which beats what the
/// launcher would have guessed. `config` is a closure so the last resort — which
/// reads config off disk — is not paid for when a better source answered.
/// Test: `parent_model_precedence_table`, `env_wins_over_every_other_source`,
/// `the_statusline_record_outranks_the_config_chain`,
/// `the_config_chain_is_the_last_resort`.
fn choose_parent_model(
    env_model: Option<String>,
    statusline_model: Option<String>,
    config: impl FnOnce() -> String,
) -> (String, &'static str) {
    let usable = |m: Option<String>| m.filter(|s| !s.trim().is_empty());
    if let Some(model) = usable(env_model) {
        return (model.trim().to_string(), MODEL_SOURCE_ENV);
    }
    if let Some(model) = usable(statusline_model) {
        return (model.trim().to_string(), MODEL_SOURCE_STATUSLINE);
    }
    (config(), MODEL_SOURCE_CONFIG_FALLBACK)
}

/// Resolve the PARENT session's model, its input price, and its source.
///
/// Why: the saving is what the parent did not spend, so it is priced at the
/// parent's rate, never the worker's. The price table is
/// `trusty_common::inference::pricing` — the one this feature already uses — and
/// a model it does not know has no rate here, never a guess (#11034).
/// #13818: that includes Haiku 5.5. Its price depends on the prompt size of each
/// request, and a saving is not tied to one request.
/// What: [`name_session_model`], then the table's input rate, `None` when it has
/// none. An unreadable statusline record counts as absent.
/// Test: `resolve_session_price_agrees_with_the_shared_table`,
/// `a_session_without_one_certain_price_keeps_its_tokens_with_the_cost_unknown`,
/// `an_unreadable_model_record_counts_as_absent_for_a_diversion`.
pub(crate) fn resolve_session_price(root: &Path, session_id: &str) -> ParentModel {
    let (model, source) = name_session_model(
        session_id,
        std::env::var(SESSION_MODEL_ENV).ok(),
        read_session_model(root, session_id),
    );
    ParentModel {
        input_per_million: trusty_common::inference::pricing(&model).map(|p| p.input),
        id: model,
        source,
    }
}

/// `resolve_session_price` for a caller that must report why it has no price.
///
/// Why (#13629): the CLI that books a read exits non-zero on a row it cannot
/// price, and must name the model.
/// What: the same sources and price table. One difference: a statusline record
/// that exists but cannot be read is an error, not a config-chain guess, unless
/// [`SESSION_MODEL_ENV`] names the model and the record is not needed.
/// Test: `a_read_without_a_price_takes_the_session_models_price`,
/// `a_model_with_no_known_price_writes_nothing_and_is_named`,
/// `an_unreadable_model_record_writes_nothing`,
/// `a_pinned_model_does_not_need_the_record`.
pub fn price_session_model(
    root: &Path,
    session_id: &str,
) -> Result<ParentModel, SessionPriceError> {
    let pinned = std::env::var(SESSION_MODEL_ENV).ok();
    let recorded = match try_read_session_model(root, session_id) {
        Ok(recorded) => recorded,
        Err(_) if pinned.as_deref().is_some_and(|m| !m.trim().is_empty()) => None,
        Err(source) => {
            return Err(SessionPriceError::UnreadableRecord {
                session_id: session_id.to_string(),
                source,
            });
        }
    };
    let (model, source) = name_session_model(session_id, pinned, recorded);
    price_model(model, source)
}

/// The session's model and which source named it.
///
/// What: [`choose_parent_model`] over `pinned` ([`SESSION_MODEL_ENV`]),
/// `recorded` (the statusline record, #6972), and the same `resolve_pm_model`
/// chain that produced the session's own `--model` flag. Landing on the config
/// chain emits one `warn!` naming it, because that price is a guess the operator
/// cannot otherwise see.
/// Test: `parent_model_precedence_table`,
/// `a_session_with_no_model_record_takes_the_config_chains_price`.
fn name_session_model(
    session_id: &str,
    pinned: Option<String>,
    recorded: Option<String>,
) -> (String, &'static str) {
    let (model, source) = choose_parent_model(pinned, recorded, || {
        let config = crate::core::config::MpmConfig::load_default();
        crate::core::model_inject::resolve_pm_model(&config, None)
    });
    if source == MODEL_SOURCE_CONFIG_FALLBACK {
        // #6972: no statusline render has recorded this session's model yet, so
        // the price is whatever the launcher would have guessed.
        tracing::warn!(
            session_id,
            %model,
            env = SESSION_MODEL_ENV,
            // Shared with the other producers, so the message names no technique.
            "no statusline model record for this session; pricing the savings row \
             from the config chain, which may not be the model the session runs"
        );
    }
    (model, source)
}

/// `model`'s input price from the shared table; an unknown one is an error.
///
/// Test: `an_unpriced_model_is_an_error_naming_the_model`.
fn price_model(model: String, source: &'static str) -> Result<ParentModel, SessionPriceError> {
    match trusty_common::inference::pricing(&model) {
        Some(pricing) => Ok(ParentModel {
            id: model,
            input_per_million: Some(pricing.input),
            source,
        }),
        None => Err(SessionPriceError::Unpriced {
            model,
            named_by: source,
        }),
    }
}

#[cfg(test)]
#[path = "savings_divert_tests.rs"]
mod tests;
