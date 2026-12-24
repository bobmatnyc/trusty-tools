//! #12301: the script steps' cadence across separate `--once` processes. Each
//! run here builds its own `ScriptSteps`, as `verbs/poll.rs` does per process,
//! over one temp root. A fake runner stands in for every child.
//! #13834: the `script_clocks:start:<script>` alert and an unsaved shim state.

mod cycle_support;

use std::cell::{Cell, RefCell};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use cycle_support::{Env, QuietHost, TestResult, fleet, screen};
use serde_json::{Value, json};
use trusty_architect::poller::steps::scripts::{ChildOutput, ScriptSteps, Subprocess};
use trusty_architect::poller::{Config, NoMessages, Runner, WakeAll, load_state};
use trusty_architect::{Clock, FakeClock, Permit, ScriptedTmux, Tmux, TmuxError};

const T0: f64 = 1_763_294_400.0;
/// What a cycle with only the 60 s scripts due starts.
const EACH_MINUTE: [&str; 3] = [
    "task_ingest.py --sweep",
    "task_progress.py",
    "il_dashboard_sync.py",
];
/// What a cycle with every script due starts.
const ALL: [&str; 5] = [
    "task_ingest.py --sweep",
    "task_progress.py",
    "il_dashboard_sync.py --pm-sweep",
    "track_gh.py",
    "runtime-selftest",
];

/// Records every child; each exits 0. The spawn of the script named `fail` is refused; with `block`, a directory
/// then takes the place of that file, which moves to `<stem>.kept`. Once
/// `healed`, the script starts (and still blocks). `mute` refuses each
/// bounded run.
#[derive(Default)]
struct Fake {
    spawned: RefCell<Vec<String>>,
    fail: Option<&'static str>,
    block: Option<PathBuf>,
    healed: Cell<bool>,
    mute: bool,
}

/// Puts a directory in the place of `file`, which moves to `<stem>.kept`.
fn block(file: &Path) -> io::Result<()> {
    fs::rename(file, file.with_extension("kept"))?;
    fs::create_dir(file)
}

/// Undoes [`block`].
fn unblock(file: &Path) -> io::Result<()> {
    fs::remove_dir(file)?;
    fs::rename(file.with_extension("kept"), file)
}

/// `<script>.py <args>` of one argv; `runtime-selftest` for the Rust self-test.
fn script_of(argv: &[String]) -> String {
    if argv.iter().any(|a| a == "runtime-selftest") {
        return "runtime-selftest".to_owned();
    }
    let tail: Vec<&str> = argv
        .iter()
        .map(String::as_str)
        .skip_while(|a| !a.ends_with(".py"))
        .collect();
    let tail = tail.join(" ");
    tail.rsplit('/').next().unwrap_or_default().to_owned()
}

impl Subprocess for Fake {
    fn spawn_detached(&self, argv: &[String], _: Option<&Path>) -> io::Result<u32> {
        let script = script_of(argv);
        let refused = self.fail.is_some_and(|f| script.starts_with(f));
        self.spawned.borrow_mut().push(script);
        if !refused {
            return Ok(1);
        }
        if let Some(file) = &self.block {
            block(file)?;
        }
        if self.healed.get() {
            return Ok(1);
        }
        Err(io::Error::other("spawn refused"))
    }
    fn output(&self, _: &[String], _: Duration) -> io::Result<ChildOutput> {
        if self.mute {
            return Err(io::Error::other("run refused"));
        }
        Ok(ChildOutput {
            code: Some(0),
            ..ChildOutput::default()
        })
    }
}

/// One `poll --once` process at `T0 + at`: its detached starts and whether the
/// ledger step ran (0 or 1).
fn once(env: &Env, at: f64) -> TestResult<(Vec<String>, usize)> {
    run(env, &env.config, at, false)
}

fn run(env: &Env, cfg: &Config, at: f64, dry_run: bool) -> TestResult<(Vec<String>, usize)> {
    run_with(env, cfg, &Fake::default(), at, dry_run)
}

