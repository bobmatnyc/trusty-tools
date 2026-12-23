//! What `tm secrets set` prints for one `SetResponse`, and its exit status
//! (#14103, design §2.1).
//!
//! Why: a mirrored `set` writes the Keychain and 1Password. It is a success
//! only when both stores confirm; any other answer must not read as
//! "stored". A bridge script branches on the exit status and the `--json`
//! object, never on prose.
//! What: [`exit_for`] applies the ruled precedence; [`report`] prints one
//! line per store, then the confirmation (exit 0) or returns a
//! [`VerbExit`] whose message is the summary; `--json` prints one object
//! instead of the lines. A single-store answer (no `backends`) prints the
//! confirmation line as before #14103. Nothing printed carries a value; the
//! mask is printed only on a confirmed human-mode set.
//! Test: `vault_cli_tests.rs` — `set_mirrored_*`, `set_stopped_*`,
//! `set_exit_precedence_is_4_5_3_6`, `set_json_shape_matches_contract`.

use std::io::Write;

use serde::Serialize;
use serde_json::json;
use trusty_secrets::SecretKey;
use trusty_secrets::api::methods::{BackendResult, SetOutcome, SetResponse, StoreOutcome};

use super::exit::{self, VerbExit};

/// Width of the store column in the per-store lines.
const STORE_COLUMN: usize = 12;

/// `value`'s wire name, e.g. `exists_same`.
pub(super) fn wire<T: Serialize>(value: &T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| "unknown".to_owned())
}

/// The confirmation word for `outcome`.
// #14103: `Stopped` is named; it fell through to "stored" before.
pub(super) fn outcome_word(outcome: SetOutcome) -> String {
    match outcome {
        SetOutcome::New => "new".to_owned(),
        SetOutcome::Updated => "updated".to_owned(),
        SetOutcome::Stopped => "stopped".to_owned(),
        // `SetOutcome` is `#[non_exhaustive]`.
        other => wire(&other),
    }
}

/// Whether `row`'s store holds the value now.
fn confirmed(row: &BackendResult) -> bool {
    matches!(
        row.outcome,
        StoreOutcome::Saved | StoreOutcome::Updated | StoreOutcome::ExistsSame
    )
}

/// The exit status of `response`.
///
/// What: precedence 4, 5, 3, 6 (Architect ruling 2026-12-23):
/// `reconciliation_needed` is 4; a `failed` row is 5; a `conflict` row is
/// 3; `outcome: stopped` is 6. Otherwise a row that did not confirm is 5,
/// and everything else, a single-store set included, is 0.
/// Test: `set_exit_precedence_is_4_5_3_6`.
pub(super) fn exit_for(response: &SetResponse) -> i32 {
    let rows = &response.backends;
    let any = |outcome: StoreOutcome| rows.iter().any(|r| r.outcome == outcome);
    if response.reconciliation_needed {
        exit::RECONCILIATION_NEEDED
    } else if any(StoreOutcome::Failed) {
        exit::FAILED
    } else if any(StoreOutcome::Conflict) {
        exit::CONFLICT
    } else if response.outcome == SetOutcome::Stopped {
        exit::STOPPED
    } else if rows.iter().any(|r| !confirmed(r)) {
        exit::FAILED
    } else {
        exit::OK
    }
}

/// ` (reason)`, or nothing when `row` has no reason.
fn reason_suffix(row: &BackendResult) -> String {
    row.reason
        .as_deref()
        .map(|r| format!(" ({r})"))
        .unwrap_or_default()
}

/// One `backend outcome (reason)` phrase.
fn row_text(row: &BackendResult) -> String {
    let reason = reason_suffix(row);
    format!("{} {}{reason}", row.backend, wire(&row.outcome))
}

/// The one-line summary of a `response` that is not a success.
///
/// What: `(stopped) secret set KEY: nothing written` for a stopped set,
/// else `secret set KEY: stored in N of M stores`; then each store that
/// neither confirmed nor was skipped, and `reconcile by hand` when the
/// daemon asks for it.
/// Test: `set_mirrored_partial_failure_exits_5_and_not_success_line`.
pub(super) fn summary(key: &SecretKey, response: &SetResponse) -> String {
    let rows = &response.backends;
    let mut line = if response.outcome == SetOutcome::Stopped {
        format!("(stopped) secret set {key}: nothing written")
    } else {
        let stored = rows.iter().filter(|r| confirmed(r)).count();
        format!(
            "secret set {key}: stored in {stored} of {} stores",
            rows.len()
        )
    };
    for row in rows
        .iter()
        .filter(|r| !confirmed(r) && r.outcome != StoreOutcome::Skipped)
    {
        line.push_str("; ");
        line.push_str(&row_text(row));
    }
    if response.reconciliation_needed {
        line.push_str("; reconcile by hand");
    }
    line
}

/// Print `response` for `key` and return its exit status as the result.
///
/// Test: see the module docs.
pub(super) fn report(
    key: &SecretKey,
    response: &SetResponse,
    as_json: bool,
    out: &mut dyn Write,
) -> anyhow::Result<()> {
    let code = exit_for(response);
    if as_json {
        // #14103: the bridge contract; never the mask or the value.
        let object = json!({
            "key": key,
            "ok": code == exit::OK,
            "outcome": wire(&response.outcome),
            "reconciliation_needed": response.reconciliation_needed,
            "exit": code,
            "backends": response.backends,
        });
        writeln!(out, "{object}")?;
    } else {
        for row in &response.backends {
            let (store, outcome) = (row.backend.to_string(), wire(&row.outcome));
            let reason = reason_suffix(row);
            writeln!(
                out,
                "{store:<width$} {outcome}{reason}",
                width = STORE_COLUMN
            )?;
        }
        if code == exit::OK {
            let word = outcome_word(response.outcome);
            writeln!(out, "({word}) secret set {key}: {}", response.masked)?;
        }
    }
    if code == exit::OK {
        return Ok(());
    }
    Err(VerbExit::new(code, summary(key, response)).into())
}
