//! `secrets.migrate`: the vault blob migration's socket method (#10524,
//! owner ruling 2026-11-19).
//!
//! Why: the one-prompt unlock needs every trusty Keychain item in one blob
//! item. Moving them is an explicit owner step, never a side effect of a
//! read or an unlock, because it rewrites every Keychain item at once and
//! the owner should see the backup, the counts and the names first.
//! What: refuses a caller with a Claude Code ancestor (or unknown ancestry),
//! as unlock does. Opens the Keychain backend through [`State::open`], so a
//! sandboxed server refuses. Enumerates every key the index names, then runs
//! the step in `store::blob_migrate`. A step that changed the layout ends a
//! live unlock grant (`revoked`), so no grant keeps a snapshot of the old
//! layout. One audit record per call with the step, counts and key names; a
//! failure adds its fixed reason. Never a value. #12479: the step gets
//! [`super::deadline::MIGRATE_DEADLINE`], room for a person to answer each
//! Keychain prompt, and the server does not idle-exit while one runs
//! ([`keeps_serving`]), so a body still waiting on a prompt is never
//! abandoned between a re-pin's delete and its add.
//! #12590: the step runs on its own thread, bounded (`store::migrate_bounds`)
//! and waited for at most until the deadline plus [`STEP_SLACK`]; the handler
//! writes the call's one record either way. See [`migrate`].
//! Test: `blob_unlock_tests.rs` (a child of `session_cache_tests.rs`).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::audit::{AuditMethod, MigrationAudit};
use super::errors::ErrorKind;
use super::gate::{Recording, audited};
use super::methods::{Caller, decode, to_json};
use super::router::State;
use super::unlock::{end_for_layout_change, person_only};
use crate::api::methods::{MigrateRequest, MigrateResponse, MigrateStep};
use crate::api::{BackendId, SecretKey, SecretsError, VaultName};
use crate::store::blob_migrate::{self, StepReport};
use crate::store::deadline;
use crate::store::migrate_bounds::{self, Progress};
use crate::store::timeout_note;
use crate::store::vault_blob::{BlobStore, ItemId, item_error};

/// How long past the request deadline the handler still waits for its step
/// (#12590): under [`super::deadline::BODY_GRACE`], so the handler's answer
/// and record always come before the router stops waiting.
const STEP_SLACK: Duration = Duration::from_millis(500);

/// One running migrate step, counted in [`State::migrating`] until dropped.
/// #12590: owned by the step's thread, so a step past the reply still counts.
struct InProgress(Arc<AtomicUsize>);

impl InProgress {
    fn enter(state: &State) -> Self {
        state.migrating.fetch_add(1, Ordering::SeqCst);
        Self(Arc::clone(&state.migrating))
    }
}

