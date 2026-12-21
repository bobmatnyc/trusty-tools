//! #13850: the poller's self-test step starts the Rust
//! `trusty-architect-il-jobs runtime-selftest --canary-root DIR`, only with a
//! canary root configured, and its result still reaches the poller: the
//! stale-state count and the `selftest_fail` alert. Every start is a fake and
//! every program a shell stub in a temp root; nothing touches a live store.
//! Each `once` is one `poll --once`.

mod cycle_support;
mod exec_stub;

use std::cell::RefCell;
use std::fs;
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use cycle_support::{Env, QuietHost, TestResult, fleet, screen};
use serde_json::{Value, json};
use trusty_architect::FakeClock;
use trusty_architect::poller::steps::scripts::{ChildOutput, ScriptSteps, Subprocess};
use trusty_architect::poller::{Config, Runner, load_state};
use trusty_architect::runtime_selftest::{Commands, Limits, Options, run};

const CANARY: &str = "ARCHITECT_SELFTEST_CANARY_ROOT";
const T0: f64 = 1_763_294_400.0;
const NOT_STARTED: &str = "runtime selftest not started";
const NOT_CONFIGURED: &str = "selftest:not-configured";

/// One test at a time polls or starts a child (see `script_exits_13847.rs`).
fn turn() -> MutexGuard<'static, ()> {
    static TURN: Mutex<()> = Mutex::new(());
    TURN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// True for the self-test's argv, in the Rust or the Python form.
fn is_selftest(argv: &[String]) -> bool {
    argv.iter()
        .any(|a| a == "runtime-selftest" || a.ends_with("runtime_selftest.py"))
}

/// Records every start; each exits 0. A self-test start writes a fresh state
/// to `state` when it is set, as the binary does.
#[derive(Default)]
struct Fake {
    spawned: RefCell<Vec<Vec<String>>>,
    state: Option<PathBuf>,
}

impl Fake {
    fn selftests(&self) -> Vec<Vec<String>> {
        let spawned = self.spawned.borrow();
        spawned.iter().filter(|a| is_selftest(a)).cloned().collect()
    }
}

