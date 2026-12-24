//! #12301: the `/usage` probe's record across separate `--once` processes. Each
//! [`once`] loads its own session from one temp root, as a new process does.
//! The launcher is a fake: nothing types into a pane.

mod cycle_support;

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use cycle_support::{BrokenHost, Env, QuietHost, TestResult, fleet, screen};
use serde_json::{Value, json};
use trusty_architect::poller::steps::usage::{ProbeLauncher, RecordingProbe, UtcTime};
use trusty_architect::poller::{Config, CycleSummary, HostProbe, RunError, Runner};
use trusty_architect::{FakeClock, ScriptedTmux};

const GM: &str = "a2@example.com";

fn t0() -> TestResult<f64> {
    Ok(UtcTime::parse_iso("2026-10-07T16:20:00Z")?.timestamp())
}

/// An env whose account has no fresh reading and owes a `wk>=80` alert.
fn env() -> TestResult<Env> {
    let env = Env::new(&[])?;
    let usage = &env.config.usage;
    fs::create_dir_all(usage.claude_json.parent().ok_or("claude.json dir")?)?;
    let account = json!({"oauthAccount": {"emailAddress": GM}});
    fs::write(&usage.claude_json, account.to_string())?;
    fs::create_dir_all(usage.ledger.parent().ok_or("ledger dir")?)?;
    let row = json!({"ts": "2026-10-07T16:12:00Z", "account": GM, "pct5h": 9,
                     "reset5h": "2026-10-07T20:50:00Z", "pctwk": 84,
                     "resetwk": "2026-10-09T07:00:00Z", "source": "manual"});
    fs::write(&usage.ledger, format!("{row}\n"))?;
    Ok(env)
}

/// Runs `go` on a runner over one idle pane, at `at` seconds after [`t0`].
fn with_runner<R>(
    env: &Env,
    cfg: &Config,
    launcher: &dyn ProbeLauncher,
    host: &dyn HostProbe,
    at: f64,
    go: impl FnOnce(&Runner<'_, ScriptedTmux, FakeClock>) -> R,
) -> TestResult<R> {
    let tmux = fleet(&[("tm-a", "%2", "claude")], &screen(10));
    let clock = FakeClock::new(t0()? + at);
    let runner = Runner {
        config: cfg,
        usage_probe: launcher,
        ..env.runner(&tmux, &clock, host)
    };
    Ok(go(&runner))
}

/// One live `poll --once` process with the env's recording launcher.
fn once(env: &Env, host: &dyn HostProbe, at: f64) -> TestResult<Result<CycleSummary, RunError>> {
    with_runner(env, &env.config, &env.probe, host, at, |r| {
        r.run_single("60")
    })
}

/// A process whose host sensor fails, which is after the usage step.
fn failing(env: &Env, at: f64) -> TestResult {
    failing_with(env, &env.probe, at)
}

fn failing_with(env: &Env, launcher: &dyn ProbeLauncher, at: f64) -> TestResult {
    let got = with_runner(env, &env.config, launcher, &BrokenHost, at, |r| {
        r.run_single("60")
    })?;
    assert!(matches!(got, Err(RunError::Cycle(_))), "at {at}: {got:?}");
    Ok(())
}

/// `poll-state.json` as JSON.
fn saved(env: &Env) -> TestResult<Value> {
    Ok(serde_json::from_slice(&fs::read(env.state_path())?)?)
}

/// Every path under `dir` named after the state file, temporary files too.
fn state_files(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.to_string_lossy().contains("poll-state") {
            out.push(path);
        } else if path.is_dir() {
            out.extend(state_files(&path)?);
        }
    }
    Ok(out)
}

/// A launcher that runs a closure instead of a probe.
struct Hook<F>(F);

impl<F: Fn() -> io::Result<()>> ProbeLauncher for Hook<F> {
    fn launch(&self, _: &str, _: &str, _: &str) -> io::Result<()> {
        (self.0)()
    }
}

