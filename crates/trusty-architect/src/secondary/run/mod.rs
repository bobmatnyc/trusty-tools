//! One separate run per request of a secondary user (#13886).
//!
//! Why: a secondary user's request runs in its own Claude Code process, not in
//! the Architect's session. That process may read the files its record names
//! and nothing else, and no fault may give it more (SPEC SU-19, SU-20, SU-22).
//! What: [`create`] and [`advance`] keep the record,
//! `<users>/runs/<request id>/run.json`.
//! Nothing here starts a process or sends a message.
//! Test: `tests/secondary_run_record.rs`.

mod record;

use std::path::Path;
use std::time::Duration;

pub use record::{FileRef, MAX_FILE, NewRun, Record, RunError, State, advance, create};

use super::fsio::with_dir_lock_within;
use super::pyerr::PyErr;

/// `f()` under the lock of the users directory, waited for at most `wait`, so
/// that two runs cannot lose a denial or a suspension between them.
fn locked<T>(users: &Path, wait: Duration, f: impl FnOnce() -> T) -> Result<T, PyErr> {
    with_dir_lock_within(users, wait, || Ok(f()))
}
