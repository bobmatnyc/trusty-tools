//! #13847: a timed script that starts and then fails raises an alert, its exit
//! status and stderr outlive the cycle, and an old selftest state is reported.
//! The `real_` tests start real children over a temp root; the others write
//! the status files a wrapper would leave. Each `once` is one `poll --once`.

mod cycle_support;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use cycle_support::{Env, QuietHost, TestResult, config_at, fleet, screen};
use serde_json::{Value, json};
use trusty_architect::FakeClock;
use trusty_architect::poller::steps::scripts::{
    ChildOutput, ScriptSteps, Subprocess, SystemSubprocess,
};
use trusty_architect::poller::{Config, Runner, load_state};

const T0: f64 = 1_763_294_400.0;
/// #13850: the self-test starts only with a canary root; the fakes run nothing.
const CANARY: (&str, &str) = (
    "ARCHITECT_SELFTEST_CANARY_ROOT",
    "/nonexistent/selftest-canary-13850",
);
/// How long a test waits for a real child; far over what one takes.
const PATIENCE: Duration = Duration::from_secs(120);
const EVERY: [&str; 5] = [
    "task_ingest",
    "task_progress",
    "il_dashboard_sync",
    "track_gh",
    "runtime_selftest",
];

/// One test at a time polls or starts a child. A child between its fork and
/// its exec holds a copy of every open `poll.lock`, so a fork in one test could
/// keep another test's lock taken after that test dropped it.
fn turn() -> MutexGuard<'static, ()> {
    static TURN: Mutex<()> = Mutex::new(());
    TURN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One `poll --once` process at `T0 + at`.
fn once(env: &Env, cfg: &Config, runner: &dyn Subprocess, at: f64) -> TestResult {
    let _turn = turn();
    let tmux = fleet(&[("tm-a", "%2", "claude")], &screen(10));
    let clock = FakeClock::new(T0 + at);
    let steps = ScriptSteps::new(runner, cfg);
    let run = Runner {
        steps: Some(&steps),
        config: cfg,
        ..env.runner(&tmux, &clock, &QuietHost)
    };
    run.run_single("60")?;
    Ok(())
}

/// Every open `script_clocks:` key in the saved `push` book.
fn open_keys(env: &Env) -> Vec<String> {
    let (state, _) = load_state(&env.state_path());
    let push = state.other.get("push").and_then(Value::as_object);
    push.into_iter()
        .flat_map(|p| p.keys())
        .filter_map(|k| k.strip_prefix("script_clocks:"))
        .map(str::to_owned)
        .collect()
}

/// How many alerts with this fingerprint were ever raised.
fn raised(env: &Env, fingerprint: &str) -> usize {
    let key = format!("\"fingerprint\": \"{fingerprint}\"");
    env.alerts_raw().matches(&key).count()
}

fn run_file(env: &Env, name: &str) -> PathBuf {
    env.config.inbox.join("script-runs").join(name)
}

fn clock_file(env: &Env) -> PathBuf {
    env.config.inbox.join("script-clocks.json")
}

fn write_selftest(env: &Env, ts: f64) -> io::Result<()> {
    let state = json!({"ts": ts, "failures": [], "lines": []});
    fs::write(&env.config.selftest_state, state.to_string())
}

/// Starts nothing: each start leaves the exit code in `codes` (0 when absent)
/// as its wrapper would, and nothing when it is `None`. The selftest also
/// writes its state when `selftest` is set.
#[derive(Default)]
struct Fake<'a> {
    env: Option<&'a Env>,
    codes: RefCell<BTreeMap<&'static str, Option<i32>>>,
    selftest: bool,
    runs: RefCell<u32>,
    /// The first bounded run puts a directory in the place of this file, which
    /// moves to `<stem>.kept`: after the cycle read it, before it saves it.
    block: RefCell<Option<PathBuf>>,
}

impl<'a> Fake<'a> {
    fn new(env: &'a Env, codes: &[(&'static str, Option<i32>)]) -> Self {
        Self {
            env: Some(env),
            codes: RefCell::new(codes.iter().copied().collect()),
            selftest: true,
            ..Self::default()
        }
    }
    fn set(&self, script: &'static str, code: Option<i32>) {
        self.codes.borrow_mut().insert(script, code);
    }
}