/// Failing processes probe once an hour, not once each. Only `usage` is kept
/// from them: every other key stays as it was, and the next good cycle raises
/// the alerts. Red on d377b0ad16: the process at 60 s probes again.
#[test]
fn failing_single_runs_share_the_probe_debounce() -> TestResult {
    let env = env()?;
    let before = json!({"events_offset": 0, "kept": {"by": "python"}, "wake_pending": 2});
    fs::write(env.state_path(), before.to_string())?;
    for (at, launched) in [(0.0, 1), (60.0, 1), (120.0, 1), (3540.0, 1), (3600.0, 2)] {
        failing(&env, at)?;
        assert_eq!(env.probe.launched().len(), launched, "at {at}");
        let mut now = saved(&env)?;
        let usage = now.as_object_mut().and_then(|m| m.remove("usage"));
        assert_eq!(usage.map(|u| u["tries"].clone()), Some(json!(launched)));
        assert_eq!(now, before, "at {at}");
    }
    assert_eq!(env.keys()?, Vec::<String>::new());
    let summary = once(&env, &QuietHost, 3660.0)??;
    assert!(summary.new.iter().any(|a| a.kind == "usage"));
    assert_eq!(env.probe.launched().len(), 2);
    assert_eq!(state_files(env.root())?, [env.state_path()]);
    Ok(())
}

/// After an account change the three quick tries are counted across failing
/// processes. Red on d377b0ad16: every process probes.
#[test]
fn failing_single_runs_share_the_three_try_cap() -> TestResult {
    let env = env()?;
    let old = json!({"usage": {"account": "old@example.com"}});
    fs::write(env.state_path(), old.to_string())?;
    for (at, launched) in [(0.0, 1), (60.0, 2), (120.0, 3), (180.0, 3), (240.0, 3)] {
        failing(&env, at)?;
        assert_eq!(env.probe.launched().len(), launched, "at {at}");
    }
    assert_eq!(saved(&env)?["usage"]["tries"], json!(3));
    Ok(())
}

/// The record is on disk when the probe starts, so a process killed at any
/// later point leaves it. Red on d377b0ad16: there is no file yet.
#[test]
fn the_record_is_saved_before_the_probe_starts() -> TestResult {
    let env = env()?;
    let seen = std::cell::RefCell::new(Vec::new());
    let path = env.state_path();
    let look = Hook(|| -> io::Result<()> {
        seen.borrow_mut().push(fs::read(&path).unwrap_or_default());
        Ok(())
    });
    failing_with(&env, &look, 0.0)?;
    let seen = seen.borrow();
    assert_eq!(seen.len(), 1);
    let state: Value = serde_json::from_slice(&seen[0])?;
    assert_eq!(state["usage"]["last_probe"], json!(t0()?));
    assert_eq!(state["usage"]["tries"], json!(1));
    Ok(())
}

/// One probe is one try when the cycle succeeds after the early save.
#[test]
fn a_good_cycle_counts_its_probe_once() -> TestResult {
    let env = env()?;
    for at in [0.0, 60.0] {
        once(&env, &QuietHost, at)??;
        assert_eq!(env.probe.launched().len(), 1, "at {at}");
        let usage = &saved(&env)?["usage"];
        assert_eq!(usage["tries"], json!(1), "at {at}");
        assert_eq!(usage["last_probe"], json!(t0()?), "at {at}");
    }
    Ok(())
}

/// Error arm: a state file that cannot be read is not saved over, so no
/// process probes; each logs why. Once it is gone, the probe runs. Red on
/// d377b0ad16: every process probes.
#[test]
fn an_unreadable_state_file_starts_no_probe() -> TestResult {
    let env = env()?;
    fs::create_dir(env.state_path())?;
    for at in [0.0, 60.0] {
        let got = once(&env, &QuietHost, at)?;
        assert!(matches!(got, Err(RunError::Incomplete(_))), "{got:?}");
    }
    assert!(env.probe.launched().is_empty());
    let why = "usage probe ERROR not started, its record was not saved";
    assert_eq!(env.log().matches(why).count(), 2, "{}", env.log());
    fs::remove_dir(env.state_path())?;
    once(&env, &QuietHost, 120.0)??;
    assert_eq!(env.probe.launched().len(), 1);
    Ok(())
}

