//! The managed dual write: one `secrets.set` into the Keychain and its
//! 1Password mirror (#14103, design §2.1–§2.5).
//!
//! Why: the owner asked for passwords in 1Password as well as the Keychain.
//! Neither store has compare-and-set and there is no two-store transaction,
//! so the only safe rule is: an existing value changes only when both old
//! copies match each other, and a missing copy is created only when the
//! existing one already equals the new value. Anything else writes nothing.
//! What: [`dual_set`] reads both priors into memory, picks a [`Row`] by
//! [`decide`], re-reads every prior the row relies on, writes the primary
//! through [`SecretStore`] (which keeps the agent-deny and index checks), re-reads the
//! mirror, and writes it. Every mirror call runs under one total time cap
//! (`store::deadline::within`), so a hung `op` cannot hold the reply. No
//! path deletes, rolls back or repairs a value; a partial write is
//! reported as `reconciliation_needed`.
//! Limits (design §2.3): a re-read narrows the race with an outside editor
//! and cannot close it.
//! Test: `dual_set_tests.rs` beside this file.

use std::time::{Duration, Instant};

use super::{SecretBackend, SecretStore, StoreWriter, deadline};
use crate::api::methods::{BackendResult, SetOutcome, SetResponse, StoreOutcome, reason};
use crate::api::{SecretKey, SecretValue, SecretsError, VaultName};

/// The total time all 1Password calls of one mirrored `set` may take.
///
/// What: inside the 120 s write deadline, leaving room for a Keychain
/// prompt; one `op` call alone may use all of it.
pub(crate) const MIRROR_OP_CAP: Duration = Duration::from_secs(60);

/// A design §2.3 table row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Row {
    /// 1: both absent; create both.
    CreateBoth,
    /// 2: both equal each other, not the new value; update both.
    UpdateBoth,
    /// 3: both already equal the new value; write nothing.
    Same,
    /// 4: the Keychain equals the new value, 1Password is absent.
    MirrorOnly,
    /// 5: 1Password equals the new value, the Keychain is absent.
    PrimaryOnly,
    /// 6: any other state; write nothing.
    Stop,
}

impl Row {
    fn writes_primary(self) -> bool {
        matches!(
            self,
            Self::CreateBoth | Self::UpdateBoth | Self::PrimaryOnly
        )
    }

    fn writes_mirror(self) -> bool {
        matches!(self, Self::CreateBoth | Self::UpdateBoth | Self::MirrorOnly)
    }
}

fn holds(copy: Option<&SecretValue>, value: &SecretValue) -> bool {
    copy.is_some_and(|c| c.expose() == value.expose())
}

fn same(a: Option<&SecretValue>, b: Option<&SecretValue>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => a.expose() == b.expose(),
        _ => false,
    }
}

/// The table row for Keychain prior `k`, 1Password prior `o` and new `n`.
///
/// Test: `dual_set_decide_covers_every_table_row`.
pub(crate) fn decide(k: Option<&SecretValue>, o: Option<&SecretValue>, n: &SecretValue) -> Row {
    match (k, o) {
        (None, None) => Row::CreateBoth,
        (Some(_), None) if holds(k, n) => Row::MirrorOnly,
        (None, Some(_)) if holds(o, n) => Row::PrimaryOnly,
        (Some(kv), Some(ov)) if kv.expose() == ov.expose() => {
            if kv.expose() == n.expose() {
                Row::Same
            } else {
                Row::UpdateBoth
            }
        }
        _ => Row::Stop,
    }
}

/// The fixed reason code for `error`; never its text.
///
/// Test: `dual_set_failures_report_a_code_never_a_value`.
pub(crate) fn reason_code(error: &SecretsError) -> &'static str {
    match error {
        SecretsError::BackendLocked { .. } | SecretsError::KeychainNoSession { .. } => {
            reason::LOCKED
        }
        SecretsError::DeadlineExceeded { .. } | SecretsError::Timeout { .. } => reason::TIMEOUT,
        SecretsError::CliNotInstalled { .. } => reason::NOT_INSTALLED,
        SecretsError::BackendNotEnabled { .. } | SecretsError::UnknownBackend { .. } => {
            reason::UNAVAILABLE
        }
        #[cfg(all(unix, feature = "cli-backends"))]
        SecretsError::Backend { reason: text, .. } => {
            super::onepassword::reason_code(text).unwrap_or(reason::BACKEND_FAILED)
        }
        _ => reason::BACKEND_FAILED,
    }
}

/// The two stores' rows as the call goes; both start `skipped`.
struct Outcomes {
    primary: BackendResult,
    mirror: BackendResult,
}

impl Outcomes {
    fn new(primary: &dyn SecretBackend, mirror: &dyn SecretBackend) -> Self {
        Self {
            primary: BackendResult::new(primary.id(), StoreOutcome::Skipped),
            mirror: BackendResult::new(mirror.id(), StoreOutcome::Skipped),
        }
    }

    /// The response for a call that wrote nothing to the primary.
    fn stopped(self) -> SetResponse {
        let reconciliation_needed = [&self.primary, &self.mirror]
            .iter()
            .any(|r| r.outcome == StoreOutcome::Conflict);
        SetResponse {
            outcome: SetOutcome::Stopped,
            masked: String::new(),
            backends: vec![self.primary, self.mirror],
            reconciliation_needed,
        }
    }
}

fn conflict(row: &mut BackendResult) {
    row.outcome = StoreOutcome::Conflict;
    row.reason = Some(reason::RECONCILIATION_NEEDED.to_string());
}

fn failed(row: &mut BackendResult, error: &SecretsError) {
    row.outcome = StoreOutcome::Failed;
    row.reason = Some(reason_code(error).to_string());
}