impl Drop for InProgress {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Why a step gave no report.
enum Failed {
    /// The step returned this error.
    Store(SecretsError),
    /// The step was still running past the deadline and [`STEP_SLACK`].
    Late,
}

/// Whether a migrate body is running, so an idle window must not end the
/// server (#12479).
///
/// Why: a body past its request's deadline keeps running on its thread; an
/// idle exit then abandons it, possibly between a re-pin's delete and add.
/// What: true while any `secrets.migrate` body holds its counter.
/// Test: `migrate_held_past_the_old_bound_still_saves_and_defers_idle_exit`.
pub(crate) fn keeps_serving(state: &State) -> bool {
    state.migrating.load(Ordering::SeqCst) > 0
}

/// Every indexed vault with its key names.
fn indexed(state: &State) -> Result<Vec<(VaultName, Vec<SecretKey>)>, SecretsError> {
    state
        .index
        .vaults()?
        .into_iter()
        .map(|vault| {
            let keys = state.index.list(&vault)?.into_iter().map(|row| row.name);
            Ok((vault, keys.collect()))
        })
        .collect()
}

/// Run `request`'s step against `store`, reporting to `progress`.
fn step_on(
    store: &BlobStore,
    legacy: &[ItemId],
    request: &MigrateRequest,
    progress: &Progress,
) -> Result<StepReport, SecretsError> {
    let dry = request.dry_run;
    match request.step {
        MigrateStep::Migrate => blob_migrate::migrate_with(store, legacy, dry, progress),
        MigrateStep::Finish => blob_migrate::finish_with(store, legacy, dry, progress),
        MigrateStep::Rollback => blob_migrate::rollback_with(store, dry, progress),
    }
}

/// Run `request`'s step against the Keychain's blob store on its own
/// thread, and wait for it at most until the deadline plus [`STEP_SLACK`].
///
/// Why: #12590 — a Keychain write is never abandoned mid-call (a late write
/// could land after a newer one), so a step stuck in one ran past the router,
/// which answered with no record.
/// What: the thread runs under this request's deadline and holds the
/// [`InProgress`] count until it ends, released before it reports. Outside
/// a request the wait has no bound, as before. A step past the wait is
/// [`Failed::Late`]; it keeps running, starts no write after the deadline
/// (`migrate_bounds::may_write`), and its result is dropped unrecorded.
/// Test: `migrate_stuck_in_a_write_answers_once_and_leaves_no_blob`.
fn run(
    state: &State,
    request: &MigrateRequest,
    progress: &Arc<Progress>,
) -> Result<StepReport, Failed> {
    let backend = state.open(&BackendId::keychain()).map_err(Failed::Store)?;
    let Some(store) = backend.blob_store() else {
        return Err(Failed::Store(SecretsError::Unsupported {
            backend: BackendId::KEYCHAIN.to_string(),
            operation: "migrate",
        }));
    };
    let legacy = match request.step {
        MigrateStep::Rollback => Vec::new(),
        _ => blob_migrate::legacy_items(&indexed(state).map_err(Failed::Store)?),
    };
    let until = deadline::remaining().map(|left| Instant::now() + left);
    // #12479: the server outlives the request while a migrate step runs.
    let running = InProgress::enter(state);
    let (tx, rx) = mpsc::sync_channel(1);
    let (request, shared) = (request.clone(), Arc::clone(progress));
    std::thread::Builder::new()
        .name("trusty-secrets-migrate".to_owned())
        .spawn(move || {
            let step = || step_on(&store, &legacy, &request, &shared);
            let report = match until {
                Some(until) => deadline::within(until, step),
                None => step(),
            };
            drop(running);
            let _ = tx.send(report);
        })
        .map_err(|e| {
            let reason = format!("cannot start the migrate thread: {e}");
            Failed::Store(item_error(&ItemId::blob(), reason))
        })?;
    let ended = || {
        Failed::Store(item_error(
            &ItemId::blob(),
            "the migrate thread ended with no result",
        ))
    };
    let report = match until {
        None => rx.recv().map_err(|_| ended())?,
        Some(until) => {
            match rx.recv_timeout(until.saturating_duration_since(Instant::now()) + STEP_SLACK) {
                Ok(report) => report,
                Err(RecvTimeoutError::Timeout) => return Err(Failed::Late),
                Err(RecvTimeoutError::Disconnected) => return Err(ended()),
            }
        }
    };
    report.map_err(Failed::Store)
}

/// The record's failure text and the reply kind for `failed` at `step`
/// (#12590); a bounded stop or a late step is also noted for the reply.
fn failure_of(failed: Failed, step: migrate_bounds::Step) -> (String, ErrorKind) {
    let err = match failed {
        Failed::Late => {
            let text = migrate_bounds::late_reason(step);
            timeout_note::note_stop(Duration::ZERO, text.clone());
            return (text, ErrorKind::DeadlineExceeded);
        }
        Failed::Store(err) => err,
    };
    match migrate_bounds::stop_reason(step, &err, migrate_bounds::gui_session()) {
        Some(text) => {
            let waited = match &err {
                SecretsError::Timeout { waited, .. } => *waited,
                _ => Duration::ZERO,
            };
            timeout_note::note_stop(waited, text.clone());
            (text, err.into())
        }
        // #10524: a fixed reason naming items; the store builds no error
        // text from a value.
        None => (err.to_string(), err.into()),
    }
}

/// `secrets.migrate`: run one migration step.
///
/// Why: see the module docs.
/// What: params are `project` (ignored), `step` and `dry_run`. The audit log
/// is opened before any Keychain call, so an unwritable log changes nothing.
/// #12590: every call leaves exactly one record, written here and nowhere
/// else: the router writes none when it stops waiting, and the step's thread
/// writes none. The step's reads and lock are bounded so it names where it
/// waited, and the handler stops waiting for a step stuck in a write by the
/// deadline plus [`STEP_SLACK`], under the router's grace, so its record and
/// answer come first; a step that ends later is dropped unrecorded. A stop
/// names its step in the record and in the reply.
/// Test: `timed_out_migrate_writes_one_record_naming_the_step`,
/// `second_migrate_while_the_write_lock_is_held_fails_with_one_record`,
/// `migrate_stuck_in_a_write_answers_once_and_leaves_no_blob`,
/// `migrate_by_agent_descendant_is_refused_and_changes_nothing`,
/// `migrate_then_unlock_reads_the_keychain_once`,
/// `migrate_records_counts_and_names_never_values`.
pub(crate) fn migrate(state: &State, caller: Caller, params: Value) -> Result<Value, ErrorKind> {
    audited(
        state,
        caller,
        AuditMethod::Migrate,
        Recording::Once,
        |gate| {
            let Value::Object(mut fields) = params else {
                return Err(ErrorKind::InvalidParams);
            };
            fields.remove(super::methods::PROJECT_FIELD);
            let request: MigrateRequest = decode(fields)?;
            person_only(state, caller, gate)?;
            gate.backend(&BackendId::keychain());
            gate.admit()?;
            let mut audit = MigrationAudit {
                step: request.step,
                dry_run: request.dry_run,
                items: 0,
                keys: Vec::new(),
                failure: None,
            };
            let progress = Arc::new(Progress::default());
            let report = match run(state, &request, &progress) {
                Ok(report) => report,
                Err(failed) => {
                    // #12590: the step it stopped at, named in the record.
                    let (failure, kind) = failure_of(failed, progress.current());
                    audit.failure = Some(failure);
                    gate.migration(audit);
                    return Err(kind);
                }
            };
            if !request.dry_run && !report.already {
                end_for_layout_change(state);
            }
            audit.items = report.items;
            audit.keys.clone_from(&report.keys);
            gate.migration(audit);
            to_json(&MigrateResponse {
                step: request.step,
                dry_run: request.dry_run,
                already: report.already,
                items: report.items,
                keys: report.keys,
                source: report.source.map(str::to_owned),
                repinned: report.repinned,
                repin_skipped: report.repin_skipped.map(str::to_owned),
            })
        },
    )
}