impl Subprocess for Fake<'_> {
    fn spawn_detached(&self, argv: &[String], _: Option<&Path>) -> io::Result<u32> {
        let Some(env) = self.env else { return Ok(1) };
        let script = argv.iter().find(|a| a.ends_with(".py"));
        let mut stem = script
            .and_then(|s| Path::new(s).file_stem())
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        // #13850: the Rust self-test keeps the Python script's run files.
        if argv.iter().any(|a| a == "runtime-selftest") {
            stem = "runtime_selftest".to_owned();
        }
        *self.runs.borrow_mut() += 1;
        let id = *self.runs.borrow();
        if stem == "runtime_selftest" && self.selftest {
            write_selftest(env, f64::from(id))?;
        }
        let codes = self.codes.borrow();
        if let Some(code) = codes.get(stem.as_str()).copied().unwrap_or(Some(0)) {
            let file = run_file(env, &format!("{stem}.status"));
            fs::create_dir_all(env.config.inbox.join("script-runs"))?;
            fs::write(file, format!("{id} {code}\n"))?;
        }
        Ok(1)
    }
    fn output(&self, _: &[String], _: Duration) -> io::Result<ChildOutput> {
        if let Some(file) = self.block.borrow_mut().take() {
            fs::rename(&file, file.with_extension("kept"))?;
            fs::create_dir(&file)?;
        }
        Ok(ChildOutput::default())
    }
}