impl Subprocess for Fake {
    fn spawn_detached(&self, argv: &[String], _: Option<&Path>) -> io::Result<u32> {
        self.spawned.borrow_mut().push(argv.to_vec());
        if let Some(file) = self.state.as_ref().filter(|_| is_selftest(argv)) {
            let ts = self.spawned.borrow().len();
            fs::write(
                file,
                json!({"ts": ts, "failures": [], "lines": []}).to_string(),
            )?;
        }
        Ok(1)
    }
    fn output(&self, _: &[String], _: Duration) -> io::Result<ChildOutput> {
        Ok(ChildOutput {
            code: Some(0),
            ..ChildOutput::default()
        })
    }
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

/// A temp root whose canary root is a separate temp directory.
fn configured(vars: &[(&str, &str)]) -> TestResult<(Env, tempfile::TempDir)> {
    let canary = tempfile::tempdir()?;
    let dir = canary.path().to_string_lossy().into_owned();
    let all: Vec<(&str, &str)> = [(CANARY, dir.as_str())]
        .into_iter()
        .chain(vars.iter().copied())
        .collect();
    Ok((Env::new(&all)?, canary))
}

/// Criterion 1: the binary, the canary root and the 300 s cadence; no Python
/// self-test is started (#12032 AC2).
#[test]
fn the_selftest_step_starts_the_rust_binary_with_the_canary_root() -> TestResult {
    let (env, canary) = configured(&[])?;
    let fake = Fake::default();
    for at in [0.0, 60.0, 240.0, 300.0] {
        once(&env, &env.config, &fake, at)?;
    }
    let starts = fake.selftests();
    assert_eq!(starts.len(), 2, "at 0 and 300 only: {starts:?}");
    let root = canary.path().to_string_lossy().into_owned();
    for argv in &starts {
        let program = Path::new(&argv[0]).file_name();
        assert_eq!(
            program.map(|p| p.to_string_lossy().into_owned()).as_deref(),
            Some("trusty-architect-il-jobs"),
            "{argv:?}"
        );
        assert_eq!(argv[1..], ["runtime-selftest", "--canary-root", &root]);
    }
    let python = fake.spawned.borrow().iter().any(|argv| {
        argv.iter()
            .any(|a| a.ends_with("runtime_selftest.py") || a == "python3" && is_selftest(argv))
    });
    assert!(!python, "{:?}", fake.spawned.borrow());
    Ok(())
}

/// Criterion 2: no canary root, or one that is relative or overlaps the
/// Architect root: no start, one log line over many cycles, and the
/// `selftest:not-configured` alert open.
#[test]
fn no_canary_root_starts_nothing_and_says_why_once() -> TestResult {
    let cases: [fn(&Path) -> Option<String>; 6] = [
        |_| None,
        |_| Some(String::new()),
        |_| Some("canary".to_owned()),
        |root| Some(root.to_string_lossy().into_owned()),
        |root| root.parent().map(|p| p.to_string_lossy().into_owned()),
        |root| Some(root.join("local/canary").to_string_lossy().into_owned()),
    ];
    for (n, value) in cases.iter().enumerate() {
        let env = Env::new(&[])?;
        let value = value(env.root());
        let vars: Vec<(&str, &str)> = value.iter().map(|v| (CANARY, v.as_str())).collect();
        let cfg = cycle_support::config_at(env.root(), &vars)?;
        let fake = Fake::default();
        for at in [0.0, 300.0, 600.0, 900.0] {
            once(&env, &cfg, &fake, at)?;
        }
        assert!(fake.selftests().is_empty(), "case {n}: {value:?}");
        let log = env.log();
        assert_eq!(log.matches(NOT_STARTED).count(), 1, "case {n}: {log}");
        assert!(log.contains(CANARY), "case {n}: {log}");
        assert_eq!(open_keys(&env), [NOT_CONFIGURED], "case {n}");
    }
    Ok(())
}

/// #13850 finding 2: a deploy with no usable canary root must not turn the
/// self-test off unseen. Unset: the alert is open on every cycle and names
/// the variable. A usable root: the next cycle clears it. Switched off: no
/// alert.
#[test]
fn an_unusable_canary_root_is_an_open_alert_until_it_is_fixed() -> TestResult {
    let env = Env::new(&[])?;
    let fake = Fake::default();
    for at in [0.0, 300.0] {
        once(&env, &env.config, &fake, at)?;
        assert_eq!(open_keys(&env), [NOT_CONFIGURED], "unset, at {at}");
    }
    let raw = env.alerts_raw();
    assert!(
        raw.contains(NOT_CONFIGURED) && raw.contains(CANARY),
        "{raw}"
    );
    let canary = tempfile::tempdir()?;
    let dir = canary.path().to_string_lossy().into_owned();
    let cfg = cycle_support::config_at(env.root(), &[(CANARY, dir.as_str())])?;
    once(&env, &cfg, &fake, 600.0)?;
    assert_eq!(fake.selftests().len(), 1, "the self-test starts");
    assert!(open_keys(&env).is_empty(), "{:?}", open_keys(&env));
    let off = Env::new(&[("RUNTIME_SELFTEST", "off")])?;
    for at in [0.0, 300.0] {
        once(&off, &off.config, &fake, at)?;
    }
    assert!(open_keys(&off).is_empty(), "{:?}", open_keys(&off));
    assert!(!off.alerts_raw().contains(NOT_CONFIGURED));
    Ok(())
}

/// Criterion 3: `RUNTIME_SELFTEST=off` still stops the step, with or without a
/// canary root, and says nothing about the root.
#[test]
fn the_off_switch_still_stops_the_selftest() -> TestResult {
    let (env, _canary) = configured(&[("RUNTIME_SELFTEST", "off")])?;
    let bare = Env::new(&[("RUNTIME_SELFTEST", "off")])?;
    for env in [&env, &bare] {
        let fake = Fake::default();
        for at in [0.0, 300.0] {
            once(env, &env.config, &fake, at)?;
        }
        assert!(fake.selftests().is_empty());
        assert!(!env.log().contains(NOT_STARTED), "{}", env.log());
    }
    Ok(())
}

/// Criterion 4: a start that leaves the state file as it was is still the
/// `stale:runtime selftest` alert, and a fresh state at the poller's path
/// clears it.
#[test]
fn an_unchanged_state_is_still_stale_and_a_fresh_one_clears_it() -> TestResult {
    let (env, _canary) = configured(&[])?;
    let silent = Fake::default();
    for at in [0.0, 300.0, 600.0, 900.0] {
        once(&env, &env.config, &silent, at)?;
    }
    assert_eq!(open_keys(&env), ["stale:runtime selftest"]);
    let fresh = Fake {
        state: Some(env.config.selftest_state.clone()),
        ..Fake::default()
    };
    once(&env, &env.config, &fresh, 1200.0)?;
    once(&env, &env.config, &fresh, 1260.0)?;
    assert!(open_keys(&env).is_empty(), "{:?}", open_keys(&env));
    Ok(())
}

/// The real self-test's `--only poller` run over `env`'s root as the
/// checkout, with `ps` printing `procs`, at the real time. `--only` writes no
/// state, so this writes the state as a whole run would: `{ts, failures,
/// lines}` in `SUPERVISOR_INBOX_DIR`, which the binary inherits from the poller.
fn selftest_poller(env: &Env, procs: &str) -> TestResult<String> {
    let bin = env.root().join("bin");
    fs::create_dir_all(&bin)?;
    let ps = bin.join("ps");
    exec_stub::write_executable(&ps, format!("#!/bin/sh\nprintf '%s\\n' {procs}\n"))?;
    let inbox = env.config.inbox.to_string_lossy().into_owned();
    let get = |k: &str| (k == "SUPERVISOR_INBOX_DIR").then(|| inbox.clone());
    let none = vec!["/usr/bin/false".to_owned()];
    let args = ["--only", "poller"].map(str::to_owned);
    let out = run(
        &args,
        &Options {
            checkout: env.root(),
            env: &get,
            clock: &FakeClock::new(now()),
            commands: Commands {
                datg: none.clone(),
                dashboard_db: none.clone(),
                sync: none,
                python: "/usr/bin/false".to_owned(),
                ps: vec![ps.to_string_lossy().into_owned()],
            },
            http: SocketAddr::from(([127, 0, 0, 1], 9)),
            limits: Limits {
                child: Duration::from_secs(20),
                http: Duration::from_secs(5),
                guards: Duration::from_secs(20),
            },
            prefix: "zq-",
        },
    );
    let lines: Vec<&str> = out
        .stdout
        .lines()
        .filter(|l| l.starts_with("poller:"))
        .collect();
    let failures: Vec<&str> = if lines.is_empty() {
        vec![]
    } else {
        vec!["poller"]
    };
    let state = json!({"ts": now(), "failures": failures, "lines": lines});
    let file = Path::new(&inbox).join("selftest-state.json");
    assert_eq!(
        file, env.config.selftest_state,
        "the binary's path is the poller's"
    );
    fs::write(file, state.to_string())?;
    Ok(out.stdout)
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// `selftest_fail` alerts written so far.
fn selftest_alerts(env: &Env) -> TestResult<usize> {
    let mut n = 0;
    for line in env.alerts_raw().lines() {
        let v: Value = serde_json::from_str(line)?;
        n += usize::from(v["kind"] == "selftest_fail");
    }
    Ok(n)
}

/// One poller cycle at the real time plus `at`, with no script steps.
fn cycle(env: &Env, at: f64) -> TestResult {
    let _turn = turn();
    let tmux = fleet(&[("tm-a", "%2", "claude")], &screen(10));
    let clock = FakeClock::new(now() + at);
    env.runner(&tmux, &clock, &QuietHost).run_single("60")?;
    Ok(())
}

/// Writes the live cutover marker, a 60 s poll registry and a heartbeat from
/// a live daemon 30 s ago.
fn live_marker(env: &Env) -> TestResult {
    let meta = env.root().join("local/meta");
    fs::create_dir_all(&meta)?;
    fs::write(meta.join("cutover.json"), r#"{"mode":"live","at":"x"}"#)?;
    fs::write(
        meta.join("registry.json"),
        r#"{"version":1,"poll":{"every_s":60,"timeout_s":120},"jobs":[{"id":"sample-job","title":"t","owner":"architect","kind":"script","enabled":true,"script":{"argv":["x"]},"schedule":{"every":"1m"}}]}"#,
    )?;
    let unix = now() as u64 - 30;
    fs::write(
        meta.join("sched.alive"),
        format!(r#"{{"pid":1,"ts":"x","unix":{unix},"config_sha":"x","jobs":1,"mode":"live"}}"#),
    )?;
    Ok(())
}

/// AC4 for one marker state: a healthy poller is no alert; a stopped one is
/// one `selftest_fail` alert over two cycles. The state the real self-test
/// writes is the file the poller reads.
fn ac4(marker: Option<&str>, healthy: &str) -> TestResult {
    let env = Env::new(&[])?;
    match marker {
        Some("live") => live_marker(&env)?,
        Some(m) => {
            let meta = env.root().join("local/meta");
            fs::create_dir_all(&meta)?;
            fs::write(
                meta.join("cutover.json"),
                format!(r#"{{"mode":"{m}","at":"x"}}"#),
            )?;
        }
        None => {}
    }
    cycle(&env, 0.0)?;
    let ok = selftest_poller(&env, healthy)?;
    assert_eq!(ok, "runtime_selftest: 10 checks ok\n", "{marker:?} healthy");
    cycle(&env, 60.0)?;
    assert_eq!(
        selftest_alerts(&env)?,
        0,
        "{marker:?}: {}",
        env.alerts_raw()
    );
    let stopped = selftest_poller(&env, "'/usr/sbin/cron'")?;
    assert!(stopped.starts_with("poller: no "), "{marker:?}: {stopped}");
    cycle(&env, 120.0)?;
    cycle(&env, 180.0)?;
    assert_eq!(
        selftest_alerts(&env)?,
        1,
        "{marker:?}: {}",
        env.alerts_raw()
    );
    Ok(())
}

#[test]
fn ac4_a_live_marker_alerts_once_on_a_stopped_rust_poller() -> TestResult {
    let daemon = "'/opt/example/bin/trusty-architect-sched daemon --root /opt/example'";
    ac4(Some("live"), daemon)
}

#[test]
fn ac4_no_marker_or_shadow_alerts_once_on_a_stopped_python_poller() -> TestResult {
    let python = "'python3 scripts/fleet-poll.py --interval 60'";
    ac4(None, python)?;
    ac4(Some("shadow"), python)
}

/// Criterion 1's lookup: beside the running executable when an executable
/// file is there, else the bare name for `PATH`.
#[test]
fn il_jobs_is_found_beside_the_executable_else_on_path() -> TestResult {
    use trusty_architect::poller::steps::selftest_step::{IL_JOBS, il_jobs_program};
    let dir = tempfile::tempdir()?;
    assert_eq!(il_jobs_program(None), IL_JOBS);
    assert_eq!(il_jobs_program(Some(dir.path())), IL_JOBS, "absent");
    let bin = dir.path().join(IL_JOBS);
    fs::write(&bin, "")?;
    assert_eq!(il_jobs_program(Some(dir.path())), IL_JOBS, "not executable");
    exec_stub::write_executable(&bin, "#!/bin/sh\n")?;
    let found = il_jobs_program(Some(dir.path()));
    assert_eq!(found, bin.to_string_lossy(), "beside the executable");
    Ok(())
}

/// The real start runs the binary in the Architect root, where it finds its
/// checkout, and leaves its exit status in the run files.
#[test]
fn the_real_selftest_start_runs_in_the_architect_root() -> TestResult {
    use trusty_architect::poller::steps::scripts::SystemSubprocess;
    let (env, _canary) = configured(&[
        ("TASK_SWEEP", "off"),
        ("TASK_PROGRESS", "off"),
        ("IL_DASH_SYNC", "off"),
        ("TRACK_GH", "off"),
    ])?;
    let bin = env.root().join("bin");
    fs::create_dir_all(&bin)?;
    let stub = bin.join("trusty-architect-il-jobs");
    exec_stub::write_executable(&stub, "#!/bin/sh\npwd -P > \"$0.cwd\"\nexit 1\n")?;
    let mut steps = ScriptSteps::new(&SystemSubprocess, &env.config);
    steps.il_jobs = stub.to_string_lossy().into_owned();
    let _turn = turn();
    steps.run(T0);
    let status = env.config.inbox.join("script-runs/runtime_selftest.status");
    let cwd = bin.join("trusty-architect-il-jobs.cwd");
    for _ in 0..2000 {
        if status.is_file() && cwd.is_file() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(fs::read_to_string(&status)?, format!("{T0} 1\n"));
    let ran_in = PathBuf::from(fs::read_to_string(&cwd)?.trim_end());
    assert_eq!(ran_in, env.root().canonicalize()?);
    Ok(())
}