/// Error arm: an inbox that takes no new file starts no probe. Red on
/// d377b0ad16: every process probes. Skipped for root, which may write there.
#[test]
fn an_unwritable_state_file_starts_no_probe() -> TestResult {
    let env = env()?;
    let inbox = &env.config.inbox;
    for file in [
        env.config.lock(),
        env.config.log(),
        env.config.alerts(),
        env.config.events(),
    ] {
        fs::write(file, "")?;
    }
    fs::set_permissions(inbox, fs::Permissions::from_mode(0o555))?;
    let denied = fs::write(inbox.join("root-check"), "").is_err();
    let runs = [0.0, 60.0].map(|at| once(&env, &QuietHost, at));
    fs::set_permissions(inbox, fs::Permissions::from_mode(0o755))?;
    if !denied {
        eprintln!("skipped: {} is writable at 0o555 (root)", inbox.display());
        return Ok(());
    }
    for got in runs {
        let got = got?;
        assert!(matches!(got, Err(RunError::State(_))), "{got:?}");
    }
    assert!(env.probe.launched().is_empty());
    assert!(env.log().contains("record was not saved"), "{}", env.log());
    once(&env, &QuietHost, 120.0)??;
    assert_eq!(env.probe.launched().len(), 1);
    Ok(())
}

/// Error arm: a probe that did not start is not a try, also when its cycle
/// fails; the next process tries again.
#[test]
fn a_failed_start_is_not_recorded() -> TestResult {
    let env = env()?;
    let refused = RecordingProbe::failing();
    failing_with(&env, &refused, 0.0)?;
    assert_eq!(refused.launched().len(), 1);
    assert!(env.log().contains("usage probe ERROR "), "{}", env.log());
    failing(&env, 60.0)?;
    assert_eq!(env.probe.launched().len(), 1);
    assert_eq!(saved(&env)?["usage"]["tries"], json!(1));
    Ok(())
}

/// Error arm: the start fails and its record cannot be taken back. The log
/// says so, and the probe stays counted until a cycle saves.
#[test]
fn a_failed_start_that_stays_recorded_is_logged() -> TestResult {
    let env = env()?;
    let (path, kept) = (env.state_path(), env.root().join("kept.json"));
    let block = Hook(|| -> io::Result<()> {
        fs::rename(&path, &kept)?;
        fs::create_dir(&path)?;
        Err(io::Error::other("spawn refused"))
    });
    failing_with(&env, &block, 0.0)?;
    let why = "spawn refused; the failed start stays recorded: ";
    assert!(env.log().contains(why), "{}", env.log());
    fs::remove_dir(&path)?;
    fs::rename(&kept, &path)?;
    failing(&env, 60.0)?;
    assert!(env.probe.launched().is_empty());
    Ok(())
}

/// A shadow run, a dry run, a shadow dry run and the loop save no record: a
/// failed cycle of theirs writes no state file. The loop keeps it in memory.
#[test]
fn only_a_live_single_run_saves_the_record() -> TestResult {
    let env = env()?;
    let mut shadow = env.config.clone();
    shadow.shadow = true;
    for (cfg, dry_run) in [(&shadow, false), (&env.config, true), (&shadow, true)] {
        let got = with_runner(&env, cfg, &env.probe, &BrokenHost, 0.0, |r| {
            let runner = Runner { dry_run, ..*r };
            runner.run_single("60")
        })?;
        assert!(matches!(got, Err(RunError::Cycle(_))), "{got:?}");
    }
    assert!(env.probe.launched().is_empty());
    with_runner(&env, &env.config, &env.probe, &BrokenHost, 0.0, |r| {
        r.run_loop("60", Some(3))
    })??;
    assert_eq!(env.probe.launched().len(), 1);
    assert_eq!(state_files(env.root())?, Vec::<PathBuf>::new());
    Ok(())
}
