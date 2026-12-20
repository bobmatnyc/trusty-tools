//! #13852: the poll cycle process gets `RUNTIME_SELFTEST` and `TMPDIR`.
//!
//! Why: the scheduler clears a child's environment, so `RUNTIME_SELFTEST=off`
//! never reached the poller and its temp files left the host's `TMPDIR`.
//! What: one live poll tick with the real runner over a temp root. The cycle's
//! command is `/usr/bin/env`, so the job log holds what the process saw.
//! Test: this file.
#![cfg(unix)]

mod cycle_support;
mod sched_support;

use std::fs;
use std::sync::Arc;

use cycle_support::TestResult;
use sched_support::{T0, layout, lines, reg_with, script, tick_and_wait};
use trusty_architect::FakeClock;
use trusty_architect::sched::slot::day_key;
use trusty_architect::sched::spawn::SystemRunner;
use trusty_architect::sched::state::SchedState;
use trusty_architect::sched::{Engine, engine_run::POLL_JOB};

/// The environment of a live cycle started by a scheduler that has `vars`.
fn cycle_env(vars: &[(&str, &str)]) -> TestResult<Vec<String>> {
    let dir = tempfile::tempdir()?;
    let l = layout(dir.path());
    fs::create_dir_all(l.cutover().parent().ok_or("no directory")?)?;
    fs::write(l.cutover(), r#"{"mode":"live","at":"x"}"#)?;
    let clock = FakeClock::new(T0 as f64);
    let env = vars
        .iter()
        .chain(&[("PATH", "/usr/bin:/bin"), ("SECRET_TOKEN", "nope")])
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    let mut e = Engine::new(
        l.clone(),
        &clock,
        Arc::new(SystemRunner),
        env,
        reg_with(
            &script("job1", "1h", ""),
            r#""poll":{"live_argv":["/usr/bin/env"]}"#,
        ),
        SchedState::default(),
        dir.path().join("scratch"),
    );
    assert_eq!(tick_and_wait(&mut e).0, [POLL_JOB]);
    let seen = lines(&l.job_log(POLL_JOB, &day_key(T0)));
    assert!(seen.contains(&"PATH=/usr/bin:/bin".to_owned()), "{seen:?}");
    assert!(!seen.iter().any(|v| v.starts_with("SECRET_TOKEN=")));
    Ok(seen)
}

/// `name` reaches the cycle when set and is absent when unset.
fn passes(name: &str, value: &str) -> TestResult {
    let set = cycle_env(&[(name, value)])?;
    assert!(set.contains(&format!("{name}={value}")), "{set:?}");
    let unset = cycle_env(&[])?;
    let prefix = format!("{name}=");
    assert!(!unset.iter().any(|v| v.starts_with(&prefix)), "{unset:?}");
    Ok(())
}

#[test]
fn runtime_selftest_reaches_the_cycle_process() -> TestResult {
    passes("RUNTIME_SELFTEST", "off")
}

#[test]
fn tmpdir_reaches_the_cycle_process() -> TestResult {
    passes("TMPDIR", "/private/tmp/cycle-13852")
}