fn run_with(
    env: &Env,
    cfg: &Config,
    fake: &Fake,
    at: f64,
    dry_run: bool,
) -> TestResult<(Vec<String>, usize)> {
    let tmux = fleet(&[("tm-a", "%2", "claude")], &screen(10));
    let clock = FakeClock::new(T0 + at);
    let steps = ScriptSteps::new(fake, cfg);
    let runner = Runner {
        steps: Some(&steps),
        config: cfg,
        dry_run,
        ..env.runner(&tmux, &clock, &QuietHost)
    };
    runner.run_single("60")?;
    let ran = ledger_ran_at(env, T0 + at)?;
    Ok((fake.spawned.borrow().clone(), usize::from(ran)))
}

/// #12301 wire-3f: the live factory step stamps `factory-check.json` with the
/// cycle's time each time the ledger step runs.
fn ledger_ran_at(env: &Env, now: f64) -> TestResult<bool> {
    let path = env.config.inbox.join("factory-check.json");
    if !path.exists() {
        return Ok(false);
    }
    let stamp: Value = serde_json::from_slice(&fs::read(path)?)?;
    Ok(stamp["ts"] == json!(now))
}

/// An env whose Intent Ledger is corrupt, so the `reminder` step fails in
/// each ledger run.
fn env() -> TestResult<Env> {
    // #13850: the self-test starts only with a canary root; nothing runs here.
    let env = Env::new(&[(
        "ARCHITECT_SELFTEST_CANARY_ROOT",
        "/nonexistent/selftest-canary-13850",
    )])?;
    let il = env.root().join("local/il/.trusty-mpm/datg");
    fs::create_dir_all(&il)?;
    fs::write(il.join("state.json"), "{\"code\": \"ab\"}")?;
    Ok(env)
}

fn clock_file(env: &Env) -> PathBuf {
    env.config.inbox.join("script-clocks.json")
}

/// Every path under `dir` whose name mentions the clock file, temp files too.
fn clock_files(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            out.extend(clock_files(&path)?);
        } else if path.to_string_lossy().contains("script-clocks") {
            out.push(path);
        }
    }
    Ok(out)
}

/// The saved `push` book's entry for one failing alert.
fn push_entry(env: &Env, key: &str) -> Option<Value> {
    let (state, _) = load_state(&env.state_path());
    state.other.get("push")?.get(key).cloned()
}

/// A 300 s script starts in the first process, in none of the next four, and
/// again at 300 s; a 60 s script still starts each minute when one process
/// reads the time a little early. Red on 5a232d5efa: the clocks were per
/// process, so the second one starts all five scripts.
#[test]
fn two_single_runs_share_the_script_clocks() -> TestResult {
    let env = env()?;
    assert_eq!(once(&env, 0.0)?, (ALL.map(str::to_owned).to_vec(), 1));
    for at in [59.5, 120.0, 180.2, 240.0] {
        let want = (EACH_MINUTE.map(str::to_owned).to_vec(), 1);
        assert_eq!(once(&env, at)?, want, "at {at}");
    }
    assert_eq!(once(&env, 300.0)?, (ALL.map(str::to_owned).to_vec(), 1));
    assert_eq!(clock_files(env.root())?, [clock_file(&env)]);
    Ok(())
}

/// A broken clock file runs each script once and leaves a good file behind.
#[test]
fn a_broken_clock_file_runs_each_script_once() -> TestResult {
    let broken: [&[u8]; 5] = [
        b"",
        b"{not json",
        b"[]",
        b"\xff\xfe",
        br#"{"last": {"track_gh": "noon"}}"#,
    ];
    for bytes in broken {
        let env = env()?;
        fs::write(clock_file(&env), bytes)?;
        assert_eq!(once(&env, 0.0)?.0, ALL, "{bytes:?}");
        assert!(env.log().contains("script clocks ERROR"), "{}", env.log());
        let saved: Value = serde_json::from_slice(&fs::read(clock_file(&env))?)?;
        assert_eq!(saved["last"]["track_gh"], json!(T0), "{bytes:?}");
        assert_eq!(once(&env, 60.0)?.0, EACH_MINUTE, "{bytes:?}");
        assert!(!env.alerts_raw().contains("\"script_clocks\""));
    }
    Ok(())
}

