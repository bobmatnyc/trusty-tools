//! `tm __run-finished <status>` — the end of every `tcode` launch line (#13833).
//!
//! Why: only the pane shell sees how `tcode` exited, and a clean finish must
//! keep the auto-resume sweep from running the task again.
//! What: [`exit`] reads `TM_MANAGED_SESSION_ID`, resolves the session store
//! under the framework root, and calls
//! [`trusty_mpm::session_manager::run_finished::record_run_finished`]. It never
//! talks to the daemon. Internal: hidden from help, not for operators.
//! Test: `cli_parses_the_hidden_run_finished_verb`,
//! `an_unset_session_id_is_an_error_and_writes_nothing` and
//! `a_zero_status_on_a_known_record_writes_completed` below; the write by
//! `run_finished_tests.rs` in the library.

use std::path::PathBuf;

use anyhow::{Context, Result};
use trusty_mpm::core::harness_root::MANAGED_SESSION_ID_ENV;
use trusty_mpm::core::paths::FrameworkPaths;
use trusty_mpm::session_manager::run_finished::{RunFinished, record_run_finished};

/// Record the run's finish and exit: 0 on success or a non-zero `status`
/// (nothing to record), 1 when the record could not be written.
///
/// Why: the pane shell ignores this exit code; a failure prints one line so the
/// pane shows why the next sweep may run the task again.
pub(crate) async fn exit(status: i32) -> ! {
    match run(status).await {
        Ok(_) => std::process::exit(0),
        Err(e) => {
            eprintln!("tm: could not record the finished run (#13833): {e:#}");
            std::process::exit(1)
        }
    }
}

/// The fallible body of [`exit`]: reads the process environment and the
/// framework root, then hands both to [`run_with`].
async fn run(status: i32) -> Result<RunFinished> {
    let id = std::env::var(MANAGED_SESSION_ID_ENV).ok();
    run_with(status, id, framework_data_dir).await
}

/// The session store directory under the framework root.
fn framework_data_dir() -> Result<PathBuf> {
    Ok(FrameworkPaths::try_default()
        .context("the tm config dir is unresolved")?
        .root
        .join("session-manager"))
}

/// [`run`] with the session id and the store directory passed in (#13833).
///
/// Why: tests exercise the verb against a temp root without writing the
/// process environment, which the `tm` bin target's tests share (#5544).
/// What: a non-zero `status` returns [`RunFinished::Failed`] before anything
/// is read. A missing `id` is an error, and nothing is written. Otherwise it
/// resolves `data_dir` and records the finish.
/// Test: `an_unset_session_id_is_an_error_and_writes_nothing`,
/// `a_zero_status_on_a_known_record_writes_completed`.
async fn run_with(
    status: i32,
    id: Option<String>,
    data_dir: impl FnOnce() -> Result<PathBuf>,
) -> Result<RunFinished> {
    if status != 0 {
        return Ok(RunFinished::Failed(status));
    }
    let id = id.with_context(|| format!("{MANAGED_SESSION_ID_ENV} is not set in this pane"))?;
    Ok(record_run_finished(&data_dir()?, &id, status).await?)
}

#[cfg(test)]
mod tests {
    use clap::{CommandFactory as _, Parser as _};

    use trusty_mpm::core::harness_root::MANAGED_SESSION_ID_ENV;
    use trusty_mpm::session_manager::run_finished::RunFinished;
    use trusty_mpm::session_manager::store::SessionStore;
    use trusty_mpm::session_manager::{ManagedSessionId, SessionRecord, StopCause};

    use super::run_with;
    use crate::cli::{Cli, Command};

    /// The `tcode` launch line's `tm __run-finished 0` parses, with the status
    /// as typed, and the verb stays out of `tm --help`.
    #[test]
    fn cli_parses_the_hidden_run_finished_verb() {
        for (typed, status) in [("0", 0), ("1", 1), ("130", 130)] {
            let cli = Cli::try_parse_from(["trusty-mpm", "__run-finished", typed]).unwrap();
            assert!(
                matches!(cli.command, Some(Command::RunFinished { status: s }) if s == status),
                "{typed}"
            );
        }
        let help = Cli::command().render_help().to_string();
        assert!(!help.contains("__run-finished"), "{help}");
    }

    /// A session store under `dir` holding one Active record; its id.
    async fn seeded(dir: &std::path::Path) -> ManagedSessionId {
        let record: SessionRecord = serde_json::from_value(serde_json::json!({
            "id": "7a1c2b9e-8f3a-4b7d-9c1e-2a3b4c5d6e71", "task": "t", "tmux_name": "tm-run",
            "cwd": "/tmp", "state": "active", "created_at": "2026-12-19T00:00:00Z",
            "runtime": "tcode"
        }))
        .expect("record loads");
        let id = record.id;
        let mut store = SessionStore::load(dir).await.expect("store");
        store.upsert(record).await.expect("seed");
        id
    }

    /// #13833: with no `TM_MANAGED_SESSION_ID` the verb fails, and neither
    /// creates the store directory nor writes a store under the temp root.
    #[tokio::test]
    async fn an_unset_session_id_is_an_error_and_writes_nothing() {
        let root = tempfile::TempDir::new().expect("tempdir");
        let data_dir = root.path().join("session-manager");
        let err = run_with(0, None, || Ok(data_dir.clone()))
            .await
            .expect_err("an unset id is an error");
        assert!(err.to_string().contains(MANAGED_SESSION_ID_ENV), "{err:#}");
        assert!(!data_dir.exists(), "nothing was written");
        let entries = std::fs::read_dir(root.path()).expect("root").count();
        assert_eq!(entries, 0, "the temp root stays empty");
    }

    /// #13833: status 0 on a record the store knows writes `Completed`; a
    /// non-zero status writes nothing, even with the id set.
    #[tokio::test]
    async fn a_zero_status_on_a_known_record_writes_completed() {
        let root = tempfile::TempDir::new().expect("tempdir");
        let data_dir = root.path().join("session-manager");
        let id = seeded(&data_dir).await;

        let failed = run_with(3, Some(id.to_string()), || Ok(data_dir.clone())).await;
        assert_eq!(failed.expect("no error"), RunFinished::Failed(3));
        let mut store = SessionStore::load(&data_dir).await.expect("store");
        assert_eq!(store.get(&id).await.expect("record").stop_cause, None);

        let done = run_with(0, Some(id.to_string()), || Ok(data_dir.clone())).await;
        assert_eq!(done.expect("recorded"), RunFinished::Recorded);
        let mut store = SessionStore::load(&data_dir).await.expect("store");
        let record = store.get(&id).await.expect("record");
        assert_eq!(record.stop_cause, Some(StopCause::Completed));
    }
}
