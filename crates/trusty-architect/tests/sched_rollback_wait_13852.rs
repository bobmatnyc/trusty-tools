//! #13852: a rollback outwaits every cycle the config permits, and one that
//! does not know the bound never stops a poller that runs.
//!
//! Why: the wait was a fixed 150 s. With `poll.timeout_s` 240 the rollback gave
//! up while a cycle still ran: mode `shadow`, no Python poller.
//! What: the `rollback` verb over a temp root with a fake [`Ops`]. The test
//! holds the real poll lock as the cycle does. Time is a fake clock, so no
//! test waits.
//! Test: this file.

mod cycle_support;
mod sched_support;

use std::cell::{Cell, RefCell};
use std::fs;
use std::path::Path;
use std::time::Duration;

use cycle_support::TestResult;
use sched_support::{FakeRunner, T0, layout, put_registry};
use trusty_architect::poller::PollLock;
use trusty_architect::sched::SchedError;
use trusty_architect::sched::cli::{Deps, execute};
use trusty_architect::sched::cutover::{Mode, Ops, read_mode};
use trusty_architect::sched::daemon::write_alive;
use trusty_architect::{Clock, FakeClock};

/// Counts the starts of the Python poller.
#[derive(Default)]
struct Starts(Cell<u32>);

impl Ops for Starts {
    fn stop_supervisor(&self) -> Result<String, String> {
        Err("a rollback stops nothing".to_owned())
    }
    fn start_supervisor(&self) -> Result<String, String> {
        self.0.set(self.0.get() + 1);
        Ok("started".to_owned())
    }
    fn running_relays(&self) -> Result<Vec<u32>, String> {
        Ok(Vec::new())
    }
}

/// A cycle that holds the poll lock until `ends` seconds of fake time.
struct Cycle {
    clock: FakeClock,
    lock: RefCell<Option<PollLock>>,
    ends: f64,
}

impl Cycle {
    fn start(root: &Path, ends: f64) -> TestResult<Self> {
        Ok(Self {
            clock: FakeClock::new(T0 as f64),
            lock: RefCell::new(Some(PollLock::acquire(&layout(root).poll_lock())?)),
            ends,
        })
    }
    fn slept(&self) -> Duration {
        self.clock.sleeps().iter().sum()
    }
}

impl Clock for Cycle {
    fn now_unix(&self) -> f64 {
        self.clock.now_unix()
    }
    fn sleep(&self, d: Duration) {
        self.clock.sleep(d);
        if self.slept().as_secs_f64() >= self.ends {
            self.lock.replace(None);
        }
    }
}

/// A live root whose registry has `poll.timeout_s` 240.
fn live_root(root: &Path) -> TestResult {
    let l = layout(root);
    fs::create_dir_all(root.join("inbox"))?;
    put_registry(root, r#""poll":{"timeout_s":240}"#)?;
    fs::write(l.cutover(), r#"{"mode":"live","at":"x"}"#)?;
    Ok(())
}

fn roll(root: &Path, clock: &dyn Clock, ops: &Starts) -> Result<String, SchedError> {
    let deps = Deps {
        clock,
        runner: FakeRunner::new(),
        ops: Some(ops),
        env: Vec::new(),
        home: root.to_owned(),
        cwd: root.to_owned(),
        scratch: root.join("scratch"),
        core_activity: None,
    };
    let argv = ["rollback", "--root", &root.display().to_string()].map(str::to_owned);
    execute(&argv, &deps).map(|o| o.stdout)
}

/// The cycle is killed at 240 s and is gone 2 s later: the rollback still
/// waits then, and starts the Python poller. A lock that never comes free ends
/// the wait at 240 s plus the 30 s margin.
#[test]
fn rollback_waits_out_a_cycle_of_the_configured_timeout() -> TestResult {
    for (ends, done) in [(242.0, true), (f64::MAX, false)] {
        let dir = tempfile::tempdir()?;
        live_root(dir.path())?;
        let (cycle, ops) = (Cycle::start(dir.path(), ends)?, Starts::default());
        let got = roll(dir.path(), &cycle, &ops);
        assert_eq!(got.is_ok(), done, "cycle ends at {ends}: {got:?}");
        assert_eq!(ops.0.get(), u32::from(done));
        assert_eq!(read_mode(&layout(dir.path()))?, Mode::Shadow);
        if !done {
            assert_eq!(cycle.slept(), Duration::from_secs(270));
        }
    }
    Ok(())
}

/// The config is missing, broken, or not the one the scheduler last ran with.
/// While a poller holds the lock the rollback fails after 2 s, with one alert,
/// and the mode stays live, so that poller goes on. With the lock free no
/// cycle can be cut off: the rollback goes on and names the fault.
#[test]
fn rollback_with_an_unknown_timeout_never_stops_a_running_poller() -> TestResult {
    for case in ["missing", "broken", "another"] {
        let dir = tempfile::tempdir()?;
        let (root, l) = (dir.path(), layout(dir.path()));
        live_root(root)?;
        match case {
            "missing" => fs::remove_file(l.registry())?,
            "broken" => fs::write(l.registry(), "{")?,
            _ => write_alive(&l, T0, "other-sha", 1, Mode::Live)?,
        }
        let (cycle, ops) = (Cycle::start(root, f64::MAX)?, Starts::default());
        let got = roll(root, &cycle, &ops);
        let err = got.err().ok_or("a held lock must fail")?.to_string();
        assert_eq!(read_mode(&l)?, Mode::Live, "{case}: {err}");
        assert_eq!((ops.0.get(), cycle.slept()), (0, Duration::from_secs(2)));
        let log = fs::read_to_string(l.cutover_log())?;
        for text in [&err, &log] {
            assert!(text.contains("running cycle is not known"), "{text}");
            assert!(text.contains("the mode is as before"), "{text}");
        }
        let alerts = fs::read_to_string(l.alerts())?;
        assert_eq!(alerts.lines().count(), 1, "{alerts}");
        assert!(alerts.contains("rollback refused, mode as before"));

        cycle.lock.replace(None);
        let msg = roll(root, &cycle, &ops)?;
        assert!(msg.contains("running cycle is not known"), "{msg}");
        assert_eq!(read_mode(&l)?, Mode::Shadow);
        assert_eq!(ops.0.get(), 1, "{case}");
        let log = fs::read_to_string(l.cutover_log())?;
        assert!(log.contains("no cycle runs, so it goes on"), "{log}");
    }
    Ok(())
}
