//! `ta handoff <instance> --resolve <key> [--note <text>]` (#12453, item 2).
//!
//! Why: an open delegation is listed to the instance on every ask until the
//! user says it is dealt with. Resolving records that; it dispatches nothing
//! and undoes nothing at the target.
//! What: [`resolve`] appends one `Resolved` record under the ledger lock.
//! Test: `super::tests::flow_tests::resolve_records_once_and_refuses_unknown_keys`.

use serde::Serialize;

use super::ledger::{self, Ledger, LedgerRecord};
use super::{HandoffError, validate_key};
use crate::assistants::AssistantHome;

/// What [`resolve`] did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ResolveReport {
    pub key: String,
    /// True when the key was already resolved and nothing was written.
    pub already_resolved: bool,
}

/// Mark `key` resolved in `home`'s ledger.
///
/// What, in order: refuse a stopped instance before any ledger access;
/// validate the key; under the ledger lock refuse a key with no intent
/// ([`HandoffError::UnknownKey`]); report an already-resolved key without
/// writing; else append and sync a `Resolved` record.
/// Test: `super::tests::flow_tests::resolve_records_once_and_refuses_unknown_keys`.
pub async fn resolve(
    home: &AssistantHome,
    key: &str,
    note: Option<&str>,
) -> Result<ResolveReport, HandoffError> {
    if let Some(reason) = crate::lifecycle::refusal(home) {
        return Err(HandoffError::Stopped(reason));
    }
    let key = validate_key(key)?;
    let path = Ledger::path_for(home);
    // A key never handed off has no ledger; do not create one to say so.
    if !path.exists() {
        return Err(HandoffError::UnknownKey { key });
    }
    let mut ledger = Ledger::open(&path).await?;
    let Some(entry) = ledger.entries().remove(&key) else {
        return Err(HandoffError::UnknownKey { key });
    };
    if entry.resolved.is_some() {
        return Ok(ResolveReport {
            key,
            already_resolved: true,
        });
    }
    ledger.append(LedgerRecord::Resolved {
        v: ledger::LEDGER_RECORD_VERSION,
        key: key.clone(),
        at: ledger::now(),
        note: note.map(str::to_string),
    })?;
    Ok(ResolveReport {
        key,
        already_resolved: false,
    })
}