/// Waits until `done`, and says whether it was.
fn wait(mut done: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while !done() {
        if start.elapsed() > PATIENCE {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    true
}

/// Waits for the result of the run of `stem` started at `T0 + at`.
fn ended(env: &Env, stem: &str, at: f64) -> TestResult<String> {
    let file = run_file(env, &format!("{stem}.status"));
    let id = format!("{} ", T0 + at);
    let read = || fs::read_to_string(&file).unwrap_or_default();
    if !wait(|| read().starts_with(&id)) {
        return Err(format!("{stem} left no exit status for its run at {at}").into());
    }
    Ok(read()[id.len()..].trim_end().to_owned())
}

/// A temp root where each timed script but `task_progress` is `off`.
fn only_progress() -> TestResult<Env> {
    let env = Env::new(&[
        ("TASK_SWEEP", "off"),
        ("IL_DASH_SYNC", "off"),
        ("TRACK_GH", "off"),
        ("RUNTIME_SELFTEST", "off"),
    ])?;
    fs::create_dir_all(env.root().join("scripts"))?;
    Ok(env)
}

fn script(env: &Env) -> PathBuf {
    env.root().join("scripts/task_progress.py")
}

/// Criteria 1, 2, 3 and 5 over real children: `task_progress.py` is missing.
/// One alert on the cycle after the third failed run, none later; a good run
/// clears it; the next failure raises one more. The interpreter's own message
/// is in the stderr file and in no alert.
#[test]
fn a_missing_script_alerts_once_and_a_good_run_clears_it() -> TestResult {
    let env = only_progress()?;
    let poll = |at: f64| -> TestResult<String> {
        once(&env, &env.config, &SystemSubprocess, at)?;
        ended(&env, "task_progress", at)
    };
    let key = vec!["exit:task progress".to_owned()];
    for at in [0.0, 60.0, 120.0] {
        assert_eq!(poll(at)?, "2", "python cannot open the file");
        assert!(open_keys(&env).is_empty(), "too early at {at}");
    }
    for at in [180.0, 240.0, 300.0] {
        poll(at)?;
        assert_eq!(open_keys(&env), key, "at {at}");
    }
    assert_eq!(raised(&env, &key[0]), 1, "{}", env.alerts_raw());
    let detail = "its stderr is script-runs/task_progress.stderr in the inbox";
    assert!(env.alerts_raw().contains(detail), "{}", env.alerts_raw());
    let file = run_file(&env, "task_progress.stderr");
    let kept = || fs::read_to_string(&file).unwrap_or_default();
    let why = "No such file or directory";
    assert!(wait(|| kept().contains(why)), "{}", kept());
    assert!(!env.alerts_raw().contains(why));

    fs::write(script(&env), "")?;
    assert_eq!(poll(360.0)?, "0");
    assert_eq!(open_keys(&env), key, "its result is read by the next cycle");
    poll(420.0)?;
    assert!(open_keys(&env).is_empty(), "a good run clears it");

    fs::remove_file(script(&env))?;
    for at in [480.0, 540.0, 600.0] {
        poll(at)?;
        assert!(open_keys(&env).is_empty(), "the count restarts, at {at}");
    }
    poll(660.0)?;
    assert_eq!(open_keys(&env), key);
    assert_eq!(raised(&env, &key[0]), 2, "{}", env.alerts_raw());
    Ok(())
}

/// Criterion 3: the last 64 KiB are kept, for the owner only, and no stderr
/// text reaches an alert or `poll.log`. The script keeps the poller's umask.
#[test]
fn real_stderr_is_bounded_private_and_never_quoted() -> TestResult {
    let env = only_progress()?;
    let made = env.root().join("made-by-the-script");
    fs::write(
        script(&env),
        format!(
            "import sys\nopen({:?}, 'w').close()\n\
             sys.stderr.write('SECRET ' * 200000 + 'the end')\nsys.exit(3)\n",
            made.to_string_lossy()
        ),
    )?;
    let file = run_file(&env, "task_progress.stderr");
    let read = || fs::read_to_string(&file).unwrap_or_default();
    for at in [0.0, 60.0, 120.0, 180.0] {
        once(&env, &env.config, &SystemSubprocess, at)?;
        assert_eq!(ended(&env, "task_progress", at)?, "3");
        // The status comes first; a later run must not overtake this file.
        let run = format!("run {}\n", T0 + at);
        assert!(wait(|| read().starts_with(&run)), "the stderr of {at}");
    }
    assert_eq!(open_keys(&env), ["exit:task progress"]);
    let kept = read();
    assert!(kept.ends_with("SECRET the end\nexit 3\n"));
    assert!((65_000..66_000).contains(&kept.len()), "{}", kept.len());
    let mode = |p: &Path| Ok::<_, io::Error>(fs::metadata(p)?.permissions().mode() & 0o777);
    assert_eq!(mode(&file)?, 0o600);
    assert_eq!(mode(&env.config.inbox.join("script-runs"))?, 0o700);
    assert_eq!(mode(&made)?, mode(&env.config.events())?, "umask");
    assert!(!env.alerts_raw().contains("SECRET"));
    assert!(!env.log().contains("SECRET"), "{}", env.log());
    let mut names: Vec<String> = fs::read_dir(env.config.inbox.join("script-runs"))?
        .map(|e| Ok(e?.file_name().to_string_lossy().into_owned()))
        .collect::<io::Result<_>>()?;
    names.sort();
    assert_eq!(names, ["task_progress.status", "task_progress.stderr"]);
    Ok(())
}

/// The poller process of [`real_script_outlives_its_poller_and_still_reports`]:
/// it polls once over the root it is given and ends. Without one it does nothing.
#[test]
fn poller_process() -> TestResult {
    let Some(root) = std::env::var_os("SCRIPT_EXITS_13847_ROOT") else {
        return Ok(());
    };
    let vars = [
        ("TASK_SWEEP", "off"),
        ("IL_DASH_SYNC", "off"),
        ("TRACK_GH", "off"),
        ("RUNTIME_SELFTEST", "off"),
    ];
    let cfg = config_at(Path::new(&root), &vars)?;
    let env = Env::new(&[CANARY])?;
    once(&env, &cfg, &SystemSubprocess, 0.0)
}

/// A script still running when its cycle ends holds nothing up, outlives the
/// poller process, and the next process reads how it ended.
#[test]
fn real_script_outlives_its_poller_and_still_reports() -> TestResult {
    let env = only_progress()?;
    let go = env.root().join("go");
    fs::write(
        script(&env),
        format!(
            "import os, sys, time\nfor _ in range(60000):\n  \
             if os.path.exists({:?}): break\n  time.sleep(0.01)\nsys.exit(4)\n",
            go.to_string_lossy()
        ),
    )?;
    // The process ends although the script waits for `go`: the cycle did not wait.
    let mut poller = Command::new(std::env::current_exe()?);
    poller
        .args(["--exact", "poller_process"])
        .env("SCRIPT_EXITS_13847_ROOT", env.root())
        .stdout(Stdio::null());
    let started = turn();
    let mut poller = poller.spawn()?;
    drop(started);
    let status = poller.wait()?;
    assert!(status.success());
    assert!(!run_file(&env, "task_progress.status").exists());
    fs::write(&go, "")?;
    assert_eq!(ended(&env, "task_progress", 0.0)?, "4");
    once(&env, &env.config, &SystemSubprocess, 60.0)?;
    let line = "task progress ERROR exit 4";
    assert!(env.log().contains(line), "{}", env.log());
    ended(&env, "task_progress", 60.0)?;
    Ok(())
}

/// A detached child is reaped while the process that started it lives on.
#[test]
fn real_detached_child_leaves_no_zombie() -> TestResult {
    let started = turn();
    let pid = SystemSubprocess.spawn_detached(&["/usr/bin/true".to_owned()], None)?;
    drop(started);
    let pid = i32::try_from(pid)?;
    // SAFETY: signal 0 only asks whether the pid exists; a zombie does.
    let gone = || unsafe { libc::kill(pid, 0) } != 0;
    assert!(wait(gone), "pid {pid} is still there");
    Ok(())
}

/// #13834 keeps its meaning over the wrapper: an interpreter that cannot be
/// run is a failed start, tried again in the next process, not a failed run.
#[test]
fn real_missing_interpreter_is_still_a_failed_start() -> TestResult {
    let env = only_progress()?;
    for python in ["no-such-python-13847", "/nonexistent/python3"] {
        let mut cfg = env.config.clone();
        cfg.python = python.to_owned();
        for at in [0.0, 20.0, 40.0] {
            once(&env, &cfg, &SystemSubprocess, at)?;
        }
        assert_eq!(open_keys(&env), ["start:task progress"], "{python}");
        fs::remove_file(clock_file(&env))?;
        fs::remove_file(env.state_path())?;
    }
    Ok(())
}

/// Criteria 1 and 2 for each timed script, whatever its cadence: two failures
/// and a good run never alert; the third failure in a row does.
#[test]
fn each_script_alerts_on_its_third_failed_run_in_a_row() -> TestResult {
    for (stem, name, every) in [
        ("task_ingest", "task sweep", 60.0),
        ("task_progress", "task progress", 60.0),
        ("il_dashboard_sync", "il dashboard sync", 60.0),
        ("track_gh", "track_gh", 300.0),
        ("runtime_selftest", "runtime selftest", 300.0),
    ] {
        let env = Env::new(&[CANARY])?;
        let fake = Fake::new(&env, &[]);
        for (n, code) in [2, 2, 0, 137, 2, 2].into_iter().enumerate() {
            fake.set(stem, Some(code));
            once(&env, &env.config, &fake, n as f64 * every)?;
            assert!(open_keys(&env).is_empty(), "{stem} run {n}");
        }
        once(&env, &env.config, &fake, 5.0 * every + 60.0)?;
        assert_eq!(open_keys(&env), [format!("exit:{name}")]);
        let detail = format!("{name} exited non-zero three times in a row, last with 2");
        assert!(env.alerts_raw().contains(&detail), "{}", env.alerts_raw());
    }
    Ok(())
}

/// The loop counts in memory and needs no clock file.
#[test]
fn the_loop_alerts_on_the_third_failed_run() -> TestResult {
    let _turn = turn();
    let env = Env::new(&[CANARY])?;
    let fake = Fake::new(&env, &[("task_progress", Some(2))]);
    let tmux = fleet(&[("tm-a", "%2", "claude")], &screen(10));
    let clock = FakeClock::new(T0);
    let steps = ScriptSteps::new(&fake, &env.config);
    let runner = Runner {
        steps: Some(&steps),
        ..env.runner(&tmux, &clock, &QuietHost)
    };
    runner.run_loop("60", Some(3))?;
    assert!(open_keys(&env).is_empty());
    runner.run_loop("60", Some(1))?;
    assert_eq!(open_keys(&env), ["exit:task progress"]);
    fake.set("task_progress", Some(0));
    runner.run_loop("60", Some(2))?;
    assert!(open_keys(&env).is_empty());
    assert!(!clock_file(&env).exists());
    Ok(())
}

/// Fail-open check: a status that cannot be read or parsed is a log line and
/// keeps an open alert; it is never taken as a good run.
#[test]
fn an_unreadable_status_is_never_a_good_run() -> TestResult {
    let env = Env::new(&[CANARY])?;
    let fake = Fake::new(&env, &[("task_progress", Some(2))]);
    for at in [0.0, 60.0, 120.0, 180.0] {
        once(&env, &env.config, &fake, at)?;
    }
    assert_eq!(open_keys(&env), ["exit:task progress"]);
    fake.set("task_progress", None);
    let file = run_file(&env, "task_progress.status");
    let line = "task progress ERROR exit status unreadable";
    let bad: [&[u8]; 5] = [b"", b"0", b" 0", b"run zero", b"\xff\xfe 0"];
    for (n, bytes) in bad.into_iter().enumerate() {
        fs::write(&file, bytes)?;
        once(&env, &env.config, &fake, 240.0 + n as f64 * 60.0)?;
        assert_eq!(env.log().matches(line).count(), n + 1, "{}", env.log());
        assert_eq!(open_keys(&env), ["exit:task progress"], "{bytes:?}");
    }
    fs::remove_file(&file)?;
    fs::create_dir(&file)?;
    once(&env, &env.config, &fake, 540.0)?;
    assert_eq!(env.log().matches(line).count(), bad.len() + 1);
    assert_eq!(open_keys(&env), ["exit:task progress"]);
    Ok(())
}

/// A script that hangs, or whose wrapper cannot write, leaves no status: ten
/// starts without one raise one alert, and the next result clears it. An old
/// status is counted once, so it neither clears the alert nor adds to it.
#[test]
fn ten_starts_without_a_result_alert_until_one_comes() -> TestResult {
    let env = Env::new(&[CANARY])?;
    let fake = Fake::new(&env, &[]);
    once(&env, &env.config, &fake, 0.0)?;
    fake.set("task_progress", None);
    // The first of these cycles still reads the good run at 0.
    for n in 1..10 {
        once(&env, &env.config, &fake, f64::from(n) * 60.0)?;
        assert!(open_keys(&env).is_empty(), "start {n}");
    }
    for at in [600.0, 660.0, 720.0] {
        once(&env, &env.config, &fake, at)?;
        assert_eq!(open_keys(&env), ["silent:task progress"], "at {at}");
    }
    assert_eq!(raised(&env, "silent:task progress"), 1);
    fake.set("task_progress", Some(0));
    once(&env, &env.config, &fake, 780.0)?;
    once(&env, &env.config, &fake, 840.0)?;
    assert!(open_keys(&env).is_empty());
    Ok(())
}

/// The run directory cannot be made (a file is in its place): a log line each
/// cycle that starts a script, and the silent alert, never a healthy read.
#[test]
fn a_run_directory_that_cannot_be_made_is_reported() -> TestResult {
    let env = Env::new(&[CANARY])?;
    fs::write(env.config.inbox.join("script-runs"), "")?;
    let fake = Fake::new(&env, &EVERY.map(|s| (s, None)));
    for n in 0..10 {
        once(&env, &env.config, &fake, f64::from(n) * 60.0)?;
    }
    let lines = env.log().matches("script runs ERROR").count();
    assert_eq!(lines, 10, "{}", env.log());
    assert!(open_keys(&env).contains(&"silent:task sweep".to_owned()));
    Ok(())
}

/// Criterion 4: the selftest's exit 1 is its report of failed checks, not a
/// failed run. A state that four starts (0, 300, 600 and 900 s after the last
/// good one) leave as it was is reported, once, until a fresh one comes. So is
/// a missing or malformed state.
#[test]
fn an_old_selftest_state_is_reported_until_a_fresh_one_comes() -> TestResult {
    let old = json!({"ts": T0 - 90_000.0, "failures": [], "lines": []}).to_string();
    let unstamped = json!({"failures": []}).to_string();
    for state in [Some(old.as_str()), None, Some("{"), Some(&unstamped)] {
        let env = Env::new(&[CANARY])?;
        let mut fake = Fake::new(&env, &[("runtime_selftest", Some(1))]);
        fake.selftest = false;
        if let Some(text) = state {
            fs::write(&env.config.selftest_state, text)?;
        }
        for at in [0.0, 300.0, 600.0] {
            once(&env, &env.config, &fake, at)?;
            assert!(open_keys(&env).is_empty(), "{state:?} at {at}");
        }
        for at in [900.0, 1200.0, 1500.0] {
            once(&env, &env.config, &fake, at)?;
            assert_eq!(open_keys(&env), ["stale:runtime selftest"], "{state:?}");
        }
        assert_eq!(raised(&env, "stale:runtime selftest"), 1);
        write_selftest(&env, T0 + 1500.0)?;
        once(&env, &env.config, &fake, 1560.0)?;
        assert!(open_keys(&env).is_empty(), "{state:?}");
    }
    Ok(())
}

/// A selftest that cannot run is one alert, not also an old state; an age that
/// comes from a poller that did not run (the machine slept) is none.
#[test]
fn a_selftest_failure_is_one_alert_and_a_pause_is_none() -> TestResult {
    let env = Env::new(&[CANARY])?;
    let mut fake = Fake::new(&env, &[("runtime_selftest", Some(2))]);
    fake.selftest = false;
    for n in 0..8 {
        once(&env, &env.config, &fake, f64::from(n) * 300.0)?;
    }
    assert_eq!(open_keys(&env), ["exit:runtime selftest"]);

    let env = Env::new(&[CANARY])?;
    let fake = Fake::new(&env, &[("runtime_selftest", Some(1))]);
    for at in [0.0, 300.0, 600.0, 40_000.0, 40_060.0] {
        once(&env, &env.config, &fake, at)?;
        assert!(open_keys(&env).is_empty(), "at {at}");
    }
    assert!(!env.log().contains("runtime selftest ERROR"));
    Ok(())
}

/// A script switched off clears its alerts; switched on, its old result does
/// not count again.
#[test]
fn a_script_switched_off_clears_its_exit_alert() -> TestResult {
    let env = Env::new(&[CANARY])?;
    let mut fake = Fake::new(&env, &[("task_progress", Some(2))]);
    fake.selftest = false;
    for n in 0..4 {
        once(&env, &env.config, &fake, f64::from(n) * 300.0)?;
    }
    let both = ["exit:task progress", "stale:runtime selftest"];
    assert_eq!(open_keys(&env), both);
    let mut off = env.config.clone();
    off.scripts_off = vec!["TASK_PROGRESS".to_owned(), "RUNTIME_SELFTEST".to_owned()];
    once(&env, &off, &fake, 1200.0)?;
    assert!(open_keys(&env).is_empty());
    for at in [1260.0, 1320.0] {
        once(&env, &env.config, &fake, at)?;
        assert!(open_keys(&env).is_empty(), "at {at}");
    }
    Ok(())
}

/// The saved counts: a book from before them loads (tests/script_clocks_12301.rs);
/// a broken one is a log line, never a stopped poller, and the count restarts.
#[test]
fn a_broken_run_count_is_logged_and_restarts() -> TestResult {
    for broken in [json!("x"), json!({"scripts": {"task progress": 3}})] {
        let env = Env::new(&[CANARY])?;
        let book = json!({"last": {}, "runs": broken});
        fs::write(clock_file(&env), book.to_string())?;
        let fake = Fake::new(&env, &[("task_progress", Some(2))]);
        once(&env, &env.config, &fake, 0.0)?;
        assert!(env.log().contains("script clocks ERROR"), "{}", env.log());
        for at in [60.0, 120.0, 180.0] {
            assert!(open_keys(&env).is_empty(), "at {at}");
            once(&env, &env.config, &fake, at)?;
        }
        assert_eq!(open_keys(&env), ["exit:task progress"]);
    }
    Ok(())
}

/// Error arm: a good result that cannot be saved does not clear the alert, and
/// `script_clocks:write` says so; once writable, the same result is counted.
#[test]
fn an_unsaved_exit_count_is_not_taken_as_saved() -> TestResult {
    let env = Env::new(&[CANARY])?;
    let fake = Fake::new(&env, &[("task_progress", Some(2))]);
    for at in [0.0, 60.0, 120.0] {
        once(&env, &env.config, &fake, at)?;
    }
    fake.set("task_progress", Some(0));
    once(&env, &env.config, &fake, 180.0)?;
    assert_eq!(open_keys(&env), ["exit:task progress"]);

    let file = clock_file(&env);
    *fake.block.borrow_mut() = Some(file.clone());
    once(&env, &env.config, &fake, 240.0)?;
    assert_eq!(open_keys(&env), ["exit:task progress", "write"]);
    let why = "the timed scripts' results are not counted";
    assert!(env.alerts_raw().contains(why), "{}", env.alerts_raw());

    fs::remove_dir(&file)?;
    fs::rename(file.with_extension("kept"), &file)?;
    once(&env, &env.config, &fake, 300.0)?;
    assert!(open_keys(&env).is_empty());
    Ok(())
}