/// A clock file that cannot be written (a directory is in its place) starts
/// no timed script and no ledger step, logs it, and alerts in the failing set
/// (the `push` book holds only that set). Once writable, the scripts start
/// and the alert clears.
#[test]
fn unwritable_clocks_start_no_timed_script_and_alert() -> TestResult {
    let env = env()?;
    fs::create_dir(clock_file(&env))?;
    for at in [0.0, 60.0] {
        assert_eq!(once(&env, at)?, (Vec::new(), 0), "at {at}");
        let entry = push_entry(&env, "script_clocks:write");
        assert_eq!(entry.map(|e| e["since"].clone()), Some(json!(T0)));
    }
    let raised = env.alerts_raw().matches("\"script_clocks\"").count();
    assert_eq!(raised, 1, "{}", env.alerts_raw());
    assert!(env.log().contains("clocks not saved"), "{}", env.log());
    fs::remove_dir(clock_file(&env))?;
    assert_eq!(once(&env, 120.0)?.0, ALL);
    assert!(push_entry(&env, "script_clocks:write").is_none());
    Ok(())
}

/// Error arm: a script whose spawn fails is due again in the next process, 60 s
/// or 20 s later, and only that one; the retry then keeps its cadence. Red on
/// 3eedd33d75: the failed start stayed recorded, so it waited out its period.
#[test]
fn a_failed_start_is_due_again_in_the_next_process() -> TestResult {
    let [ingest, progress, il] = EACH_MINUTE;
    let il_sweep = "il_dashboard_sync.py --pm-sweep";
    let cases: [(&'static str, f64, &[&str]); 4] = [
        ("track_gh.py", 60.0, &[ingest, progress, il, "track_gh.py"]),
        ("track_gh.py", 20.0, &["track_gh.py"]),
        (il, 60.0, &[ingest, progress, il_sweep]),
        (il, 20.0, &[il_sweep]),
    ];
    for (fail, at, want) in cases {
        let env = env()?;
        let fake = Fake {
            fail: Some(fail),
            ..Fake::default()
        };
        assert_eq!(run_with(&env, &env.config, &fake, 0.0, false)?.0, ALL);
        assert!(env.log().contains("ERROR spawn refused"), "{}", env.log());
        assert_eq!(once(&env, at)?.0, want, "{fail} at {at}");
        assert_eq!(once(&env, at + 60.0)?.0, EACH_MINUTE, "{fail} after {at}");
        assert!(!env.alerts_raw().contains("\"script_clocks\""));
    }
    Ok(())
}

/// Error arm: the spawn fails and the clock file can no longer be written. The
/// `script_clocks:write` alert names the script; the saved starts still hold
/// in the next process, where the alert clears.
#[test]
fn an_unsaved_release_raises_the_write_alert() -> TestResult {
    let env = env()?;
    let file = clock_file(&env);
    let fake = Fake {
        fail: Some("track_gh.py"),
        block: Some(file.clone()),
        ..Fake::default()
    };
    assert_eq!(run_with(&env, &env.config, &fake, 0.0, false)?.0, ALL);
    assert!(push_entry(&env, "script_clocks:write").is_some());
    let why = "clocks not saved, so the failed start of track_gh is not tried again";
    assert!(env.log().contains(why), "{}", env.log());
    assert!(env.alerts_raw().contains(why), "{}", env.alerts_raw());

    fs::remove_dir(&file)?;
    fs::rename(file.with_extension("kept"), &file)?;
    assert_eq!(once(&env, 60.0)?.0, EACH_MINUTE);
    assert!(push_entry(&env, "script_clocks:write").is_none());
    Ok(())
}

/// A start later than now (the clock moved back) does not block its script.
#[test]
fn a_start_in_the_future_does_not_block_a_script() -> TestResult {
    let env = env()?;
    let ahead = T0 + 86_400.0;
    let file = json!({"last": {"track_gh": ahead, "runtime selftest": T0 - 60.0}});
    fs::write(clock_file(&env), file.to_string())?;
    let track =
        |at: f64| -> TestResult<bool> { Ok(once(&env, at)?.0.contains(&"track_gh.py".to_owned())) };
    assert!(track(0.0)?, "due at once");
    assert!(!track(60.0)?, "then on its cadence");
    assert!(track(300.0)?);
    Ok(())
}

/// A process that skips the ledger step keeps its open failure: its
/// `push` entry keeps the first time and the alert is not raised again.
#[test]
fn a_skipped_ledger_step_keeps_its_failure_open_across_processes() -> TestResult {
    let env = env()?;
    for (at, runs) in [(0.0, 1), (20.0, 0), (60.0, 1)] {
        assert_eq!(once(&env, at)?.1, runs, "at {at}");
        let entry = push_entry(&env, "ledger_shim:step-reminder");
        assert_eq!(entry.map(|e| e["since"].clone()), Some(json!(T0)));
    }
    let failed = |l: &&str| l.contains("\"ledger_shim\"") && l.contains("\"step-reminder\"");
    assert_eq!(env.alerts_raw().lines().filter(failed).count(), 1);
    Ok(())
}

/// A shadow run, a dry run, a shadow dry run and the loop write no clock file
/// and leave a live one as it is. In the loop a failed start keeps its clock.
#[test]
fn only_a_live_single_run_touches_the_clock_file() -> TestResult {
    let env = env()?;
    let mut shadow = env.config.clone();
    shadow.shadow = true;
    let hands_off = || -> TestResult {
        for (cfg, dry) in [(&shadow, false), (&env.config, true), (&shadow, true)] {
            assert!(run(&env, cfg, 60.0, dry)?.0.is_empty());
        }
        Ok(())
    };
    hands_off()?;
    assert!(clock_files(env.root())?.is_empty());

    let fake = Fake {
        fail: Some("track_gh.py"),
        ..Fake::default()
    };
    let tmux = fleet(&[("tm-a", "%2", "claude")], &screen(10));
    let clock = FakeClock::new(T0);
    let steps = ScriptSteps::new(&fake, &env.config);
    let runner = Runner {
        steps: Some(&steps),
        ..env.runner(&tmux, &clock, &QuietHost)
    };
    runner.run_loop("60", Some(2))?;
    assert_eq!(clock.now_unix(), T0 + 120.0);
    assert_eq!(
        *fake.spawned.borrow(),
        [&ALL[..], &EACH_MINUTE[..]].concat()
    );
    assert!(clock_files(env.root())?.is_empty(), "the loop keeps memory");

    once(&env, 0.0)?;
    let before = fs::read(clock_file(&env))?;
    hands_off()?;
    assert_eq!(fs::read(clock_file(&env))?, before);
    assert_eq!(clock_files(env.root())?, [clock_file(&env)]);
    Ok(())
}

/// Every open `script_clocks:start:` key in the saved `push` book.
fn start_keys(env: &Env) -> Vec<String> {
    let (state, _) = load_state(&env.state_path());
    let push = state.other.get("push").and_then(Value::as_object);
    push.into_iter()
        .flat_map(|p| p.keys())
        .filter(|k| k.starts_with("script_clocks:start:"))
        .cloned()
        .collect()
}

/// A fake that refuses the script named `name`.
fn refusing(name: &'static str) -> Fake {
    Fake {
        fail: Some(name),
        ..Fake::default()
    }
}

/// #13834 B, F: three failed starts in a row, each in its own process, raise
/// one alert, not before the third; it is held while the script fails and
/// clears once it starts. `il_dashboard_sync.py` with its sweep is one failure.
#[test]
fn a_third_failed_start_alerts_until_the_script_starts() -> TestResult {
    for (script, name) in [
        ("track_gh.py", "track_gh"),
        ("task_progress.py", "task progress"),
        ("il_dashboard_sync.py", "il dashboard sync"),
    ] {
        let env = env()?;
        let key = vec![format!("script_clocks:start:{name}")];
        let fake = refusing(script);
        for at in [0.0, 60.0, 120.0, 180.0, 240.0] {
            run_with(&env, &env.config, &fake, at, false)?;
            let want = if at < 120.0 { vec![] } else { key.clone() };
            assert_eq!(start_keys(&env), want, "{script} at {at}");
        }
        let since = push_entry(&env, &key[0]).map(|e| e["since"].clone());
        assert_eq!(since, Some(json!(T0 + 120.0)), "{script}");
        let raised = env.alerts_raw().matches("\"script_clocks\"").count();
        assert_eq!(raised, 1, "{}", env.alerts_raw());
        once(&env, 300.0)?;
        assert!(start_keys(&env).is_empty(), "{script} started");
        // The count starts again at zero.
        run_with(&env, &env.config, &fake, 600.0, false)?;
        run_with(&env, &env.config, &fake, 660.0, false)?;
        assert!(start_keys(&env).is_empty(), "{script} failed twice");
    }
    Ok(())
}

/// #13834 C: a failed start followed by a good one never alerts, however often
/// the pair repeats, and the retry comes in the next process.
#[test]
fn a_failed_start_that_recovers_never_alerts() -> TestResult {
    let env = env()?;
    let fake = refusing("task_progress.py");
    for n in 0..4 {
        let at = f64::from(n) * 120.0;
        run_with(&env, &env.config, &fake, at, false)?;
        let retry = once(&env, at + 20.0)?.0;
        assert_eq!(retry, ["task_progress.py"], "round {n}");
    }
    assert!(!env.alerts_raw().contains("\"script_clocks\""));
    Ok(())
}

/// #13834 D: the loop counts in memory. It tries a script again on its own
/// cadence, so a 60 s script alerts on the third cycle and a 300 s one on the
/// eleventh, its third attempt.
#[test]
fn the_loop_alerts_on_the_third_failed_start() -> TestResult {
    for (script, name, third) in [
        ("task_progress.py", "task progress", 3),
        ("track_gh.py", "track_gh", 11),
    ] {
        let env = env()?;
        let fake = refusing(script);
        let tmux = fleet(&[("tm-a", "%2", "claude")], &screen(10));
        let clock = FakeClock::new(T0);
        let steps = ScriptSteps::new(&fake, &env.config);
        let runner = Runner {
            steps: Some(&steps),
            ..env.runner(&tmux, &clock, &QuietHost)
        };
        runner.run_loop("60", Some(third - 1))?;
        assert!(start_keys(&env).is_empty(), "{script} too early");
        runner.run_loop("60", Some(2))?;
        let key = format!("script_clocks:start:{name}");
        assert_eq!(start_keys(&env), [key], "{script}");
        fake.healed.set(true);
        runner.run_loop("60", Some(5))?;
        assert!(start_keys(&env).is_empty(), "{script} started");
        assert!(clock_files(env.root())?.is_empty());
    }
    Ok(())
}

/// #13834 E: a clock file written before the count existed loads, keeps its
/// clocks, and the count starts from it.
#[test]
fn an_old_clock_file_loads_and_counts_from_zero() -> TestResult {
    let env = env()?;
    let old = json!({"last": {"track_gh": T0 - 60.0, "il pm sweep": T0 - 60.0},
        "shim_failing": []});
    fs::write(clock_file(&env), old.to_string())?;
    let fake = refusing("task_progress.py");
    let first = run_with(&env, &env.config, &fake, 0.0, false)?.0;
    assert!(!first.contains(&"track_gh.py".to_owned()), "{first:?}");
    assert!(!env.log().contains("script clocks ERROR"), "{}", env.log());
    run_with(&env, &env.config, &fake, 60.0, false)?;
    assert!(start_keys(&env).is_empty());
    run_with(&env, &env.config, &fake, 120.0, false)?;
    assert_eq!(start_keys(&env), ["script_clocks:start:task progress"]);
    Ok(())
}

/// #13834 G: the bounded scripts (`board_feed.py`, `share_sync.py`,
/// `questions_rc.py`) stay log lines, however often they fail.
#[test]
fn a_bounded_script_that_never_runs_stays_a_log_line() -> TestResult {
    let env = env()?;
    let fake = Fake {
        mute: true,
        ..Fake::default()
    };
    for at in [0.0, 60.0, 120.0, 180.0] {
        run_with(&env, &env.config, &fake, at, false)?;
    }
    for name in ["board feed", "share sync", "questions rc"] {
        let line = format!("{name} ERROR run refused");
        assert_eq!(env.log().matches(&line).count(), 4, "{}", env.log());
    }
    assert!(!env.alerts_raw().contains("\"script_clocks\""));
    Ok(())
}

/// #13834: a script switched off while its alert is open clears the alert.
#[test]
fn a_script_switched_off_clears_its_start_alert() -> TestResult {
    let env = env()?;
    let fake = refusing("task_progress.py");
    for at in [0.0, 60.0, 120.0] {
        run_with(&env, &env.config, &fake, at, false)?;
    }
    assert_eq!(start_keys(&env).len(), 1);
    let mut off = env.config.clone();
    off.scripts_off.push("TASK_PROGRESS".to_owned());
    run_with(&env, &off, &fake, 130.0, false)?;
    assert!(start_keys(&env).is_empty());
    Ok(())
}

/// #13834 H, error arms: an unsaved third failure is not counted, and an
/// unsaved recovery does not clear the alert; `script_clocks:write` is raised
/// each time, beside the start alert when that is open.
#[test]
fn an_unsaved_count_is_not_taken_as_saved() -> TestResult {
    let env = env()?;
    let file = clock_file(&env);
    let key = "script_clocks:start:task progress";
    let plain = refusing("task_progress.py");
    let blocking = Fake {
        block: Some(file.clone()),
        ..refusing("task_progress.py")
    };
    for at in [0.0, 60.0] {
        run_with(&env, &env.config, &plain, at, false)?;
    }
    run_with(&env, &env.config, &blocking, 120.0, false)?;
    assert!(push_entry(&env, "script_clocks:write").is_some());
    assert!(start_keys(&env).is_empty(), "the third was not saved");

    unblock(&file)?;
    run_with(&env, &env.config, &plain, 180.0, false)?;
    assert!(push_entry(&env, "script_clocks:write").is_none());
    assert_eq!(start_keys(&env), [key]);

    blocking.healed.set(true);
    run_with(&env, &env.config, &blocking, 240.0, false)?;
    assert!(push_entry(&env, "script_clocks:write").is_some());
    assert_eq!(start_keys(&env), [key], "the recovery was not saved");

    unblock(&file)?;
    once(&env, 300.0)?;
    assert!(push_entry(&env, "script_clocks:write").is_none());
    assert!(start_keys(&env).is_empty());
    Ok(())
}

/// A fleet tmux that blocks the clock file once the ledger step's start is
/// saved there, so the save of that step's failures is the one that fails.
struct BlockInLedger {
    tmux: ScriptedTmux,
    file: PathBuf,
}

impl Tmux for BlockInLedger {
    fn run(&self, args: &[&str]) -> Result<String, TmuxError> {
        let claimed = fs::read_to_string(&self.file).is_ok_and(|t| t.contains("ledger shim"));
        if claimed {
            block(&self.file).expect("block the clock file");
        }
        self.tmux.run(args)
    }
    fn execute(&self, args: &[&str], permit: Permit) -> Result<String, TmuxError> {
        self.tmux.execute(args, permit)
    }
}

/// #13834 A: an unsaved ledger failure set is a `poll.log` line even when the
/// cycle then fails (the event log is a directory) and raises no alert.
#[test]
fn an_unsaved_shim_state_is_logged_without_the_alert() -> TestResult {
    let env = env()?;
    fs::remove_file(env.config.events())?;
    fs::create_dir(env.config.events())?;
    let tmux = BlockInLedger {
        tmux: fleet(&[("tm-a", "%2", "claude")], &screen(10)),
        file: clock_file(&env),
    };
    let clock = FakeClock::new(T0);
    let fake = Fake::default();
    let steps = ScriptSteps::new(&fake, &env.config);
    let runner = Runner {
        tmux: &tmux,
        clock: &clock,
        probe: &QuietHost,
        triage: &WakeAll,
        config: &env.config,
        usage_probe: &env.probe,
        notifier: &env.notifier,
        relauncher: None,
        steps: Some(&steps),
        pusher: None,
        dry_run: false,
        messages: &NoMessages,
    };
    assert!(runner.run_single("60").is_err(), "the cycle fails");
    assert!(clock_file(&env).is_dir(), "the save was blocked");
    assert!(!env.alerts_raw().contains("\"script_clocks\""));
    let line = "ledger shim ERROR its failures were not saved";
    assert!(env.log().contains(line), "{}", env.log());
    Ok(())
}