/// `saved` for a store that had no copy, else `updated`.
fn written(prior: Option<&SecretValue>) -> StoreOutcome {
    if prior.is_some() {
        StoreOutcome::Updated
    } else {
        StoreOutcome::Saved
    }
}

/// One mirrored `set` of `value` under `key` in `vault`.
///
/// Why: see the module docs; design §2.3 is the contract.
/// What, in order: refuse an empty value; for an agent writer, refuse a
/// denied key before any read; read K (primary) and O (mirror); a failed
/// read stops with that store `failed` and the other `skipped`; [`decide`];
/// row 6 stops with each store holding a copy other than `value` in
/// `conflict`. A row that writes re-reads both priors; a difference is
/// `conflict`, a failure `failed`, and nothing is written. Then rows 1, 2
/// and 5 write the primary with [`SecretStore::set_as`]; rows 3 and 4 run
/// it with no backend write (deny and index checks only); an
/// error there is returned as it is and the mirror is never touched. Rows
/// 1, 2 and 4 re-read O again and write the mirror. Every mirror call runs
/// within `cap` of the start, in total. When one store was written and the
/// other was not, `reconciliation_needed` is set.
/// Test: `dual_set_row_table_writes_exactly_what_the_design_says`,
/// `dual_set_stops_on_an_unknown_prior_and_writes_nothing`,
/// `dual_set_recheck_difference_stops_before_any_write`,
/// `dual_set_partial_write_reports_reconciliation_and_a_retry_writes_nothing`,
/// `dual_set_primary_failure_never_writes_the_mirror`,
/// `dual_set_denied_or_index_failing_key_writes_nothing_on_rows_3_and_4`.
pub(crate) fn dual_set(
    primary: &SecretStore,
    mirror: &dyn SecretBackend,
    cap: Duration,
    vault: &VaultName,
    key: &SecretKey,
    value: &SecretValue,
    writer: StoreWriter,
) -> Result<SetResponse, SecretsError> {
    if value.is_empty() {
        return Err(SecretsError::InvalidValue { reason: "is empty" });
    }
    // #14103: a denied key never has its priors read; re-checked under the lock.
    if writer == StoreWriter::Agent && !primary.agents_may_use(vault, key)? {
        return Err(SecretsError::AgentUseRefused {
            key: key.to_string(),
            vault: vault.to_string(),
        });
    }
    let until = Instant::now() + cap;
    // #14103: one total cap over every `op` call, inside the request deadline.
    let mirror_get = || deadline::within(until, || mirror.get(vault, key));
    let mut rows = Outcomes::new(primary.backend(), mirror);
    let k = match primary.backend().get(vault, key) {
        Ok(k) => k,
        Err(e) => {
            failed(&mut rows.primary, &e);
            return Ok(rows.stopped());
        }
    };
    let o = match mirror_get() {
        Ok(o) => o,
        Err(e) => {
            failed(&mut rows.mirror, &e);
            return Ok(rows.stopped());
        }
    };
    let row = decide(k.as_ref(), o.as_ref(), value);
    if row == Row::Stop {
        for (copy, result) in [(&k, &mut rows.primary), (&o, &mut rows.mirror)] {
            if copy.as_ref().is_some_and(|c| c.expose() != value.expose()) {
                conflict(result);
            }
        }
        return Ok(rows.stopped());
    }
    if row != Row::Same {
        // #14103: both re-checks come before the first write.
        match primary.backend().get(vault, key) {
            Ok(now) if same(now.as_ref(), k.as_ref()) => {}
            Ok(_) => {
                conflict(&mut rows.primary);
                return Ok(rows.stopped());
            }
            Err(e) => {
                failed(&mut rows.primary, &e);
                return Ok(rows.stopped());
            }
        }
        match mirror_get() {
            Ok(now) if same(now.as_ref(), o.as_ref()) => {}
            Ok(_) => {
                conflict(&mut rows.mirror);
                return Ok(rows.stopped());
            }
            Err(e) => {
                failed(&mut rows.mirror, &e);
                return Ok(rows.stopped());
            }
        }
    }
    let mut response = if row.writes_primary() {
        let response = primary.set_as(vault, key, value, writer, true)?;
        rows.primary.outcome = written(k.as_ref());
        response
    } else {
        // #14103: rows 3 and 4 — deny and index checks, Keychain unchanged.
        let response = primary.set_as(vault, key, value, writer, false)?;
        rows.primary.outcome = StoreOutcome::ExistsSame;
        response
    };
    if row.writes_mirror() {
        // #14103: `Err(None)` is a copy changed since the first read.
        let mirrored: Result<(), Option<SecretsError>> = match mirror_get() {
            Ok(now) if same(now.as_ref(), o.as_ref()) => {
                deadline::within(until, || mirror.set(vault, key, value)).map_err(Some)
            }
            Ok(_) => Err(None),
            Err(e) => Err(Some(e)),
        };
        match mirrored {
            Ok(()) => rows.mirror.outcome = written(o.as_ref()),
            Err(None) => conflict(&mut rows.mirror),
            Err(Some(e)) => failed(&mut rows.mirror, &e),
        }
    } else {
        rows.mirror.outcome = StoreOutcome::ExistsSame;
    }
    // #14103: §2.5 — one store moved and the other did not reach `value`.
    response.reconciliation_needed = row.writes_primary()
        && !matches!(
            rows.mirror.outcome,
            StoreOutcome::Saved | StoreOutcome::Updated | StoreOutcome::ExistsSame
        );
    response.backends = vec![rows.primary, rows.mirror];
    Ok(response)
}
