//! Runs one `run_doctor` test in a child process under a temp home, with a
//! time limit (#14697).
//!
//! Why: `run_doctor` resolves `$HOME` itself, this target bans `HOME` writes
//! (#5544), and the walk blocks its thread inside `read_dir`, where neither a
//! tokio timeout nor a thread can be stopped. Only a child process gives the
//! walk another home and can be killed.
//! What: [`in_child`] tells the child from the parent; [`run_in_temp_home`]
//! starts the child and waits for it at most `limit`.
//! Test: `a_blocked_child_is_killed_at_its_limit_14697`,
//! `doctor_checks_match_run_doctor_names`.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use trusty_mpm::core::bounded_proc::run_bounded;

/// Set in the child, to the temp home it must run under.
const CHILD_HOME: &str = "TM_14697_CHILD_HOME";

/// The environment the child inherits. Everything else is dropped, because a
/// variable such as `CLAUDE_CONFIG_DIR` can name the operator's directories.
const INHERITED: &[&str] = &["PATH", "LD_LIBRARY_PATH", "DYLD_FALLBACK_LIBRARY_PATH"];

/// Whether this process is the child; panics when its home is not the temp one.
pub(super) fn in_child() -> bool {
    let Some(home) = std::env::var_os(CHILD_HOME) else {
        return false;
    };
    assert_eq!(
        dirs::home_dir().as_deref(),
        Some(Path::new(&home)),
        "the child must run under the temp home"
    );
    true
}

/// Run `generate::doctor::<test>` alone in a child process under a temp home.
///
/// What: the child's home, temp and working directories are all in one new temp
/// directory, and the search and memory sockets name paths nothing serves.
/// `Err` when the child fails, runs no test, or outlives `limit`, when its
/// process group is killed.
/// Test: `a_blocked_child_is_killed_at_its_limit_14697`.
pub(super) fn run_in_temp_home(test: &str, limit: Duration) -> Result<(), String> {
    let dir = crate::test_support::hermetic_temp_dir();
    let (home, tmp) = (dir.path().join("home"), dir.path().join("tmp"));
    for path in [&home, &tmp] {
        std::fs::create_dir_all(path).expect("create the child's directories");
    }
    let name = format!("generate::doctor::{test}");
    let mut child = Command::new(std::env::current_exe().expect("test binary path"));
    child
        .args([name.as_str(), "--exact", "--nocapture", "--test-threads=1"])
        .env_clear()
        .envs(
            INHERITED
                .iter()
                .filter_map(|key| Some((key, std::env::var_os(key)?))),
        )
        .env(CHILD_HOME, &home)
        .env("HOME", &home)
        .env("TMPDIR", &tmp)
        .env(
            trusty_mpm::daemon::search_rpc::TRUSTY_SEARCH_SOCKET_ENV,
            dir.path().join("no-search.sock"),
        )
        .env(
            trusty_common::memory_rpc::TRUSTY_MEMORY_SOCKET_ENV,
            dir.path().join("no-memory.sock"),
        )
        .current_dir(&home);
    let out = run_bounded(child, limit)
        .map_err(|e| format!("{name}: the child {e} (limit {limit:?})"))?;
    // "1 passed", so a wrong test name cannot pass by running nothing.
    if out.status.success() && out.stdout.contains("1 passed") {
        return Ok(());
    }
    Err(format!(
        "{name}: the child failed ({}):\n{}\n{}",
        out.status, out.stdout, out.stderr
    ))
}

/// #14697: a child that never returns, as a blocked `read_dir` does, fails with
/// a message at the limit and does not hang this test binary.
#[test]
fn a_blocked_child_is_killed_at_its_limit_14697() {
    if in_child() {
        loop {
            std::thread::park();
        }
    }
    let err = run_in_temp_home(
        "home_child::a_blocked_child_is_killed_at_its_limit_14697",
        Duration::from_secs(2),
    )
    .expect_err("a child that never returns must not pass");
    assert!(err.contains("did not answer within its budget"), "{err}");
}
