//! #12301 wire-1: the ported host steps inside a whole poll cycle.
//!
//! Each step's fixture is a case its freeze golden records as alerting
//! (`tests/fixtures/{architect_name,fleet_poll_c3,gh_limit_poll,svc_probe,headroom}`),
//! and the cycle's new alerts must hold that golden alert. Every child goes
//! through a recording [`Subprocess`]; tmux is scripted; every file lives in a
//! tempdir. At d50dc346ff the cycle calls none of these steps (and has no
//! `HostSteps` seam), so each alert is absent. The #12301 fix-round tests
//! (no rig, a bad rig, no home, a rig's own accounts, rc off for another
//! supervisor) close the silent-off paths of 2425ec1745.

mod cycle_support;

use std::collections::{BTreeMap, VecDeque};
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use cycle_support::{Env, QuietHost, TestResult, listing};
use serde_json::{Value, json};
use trusty_architect::gh_limit::poll::log_dir;
use trusty_architect::il::json::Json;
use trusty_architect::poller::host_steps::{
    HostPaths, HostSteps, gh_accounts, loopback_get, passwd_home, resolve_home,
};
use trusty_architect::poller::steps::scripts::{ChildOutput, ScriptSteps, Subprocess};
use trusty_architect::poller::{
    ARCH_RAN_WAKE, CycleSummary, NoMessages, Runner, WakeAll, load_state,
};
use trusty_architect::{FakeClock, ScriptedTmux, ids36};

/// A [`Subprocess`] that records every argv and answers from per-program
/// queues; an unscripted run exits 0 with no output.
#[derive(Default)]
struct FakeSub {
    calls: Mutex<Vec<Vec<String>>>,
    spawned: Mutex<Vec<Vec<String>>>,
    answers: Mutex<BTreeMap<String, VecDeque<io::Result<ChildOutput>>>>,
}

impl FakeSub {
    /// The queue an argv answers from: the program's base name; Tailscale's
    /// CLI (`/ts`) and `open -a Tailscale` share the `ts` queue, in call order.
    fn key(argv: &[String]) -> String {
        let base = argv
            .first()
            .map(|a| a.rsplit('/').next().unwrap_or(a).to_owned())
            .unwrap_or_default();
        if base == "open" {
            "ts".to_owned()
        } else {
            base
        }
    }

    fn answer(self, key: &str, out: io::Result<ChildOutput>) -> Self {
        self.answers
            .lock()
            .unwrap()
            .entry(key.to_owned())
            .or_default()
            .push_back(out);
        self
    }

    fn ok(self, key: &str, code: i32, stdout: &str) -> Self {
        let out = ChildOutput {
            code: Some(code),
            stdout: stdout.to_owned(),
            stderr: String::new(),
        };
        self.answer(key, Ok(out))
    }

    fn calls(&self) -> Vec<Vec<String>> {
        self.calls.lock().unwrap().clone()
    }

    /// The recorded argvs of one queue.
    fn ran(&self, key: &str) -> Vec<Vec<String>> {
        self.calls()
            .into_iter()
            .filter(|a| Self::key(a) == key)
            .collect()
    }
}

impl Subprocess for FakeSub {
    fn spawn_detached(&self, argv: &[String], _log: Option<&Path>) -> io::Result<u32> {
        self.spawned.lock().unwrap().push(argv.to_vec());
        Ok(1)
    }

    fn output(&self, argv: &[String], _timeout: Duration) -> io::Result<ChildOutput> {
        self.calls.lock().unwrap().push(argv.to_vec());
        let queued = self
            .answers
            .lock()
            .unwrap()
            .get_mut(&Self::key(argv))
            .and_then(VecDeque::pop_front);
        queued.unwrap_or_else(|| {
            Ok(ChildOutput {
                code: Some(0),
                ..ChildOutput::default()
            })
        })
    }
}

fn no_env(_: &str) -> Option<String> {
    None
}

fn no_read(_: &Path) -> Result<Json, String> {
    Err("RuntimeError".to_owned())
}

fn no_sleep(_: u32) {}

/// The host steps over `sub`, with the env's root as root and home, the daemon
/// logs at `<root>/logs`, no gh accounts and Tailscale's CLI at `/ts`.
fn host<'a>(env: &Env, sub: &'a FakeSub) -> HostSteps<'a> {
    let root = env.root();
    let mut paths = HostPaths::resolve(root, root, &no_env);
    paths.gh_logdir = Ok(root.join("logs"));
    paths.gh_accounts = Ok(Vec::new());
    paths.tailscale_cli = "/ts".to_owned();
    HostSteps {
        run: sub,
        gh_reader: &no_read,
        sleep: &no_sleep,
        env: &no_env,
        paths,
    }
}

/// One cycle (`--once`) at `now` with `steps`.
fn cycle(
    env: &Env,
    tmux: &ScriptedTmux,
    now: f64,
    steps: &ScriptSteps<'_>,
) -> TestResult<CycleSummary> {
    let clock = FakeClock::new(now);
    let runner = Runner {
        tmux,
        clock: &clock,
        probe: &QuietHost,
        triage: &WakeAll,
        config: &env.config,
        usage_probe: &env.probe,
        notifier: &env.notifier,
        messages: &NoMessages,
        relauncher: None,
        steps: Some(steps),
        pusher: None,
        dry_run: false,
    };
    Ok(runner.run_single("60")?)
}

fn golden(dir: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(dir)
        .join("golden.json");
    serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
}

/// The recorded case `name` in `cases`.
fn case<'g>(cases: &'g Value, name: &str) -> &'g Value {
    cases
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == name)
        .unwrap_or_else(|| panic!("golden case {name}"))
}

/// Fails unless `want` (a golden alert) is one of the cycle's new alerts.
fn assert_new(summary: &CycleSummary, want: &Value) {
    let got: Vec<Value> = summary
        .new
        .iter()
        .map(|a| serde_json::to_value(a).unwrap())
        .collect();
    assert!(
        got.contains(want),
        "golden alert {want}\nnot among the cycle's new alerts {got:#?}"
    );
}

/// Seeds the poller's state file (the shadow copies it).
fn seed_state(env: &Env, state: &Value) -> TestResult {
    fs::write(env.config.inbox.join("poll-state.json"), state.to_string())?;
    Ok(())
}

/// A tmux holding only the Architect's pane `%5`, which shows `cap` and
/// belongs to `tm-architect`.
fn architect_tmux(cap: &str) -> ScriptedTmux {
    ScriptedTmux::new()
        .fallback("list-panes", &listing(&[("tm-architect", "%5", "claude")]))
        .fallback("list-windows", "")
        .fallback("capture-pane", cap)
        .fallback("display-message", "tm-architect\n")
}

/// A tmux with no panes.
fn empty_tmux() -> ScriptedTmux {
    ScriptedTmux::new()
        .fallback("list-panes", "")
        .fallback("list-windows", "")
}

/// The golden `architect_name` case `name`: `(now, first capture, first alert)`.
fn architect_case(name: &str) -> (f64, String, Value) {
    let g = golden("architect_name");
    let c = case(&g["cases"], name);
    let step = &c["steps"][0];
    (
        step["now"].as_f64().unwrap(),
        step["capture"].as_str().unwrap().to_owned(),
        c["expect"][0]["alerts"][0].clone(),
    )
}

/// Writes the account `fleet-poll.py`'s `usage.detect_account` reads.
fn write_account(env: &Env, acct: &str) -> TestResult {
    let path = &env.config.usage.claude_json;
    fs::create_dir_all(path.parent().ok_or("claude.json dir")?)?;
    fs::write(
        path,
        json!({"oauthAccount": {"emailAddress": acct}}).to_string(),
    )?;
    Ok(())
}

/// Writes svc_probe's checks file from a golden case.
fn write_checks(steps: &ScriptSteps<'_>, checks: &Value) -> TestResult {
    let path = &steps.host().ok_or("host steps")?.paths.svc_checks;
    fs::create_dir_all(path.parent().ok_or("checks dir")?)?;
    fs::write(path, checks.to_string())?;
    Ok(())
}

/// Appends a golden step's daemon log lines under `<root>/logs`.
fn write_gh_logs(env: &Env, logs: &Value) -> TestResult {
    let dir = env.root().join("logs");
    fs::create_dir_all(&dir)?;
    for (name, text) in logs.as_object().ok_or("logs")? {
        fs::write(dir.join(name), text.as_str().ok_or("log text")?)?;
    }
    Ok(())
}

/// Architect rc (`architect_rc_step`): `/rc failed` on the Architect's idle
/// pane runs `rc-restore.sh` once and raises the golden `rc_restored`; the
/// wake waits for the next cycle and no key is sent.
#[test]
fn live_cycle_runs_architect_rc_and_raises_rc_restored() -> TestResult {
    let env = Env::new(&[])?;
    let (now, cap, want) = architect_case("rc-failed-same-account-no-fanout");
    seed_state(&env, &json!({"architect_account": "work"}))?;
    let sub = FakeSub::default().ok(
        "rc-restore.sh",
        0,
        "tm-architect restored https://claude.ai/code/s1\n",
    );
    let steps = ScriptSteps::new(&sub, &env.config).with_host(host(&env, &sub));
    let tmux = architect_tmux(&cap);
    let summary = cycle(&env, &tmux, now, &steps)?;
    assert_new(&summary, &want);
    let script = env.root().join("scripts/rc-restore.sh");
    assert_eq!(
        sub.ran("rc-restore.sh"),
        [vec![
            script.display().to_string(),
            "tm-architect".to_owned()
        ]]
    );
    assert_eq!(summary.wake.as_deref(), Some(ARCH_RAN_WAKE));
    assert!(tmux.sends().is_empty(), "{:?}", tmux.sends());
    Ok(())
}

/// Architect name (`architect_name_step`): an unnamed Architect box runs
/// `rc-restore.sh --rename-only`; its failure is the golden `rc_failed`.
#[test]
fn live_cycle_runs_architect_name_and_raises_rc_failed() -> TestResult {
    let env = Env::new(&[])?;
    let (now, cap, want) = architect_case("two-failures-back-off-an-hour");
    let sub = FakeSub::default().ok("rc-restore.sh", 1, "tm-architect failed no url found\n");
    let steps = ScriptSteps::new(&sub, &env.config).with_host(host(&env, &sub));
    let summary = cycle(&env, &architect_tmux(&cap), now, &steps)?;
    assert_new(&summary, &want);
    let runs = sub.ran("rc-restore.sh");
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(runs[0][1..], ["--rename-only", "tm-architect"]);
    Ok(())
}

/// account_change: a different account than the one recorded raises the golden alert.
#[test]
fn live_cycle_raises_account_change() -> TestResult {
    let env = Env::new(&[])?;
    let g = golden("fleet_poll_c3");
    let c = case(&g["account_change"], "changed");
    seed_state(&env, &c["state"])?;
    write_account(&env, c["acct"].as_str().ok_or("acct")?)?;
    let sub = FakeSub::default();
    let steps = ScriptSteps::new(&sub, &env.config).with_host(host(&env, &sub));
    let summary = cycle(&env, &empty_tmux(), g["now"].as_f64().ok_or("now")?, &steps)?;
    assert_new(&summary, &c["expect"]["alerts"][0]);
    let (state, err) = load_state(&env.config.state());
    assert!(err.is_none(), "{err:?}");
    assert_eq!(
        state.other["account_seen"],
        c["expect"]["state"]["account_seen"]
    );
    Ok(())
}

/// tailscale: a stopped Tailscale is repaired (open, then up) and raises the golden alert.
#[test]
fn live_cycle_raises_tailscale() -> TestResult {
    let env = Env::new(&[])?;
    let g = golden("fleet_poll_c3");
    let c = case(&g["tailscale"], "repair-ok");
    let mut sub = FakeSub::default();
    for r in c["seq"].as_array().ok_or("seq")? {
        sub = sub.ok("ts", 0, r["out"].as_str().ok_or("out")?);
    }
    let steps = ScriptSteps::new(&sub, &env.config).with_host(host(&env, &sub));
    let summary = cycle(&env, &empty_tmux(), g["now"].as_f64().ok_or("now")?, &steps)?;
    assert_new(&summary, &c["expect"]["alerts"][0]);
    let argv: Vec<String> = sub.ran("ts").iter().map(|a| a.join(" ")).collect();
    assert_eq!(
        argv,
        [
            "/ts status --json",
            "open -a Tailscale",
            "/ts status --json",
            "/ts up",
            "/ts status --json"
        ]
    );
    Ok(())
}

/// gh_limit: a refusal line in the daemon log raises the golden block alert
/// and the live cycle writes the cooldown stamp.
#[test]
fn live_cycle_raises_gh_limit() -> TestResult {
    let env = Env::new(&[])?;
    let g = golden("gh_limit_poll");
    let c = case(&g["cases"], "first-run-reads-only-the-last-15-min");
    let step = &c["steps"][0];
    write_gh_logs(&env, &step["logs"])?;
    let sub = FakeSub::default();
    let steps = ScriptSteps::new(&sub, &env.config).with_host(host(&env, &sub));
    let now = step["now"].as_f64().ok_or("now")?;
    let summary = cycle(&env, &empty_tmux(), now, &steps)?;
    assert_new(&summary, &c["expect"][0]["alerts"][0]);
    let stamp = &steps.host().ok_or("host")?.paths.gh_stamp;
    assert!(stamp.is_file(), "live writes {}", stamp.display());
    Ok(())
}

/// svc_probe: a listed assistant with no process raises the golden `svc_error`
/// (the GET goes through `curl`, the process list through `ps`).
#[test]
fn live_cycle_raises_svc_error() -> TestResult {
    let env = Env::new(&[])?;
    let g = golden("svc_probe");
    let c = case(&g["cases"], "fallback-assistants");
    let sub = FakeSub::default().ok("curl", 0, "\n500").ok("ps", 0, "");
    let steps = ScriptSteps::new(&sub, &env.config).with_host(host(&env, &sub));
    write_checks(&steps, &c["checks"])?;
    let now = c["steps"][0]["now"].as_f64().ok_or("now")?;
    let summary = cycle(&env, &empty_tmux(), now, &steps)?;
    assert_new(&summary, &c["expect"][0]["alerts"][0]);
    assert_eq!(
        sub.ran("ps"),
        [["ps", "-axo", "command="].map(str::to_owned).to_vec()]
    );
    Ok(())
}

/// id_headroom: a store with 99 free `D` ids raises the golden `ids_low`.
#[test]
fn live_cycle_raises_ids_low() -> TestResult {
    ids_low_cycle(false)
}

/// #11826 (d): `fleet-poll.py:859` runs `id_headroom_alerts` in a dry run
/// too, so a shadow cycle raises the same golden `ids_low` (read-only).
#[test]
fn shadow_cycle_raises_ids_low() -> TestResult {
    ids_low_cycle(true)
}

/// One cycle over a store with 99 free `D` ids, live or shadow.
fn ids_low_cycle(shadow: bool) -> TestResult {
    let mut env = Env::new(&[])?;
    env.config.shadow = shadow;
    let g = golden("headroom");
    let c = case(&g["cases"], "margin-99-free");
    let sub = FakeSub::default();
    let steps = ScriptSteps::new(&sub, &env.config).with_host(host(&env, &sub));
    let items = steps.host().ok_or("host")?.paths.store_root.join("items");
    fs::create_dir_all(&items)?;
    let open = r#"{"status": "open", "created": "2026-10-01T00:00:00Z", "updated": "2026-10-01T00:00:00Z", "version": 1}"#;
    for run in c["fill"].as_array().ok_or("fill")? {
        let prefix = run[0].as_str().ok_or("prefix")?;
        for n in run[1].as_i64().ok_or("from")?..=run[2].as_i64().ok_or("to")? {
            let id = format!("{prefix}{}", ids36::enc(n).map_err(|e| format!("{e:?}"))?);
            fs::write(items.join(format!("{id}.json")), open)?;
        }
    }
    let summary = cycle(&env, &empty_tmux(), g["now"].as_f64().ok_or("now")?, &steps)?;
    assert_new(&summary, &c["poll"]["alerts"][0]);
    Ok(())
}

/// #13553: a corrupt rc book is one `rc_failed` alert naming it; the cycle
/// completes, the Tailscale alert still comes, nothing runs and the book is
/// kept as found.
#[test]
fn corrupt_rc_state_alerts_once_and_the_cycle_completes() -> TestResult {
    let env = Env::new(&[])?;
    let (now, cap, _) = architect_case("rc-failed-same-account-no-fanout");
    seed_state(&env, &json!({"architect_account": "work", "rc": "corrupt"}))?;
    let sub = FakeSub::default().ok("ts", 0, "garbage");
    let steps = ScriptSteps::new(&sub, &env.config).with_host(host(&env, &sub));
    let summary = cycle(&env, &architect_tmux(&cap), now, &steps)?;
    let named: Vec<_> = summary
        .new
        .iter()
        .filter(|a| a.kind == "rc_failed")
        .collect();
    assert_eq!(named.len(), 1, "{:#?}", summary.new);
    assert_eq!(named[0].fingerprint, "state:state:rc");
    assert!(named[0].detail.contains("\"rc\""), "{}", named[0].detail);
    assert!(
        summary
            .new
            .iter()
            .any(|a| a.kind == "tailscale" && a.fingerprint == "unreadable"),
        "{:#?}",
        summary.new
    );
    assert!(sub.ran("rc-restore.sh").is_empty());
    let (state, err) = load_state(&env.config.state());
    assert!(err.is_none(), "{err:?}");
    assert_eq!(state.other["rc"], json!("corrupt"));
    assert!(
        env.log().contains("architect rc state ERROR"),
        "{}",
        env.log()
    );
    Ok(())
}

/// #13553: a corrupt architect_name book is one `rc_failed` alert naming it;
/// the cycle completes, nothing runs and the book is kept as found.
#[test]
fn corrupt_architect_name_state_alerts_once_and_the_cycle_completes() -> TestResult {
    let env = Env::new(&[])?;
    let (now, cap, _) = architect_case("two-failures-back-off-an-hour");
    seed_state(&env, &json!({"architect_name": 7}))?;
    let sub = FakeSub::default().ok("ts", 0, "garbage");
    let steps = ScriptSteps::new(&sub, &env.config).with_host(host(&env, &sub));
    let summary = cycle(&env, &architect_tmux(&cap), now, &steps)?;
    let named: Vec<_> = summary
        .new
        .iter()
        .filter(|a| a.kind == "rc_failed")
        .collect();
    assert_eq!(named.len(), 1, "{:#?}", summary.new);
    assert_eq!(named[0].fingerprint, "state:state:architect_name");
    assert!(
        summary.new.iter().any(|a| a.kind == "tailscale"),
        "{:#?}",
        summary.new
    );
    assert!(sub.ran("rc-restore.sh").is_empty());
    let (state, err) = load_state(&env.config.state());
    assert!(err.is_none(), "{err:?}");
    assert_eq!(state.other["architect_name"], json!(7));
    Ok(())
}

/// Every new step's error is a log line: gh_limit (no log dir), svc_probe (a
/// service without `id`), id_headroom (a store root that is a file); the cycle
/// completes and Tailscale's `cli` alert still comes.
#[test]
fn host_step_errors_never_stop_the_cycle() -> TestResult {
    let env = Env::new(&[])?;
    let g = golden("fleet_poll_c3");
    let c = case(&g["tailscale"], "cli-missing");
    let sub = FakeSub::default().answer("ts", Err(io::Error::from_raw_os_error(2)));
    let mut h = host(&env, &sub);
    h.paths.gh_logdir = Err("no config dir".to_owned());
    fs::create_dir_all(h.paths.store_root.parent().ok_or("store dir")?)?;
    fs::write(&h.paths.store_root, "x")?;
    let steps = ScriptSteps::new(&sub, &env.config).with_host(h);
    write_checks(&steps, &json!({"services": [{"owner": "nobody"}]}))?;
    let summary = cycle(&env, &empty_tmux(), g["now"].as_f64().ok_or("now")?, &steps)?;
    assert_new(&summary, &c["expect"]["alerts"][0]);
    let log = env.log();
    for line in [
        "gh_limit ERROR log dir: no config dir",
        "svc_probe ERROR KeyError: 'id'",
        "id_headroom ERROR ",
    ] {
        assert!(log.contains(line), "{line:?} not in {log}");
    }
    Ok(())
}

/// A shadow cycle runs the read-only halves only: the alerts still come, but
/// no step file is written, the poll state keeps no rc, name or account
/// record, Tailscale is only asked its status, and `rc-restore.sh` never runs.
#[test]
fn shadow_cycle_writes_no_state_and_launches_no_runner() -> TestResult {
    let mut env = Env::new(&[])?;
    env.config.shadow = true;
    let (now, cap, _) = architect_case("rc-failed-same-account-no-fanout");
    seed_state(&env, &json!({"account_seen": "a@x"}))?;
    write_account(&env, "b@y")?;
    let gh = golden("gh_limit_poll");
    let gh_case = case(&gh["cases"], "first-run-reads-only-the-last-15-min");
    write_gh_logs(&env, &gh_case["steps"][0]["logs"])?;
    let svc = golden("svc_probe");
    let svc_case = case(&svc["cases"], "fallback-assistants");
    let sub = FakeSub::default()
        .ok("ts", 0, r#"{"BackendState": "Stopped"}"#)
        .ok("curl", 0, "\n500")
        .ok("ps", 0, "");
    let steps = ScriptSteps::new(&sub, &env.config).with_host(host(&env, &sub));
    write_checks(&steps, &svc_case["checks"])?;
    let tmux = architect_tmux(&cap);
    let summary = cycle(&env, &tmux, now, &steps)?;
    let kinds: Vec<&str> = summary.new.iter().map(|a| a.kind.as_str()).collect();
    for kind in ["tailscale", "svc_error"] {
        assert!(kinds.contains(&kind), "{kind} in a shadow cycle: {kinds:?}");
    }
    assert!(!kinds.contains(&"account_change"), "{kinds:?}");
    assert!(!kinds.contains(&"rc_restored"), "{kinds:?}");
    let paths = &steps.host().ok_or("host")?.paths;
    for file in [&paths.gh_stamp, &paths.gh_quota, &paths.svc_state] {
        assert!(!file.exists(), "a shadow wrote {}", file.display());
    }
    let (state, err) = load_state(&env.config.state());
    assert!(err.is_none(), "{err:?}");
    assert_eq!(state.other.get("account_seen"), Some(&json!("a@x")));
    for key in ["rc", "architect_name", "architect_account"] {
        assert!(
            !state.other.contains_key(key),
            "{key} written: {:?}",
            state.other
        );
    }
    for argv in sub.calls() {
        let ok = match FakeSub::key(&argv).as_str() {
            "ts" => argv[1..] == ["status", "--json"],
            "ps" | "curl" => true,
            _ => false,
        };
        assert!(ok, "a shadow cycle started {argv:?}");
    }
    assert!(sub.spawned.lock().unwrap().is_empty());
    assert!(tmux.sends().is_empty(), "{:?}", tmux.sends());
    assert!(
        env.log()
            .contains("tm-architect shows /rc failed: would run rc-restore.sh"),
        "{}",
        env.log()
    );
    Ok(())
}

/// The host paths are the prototype's defaults over the root, home and rig.
#[test]
fn host_paths_follow_the_prototype_defaults() -> TestResult {
    let dir = tempfile::tempdir()?;
    let (root, home) = (dir.path().join("arch"), dir.path().join("home"));
    fs::create_dir_all(root.join("local"))?;
    fs::write(
        root.join("local/rig.json"),
        r#"{"gh_config_dirs": {"acme": "~/.config/gh-acme", "acme-org": "~/.config/gh-acme", "zeta": "/abs/gh-zeta"}}"#,
    )?;
    let p = HostPaths::resolve(&root, &home, &no_env);
    let logs = log_dir(&home, &no_env).map_err(|e| e.to_string());
    assert_eq!(p.gh_logdir, logs, "gh_limit's own default");
    assert_eq!(p.gh_stamp, root.join("inbox/gh-cooldown.json"));
    assert_eq!(p.gh_quota, root.join("local/usage/gh-quota.json"));
    assert_eq!(
        p.gh_accounts,
        Ok(vec![
            ("acme".to_owned(), home.join(".config/gh-acme")),
            ("zeta".to_owned(), "/abs/gh-zeta".into()),
        ])
    );
    assert_eq!(p.svc_checks, root.join("local/error-factory/checks.json"));
    assert_eq!(
        p.svc_state,
        root.join("local/error-factory/svc-probe-state.json")
    );
    assert_eq!(p.store_root, root.join("local/owner-queue"));
    assert_eq!(p.schema_dir, root.join("schemas/dashboard"));
    assert_eq!(p.tailscale_off, root.join("local/tailscale-repair.off"));
    assert_eq!(p.rc_script, root.join("scripts/rc-restore.sh"));
    Ok(())
}

/// A remote URL is refused unread; curl's status line gives the status, an
/// error status drops the body, and no answer is status 0.
#[test]
fn loopback_get_refuses_a_remote_host_and_reads_the_status() {
    let sub = FakeSub::default()
        .ok("curl", 0, "{\"a\": 1}\n200")
        .ok("curl", 0, "not found\n404")
        .ok("curl", 7, "\n000");
    assert_eq!(
        loopback_get(&sub, "http://example.com/x"),
        (0, "refused: not a loopback URL".to_owned())
    );
    assert!(sub.calls().is_empty());
    let url = "http://127.0.0.1:9/api";
    assert_eq!(loopback_get(&sub, url), (200, "{\"a\": 1}".to_owned()));
    assert_eq!(loopback_get(&sub, url), (404, String::new()));
    assert_eq!(
        loopback_get(&sub, "http://localhost:9/"),
        (0, "URLError".to_owned())
    );
    let argv = &sub.calls()[0];
    assert!(argv.contains(&"--noproxy".to_owned()), "{argv:?}");
    assert_eq!(argv.last().map(String::as_str), Some(url));
}

/// The cycle's new `gh_limit` alerts with fingerprint `fp`.
fn gh_alerts(summary: &CycleSummary, fp: &str) -> usize {
    summary
        .new
        .iter()
        .filter(|a| a.kind == "gh_limit" && a.fingerprint == fp)
        .count()
}

/// The `poll.log` line of a cycle whose rig lists no gh accounts.
const NO_ACCOUNTS_LINE: &str =
    "gh_limit accounts NONE: the rig lists no gh_config_dirs; no REST quota metered";

/// True when the stamp at `path` holds no metered account under `rest`.
fn stamp_meters_nothing(path: &Path) -> TestResult<bool> {
    let doc: Value = serde_json::from_str(&fs::read_to_string(path)?)?;
    Ok(doc
        .get("rest")
        .is_none_or(|r| r.as_object().is_some_and(serde_json::Map::is_empty)))
}

/// #12301: with no rig.json the REST meter has no account: no REST read, no
/// quota write, no account in the stamp's `rest`; the refusal scan and the
/// stamp still run; each cycle logs one line and puts one `no-accounts`
/// alert in the failing set (the dedup shows the owner the first). A shadow
/// cycle raises it too and writes nothing. At a63641a9c8 the cycle meters a
/// built-in account list: the second cycle's stamp holds those names under
/// `rest`, and there is no `no-accounts` alert or log line.
#[test]
fn no_rig_meters_nothing_and_alerts_once_per_cycle() -> TestResult {
    let g = golden("gh_limit_poll");
    let c = case(&g["cases"], "first-run-reads-only-the-last-15-min").clone();
    let step = &c["steps"][0];
    let now = step["now"].as_f64().ok_or("now")?;
    for shadow in [false, true] {
        let mut env = Env::new(&[])?;
        env.config.shadow = shadow;
        write_gh_logs(&env, &step["logs"])?;
        let read = Mutex::new(Vec::new());
        let reader = |cfg: &Path| {
            read.lock().unwrap().push(cfg.to_path_buf());
            Json::parse(r#"{"core": {"limit": 5000, "remaining": 100, "reset": 1800003600}}"#)
        };
        let sub = FakeSub::default();
        let mut h = host(&env, &sub);
        h.paths.gh_accounts = HostPaths::resolve(env.root(), env.root(), &no_env).gh_accounts;
        assert_eq!(h.paths.gh_accounts, Ok(Vec::new()));
        h.gh_reader = &reader;
        let (stamp, quota) = (h.paths.gh_stamp.clone(), h.paths.gh_quota.clone());
        let steps = ScriptSteps::new(&sub, &env.config).with_host(h);
        let first = cycle(&env, &empty_tmux(), now, &steps)?;
        assert_new(&first, &c["expect"][0]["alerts"][0]);
        assert_eq!(gh_alerts(&first, "no-accounts"), 1, "{:#?}", first.new);
        assert_eq!(gh_alerts(&first, "rig"), 0, "{:#?}", first.new);
        assert_eq!(env.log().matches(NO_ACCOUNTS_LINE).count(), 1);
        // Past the refusal's cooldown, so the REST half of the poll runs.
        let second = cycle(&env, &empty_tmux(), now + 600.0, &steps)?;
        assert_eq!(gh_alerts(&second, "no-accounts"), 0, "deduped");
        assert_eq!(env.log().matches(NO_ACCOUNTS_LINE).count(), 2);
        let reads = read.lock().unwrap().clone();
        assert!(reads.is_empty(), "REST read: {reads:?}");
        assert!(!quota.exists(), "quota written: {}", quota.display());
        if shadow {
            assert!(!stamp.exists(), "a shadow wrote {}", stamp.display());
        } else {
            assert!(
                stamp_meters_nothing(&stamp)?,
                "{}",
                fs::read_to_string(&stamp)?
            );
        }
    }
    Ok(())
}

/// #12301: a rig's accounts (made-up names) are metered in the rig's key
/// order, and the fingerprints and quota keys carry those names; no
/// `gh_limit accounts` line is logged. At a63641a9c8 every cycle logs that
/// these accounts differ from the built-in list.
#[test]
fn rig_accounts_are_metered_in_rig_order() -> TestResult {
    let env = Env::new(&[])?;
    let home = env.root().join("home");
    let names = ["acct-a", "acct-b", "acct-c"];
    let dirs: BTreeMap<String, String> = names
        .iter()
        .map(|n| ((*n).to_owned(), format!("~/gh/{n}")))
        .collect();
    for n in names {
        fs::create_dir_all(home.join("gh").join(n))?;
    }
    fs::create_dir_all(env.root().join("local"))?;
    fs::write(
        env.root().join("local/rig.json"),
        json!({ "gh_config_dirs": dirs }).to_string(),
    )?;
    fs::create_dir_all(env.root().join("logs"))?;
    let read = Mutex::new(Vec::new());
    let reader = |cfg: &Path| {
        read.lock().unwrap().push(cfg.to_path_buf());
        Json::parse(r#"{"core": {"limit": 5000, "remaining": 100, "reset": 1800003600}}"#)
    };
    let sub = FakeSub::default();
    let mut h = host(&env, &sub);
    h.paths.gh_accounts = HostPaths::resolve(env.root(), &home, &no_env).gh_accounts;
    h.gh_reader = &reader;
    let steps = ScriptSteps::new(&sub, &env.config).with_host(h);
    let summary = cycle(&env, &empty_tmux(), 1_800_000_000.0, &steps)?;
    let want: Vec<PathBuf> = names.iter().map(|n| home.join("gh").join(n)).collect();
    assert_eq!(*read.lock().unwrap(), want);
    let mut fps: Vec<&str> = summary
        .new
        .iter()
        .filter(|a| a.kind == "gh_limit")
        .map(|a| a.fingerprint.as_str())
        .collect();
    fps.sort_unstable();
    assert_eq!(
        fps,
        [
            "quota-acct-a-core-10-1800003600",
            "quota-acct-b-core-10-1800003600",
            "quota-acct-c-core-10-1800003600"
        ]
    );
    let quota = &steps.host().ok_or("host")?.paths.gh_quota;
    let doc: Value = serde_json::from_str(&fs::read_to_string(quota)?)?;
    let keys: Vec<&String> = doc["accounts"]
        .as_object()
        .ok_or("accounts")?
        .keys()
        .collect();
    assert_eq!(keys, names);
    assert!(!env.log().contains("gh_limit accounts"), "{}", env.log());
    Ok(())
}

/// A cycle over an Architect root whose rig.json is not JSON; `shadow` as given.
fn bad_rig_cycle(shadow: bool) -> TestResult<(Env, CycleSummary, Value, PathBuf)> {
    let mut env = Env::new(&[])?;
    env.config.shadow = shadow;
    fs::create_dir_all(env.root().join("local"))?;
    fs::write(env.root().join("local/rig.json"), "{not json")?;
    let g = golden("gh_limit_poll");
    let c = case(&g["cases"], "first-run-reads-only-the-last-15-min").clone();
    let step = &c["steps"][0];
    write_gh_logs(&env, &step["logs"])?;
    let now = step["now"].as_f64().ok_or("now")?;
    // The steps borrow `env`; they end before it moves out.
    let (summary, stamp) = {
        let sub = FakeSub::default();
        let mut h = host(&env, &sub);
        h.paths.gh_accounts = HostPaths::resolve(env.root(), env.root(), &no_env).gh_accounts;
        assert!(h.paths.gh_accounts.is_err(), "{:?}", h.paths.gh_accounts);
        let stamp = h.paths.gh_stamp.clone();
        let steps = ScriptSteps::new(&sub, &env.config).with_host(h);
        (cycle(&env, &empty_tmux(), now, &steps)?, stamp)
    };
    Ok((env, summary, c["expect"][0]["alerts"][0].clone(), stamp))
}

/// #12301 H2: a rig that does not load still runs gh_limit's refusal scan
/// and stamp, logs the rig error and raises one `rig` alert (no
/// `no-accounts` alert); the next cycle logs again and raises none (alert
/// dedup), and with no account it meters nothing: no quota file, no account
/// in the stamp's `rest`. A shadow cycle raises it and writes no stamp. At
/// 2425ec1745 gh_limit returns before the poll: no refusal alert, no stamp;
/// at a63641a9c8 the second cycle meters a built-in list, whose names land
/// under the stamp's `rest`.
#[test]
fn bad_rig_still_scans_refusals_and_alerts_once() -> TestResult {
    let (env, summary, refusal, stamp) = bad_rig_cycle(false)?;
    assert_new(&summary, &refusal);
    assert!(stamp.is_file(), "the stamp logic ran: {}", stamp.display());
    assert_eq!(gh_alerts(&summary, "rig"), 1, "{:#?}", summary.new);
    assert_eq!(gh_alerts(&summary, "no-accounts"), 0, "{:#?}", summary.new);
    assert!(env.log().contains("gh_limit rig ERROR "), "{}", env.log());
    let sub = FakeSub::default();
    let mut h = host(&env, &sub);
    h.paths.gh_accounts = Err("still broken".to_owned());
    let quota = h.paths.gh_quota.clone();
    let steps = ScriptSteps::new(&sub, &env.config).with_host(h);
    let again = cycle(&env, &empty_tmux(), 1_900_000_000.0, &steps)?;
    assert_eq!(gh_alerts(&again, "rig"), 0, "{:#?}", again.new);
    assert_eq!(env.log().matches("gh_limit rig ERROR ").count(), 2);
    assert!(!quota.exists(), "quota written: {}", quota.display());
    assert!(
        stamp_meters_nothing(&stamp)?,
        "{}",
        fs::read_to_string(&stamp)?
    );
    let (_shadow, summary, _, stamp) = bad_rig_cycle(true)?;
    assert_eq!(gh_alerts(&summary, "rig"), 1, "{:#?}", summary.new);
    assert!(!stamp.exists(), "a shadow wrote {}", stamp.display());
    Ok(())
}

/// #12301: a gh log dir that does not resolve (a broken install.toml) is one
/// `gh_limit ERROR log dir:` line per cycle and one `logdir` alert in the
/// failing set, deduped on the next cycle; the REST meter still reads the
/// rig's account (made-up name) and, live, writes the quota file and the
/// stamp; a shadow cycle writes neither. The live cycle completes:
/// Tailscale's `cli` alert still comes. At 270bd2bbc5 gh_limit returns before the poll:
/// no `logdir` alert, no REST read, no quota file and no stamp.
#[test]
fn unresolved_log_dir_alerts_once_and_still_meters() -> TestResult {
    let g = golden("fleet_poll_c3");
    let c = case(&g["tailscale"], "cli-missing");
    let now = g["now"].as_f64().ok_or("now")?;
    let line = "gh_limit ERROR log dir: made-up config dir failure";
    for shadow in [false, true] {
        let mut env = Env::new(&[])?;
        env.config.shadow = shadow;
        let read = Mutex::new(Vec::new());
        let reader = |cfg: &Path| {
            read.lock().unwrap().push(cfg.to_path_buf());
            Json::parse(r#"{"core": {"limit": 5000, "remaining": 100, "reset": 1800003600}}"#)
        };
        let sub = FakeSub::default().answer("ts", Err(io::Error::from_raw_os_error(2)));
        let mut h = host(&env, &sub);
        h.paths.gh_logdir = Err("made-up config dir failure".to_owned());
        let cfg = env.root().join("gh/acct-x");
        fs::create_dir_all(&cfg)?;
        h.paths.gh_accounts = Ok(vec![("acct-x".to_owned(), cfg.clone())]);
        h.gh_reader = &reader;
        let (stamp, quota) = (h.paths.gh_stamp.clone(), h.paths.gh_quota.clone());
        let steps = ScriptSteps::new(&sub, &env.config).with_host(h);
        let first = cycle(&env, &empty_tmux(), now, &steps)?;
        assert_eq!(gh_alerts(&first, "logdir"), 1, "{:#?}", first.new);
        assert_eq!(gh_alerts(&first, "no-accounts"), 0, "{:#?}", first.new);
        if !shadow {
            assert_new(&first, &c["expect"]["alerts"][0]);
        }
        assert_eq!(env.log().matches(line).count(), 1, "{}", env.log());
        let second = cycle(&env, &empty_tmux(), now + 600.0, &steps)?;
        assert_eq!(gh_alerts(&second, "logdir"), 0, "deduped");
        assert_eq!(env.log().matches(line).count(), 2, "{}", env.log());
        assert_eq!(*read.lock().unwrap(), [cfg.clone(), cfg]);
        if shadow {
            assert!(!quota.exists(), "a shadow wrote {}", quota.display());
            assert!(!stamp.exists(), "a shadow wrote {}", stamp.display());
        } else {
            assert!(quota.is_file(), "no quota file {}", quota.display());
            let doc: Value = serde_json::from_str(&fs::read_to_string(&stamp)?)?;
            assert!(doc["rest"].get("acct-x").is_some(), "{doc}");
        }
    }
    Ok(())
}

/// #12301 H3: an unset or empty HOME falls back to the passwd entry; no home
/// at all is `None`. At 2425ec1745 neither function exists.
#[test]
fn resolve_home_falls_back_to_the_passwd_entry() {
    let pw = || Some(PathBuf::from("/pw/home"));
    let set = resolve_home(Some(OsString::from("/h")), || panic!("HOME is set"));
    assert_eq!(set, Some(PathBuf::from("/h")));
    assert_eq!(resolve_home(None, pw), Some(PathBuf::from("/pw/home")));
    assert_eq!(
        resolve_home(Some(OsString::new()), pw),
        Some(PathBuf::from("/pw/home"))
    );
    assert_eq!(resolve_home(None, || None), None);
    assert_eq!(
        resolve_home(Some(OsString::new()), || Some(PathBuf::new())),
        None
    );
    let real = passwd_home().expect("the test user has a passwd entry");
    assert!(real.is_absolute(), "{}", real.display());
}

/// #12301 H3: host steps off for want of a home directory are one
/// `host_steps` alert (fingerprint `home`) and one log line per cycle, not a
/// silent off; no host step runs. At 2425ec1745 there is no such seam.
#[test]
fn host_steps_off_without_a_home_alert_in_the_failing_set() -> TestResult {
    let env = Env::new(&[])?;
    let sub = FakeSub::default();
    let why = "no home directory: HOME is unset or empty and the passwd entry names none";
    let steps = ScriptSteps::new(&sub, &env.config).with_host_off(why.to_owned());
    let summary = cycle(&env, &empty_tmux(), 1_800_000_000.0, &steps)?;
    let off: Vec<_> = summary
        .new
        .iter()
        .filter(|a| a.kind == "host_steps")
        .collect();
    assert_eq!(off.len(), 1, "{:#?}", summary.new);
    assert_eq!(off[0].fingerprint, "home");
    assert_eq!(off[0].detail, why);
    assert!(
        env.log().contains(&format!("host steps OFF {why}")),
        "{}",
        env.log()
    );
    for key in ["ts", "ps", "curl"] {
        assert!(sub.ran(key).is_empty(), "{key} ran: {:?}", sub.calls());
    }
    Ok(())
}

/// #12301: two names on one directory keep the first in key order; an
/// empty map is no account. At a63641a9c8 an empty map is a built-in list.
#[test]
fn gh_accounts_keep_the_first_name_per_directory() {
    let home = Path::new("/h");
    let dirs = BTreeMap::from([
        ("acct-b".to_owned(), "~/gh/one".to_owned()),
        ("acct-a".to_owned(), "~/gh/one".to_owned()),
        ("acct-c".to_owned(), "/abs/two".to_owned()),
    ]);
    assert_eq!(
        gh_accounts(&dirs, home),
        [
            ("acct-a".to_owned(), PathBuf::from("/h/gh/one")),
            ("acct-c".to_owned(), PathBuf::from("/abs/two")),
        ]
    );
    assert!(gh_accounts(&BTreeMap::new(), home).is_empty());
}

/// #12301 A2: with host steps on and a supervisor session other than
/// `tm-architect`, the rc steps are skipped with exactly one log line per
/// cycle, and `rc-restore.sh` never runs.
#[test]
fn rc_off_for_another_supervisor_logs_one_line_per_cycle() -> TestResult {
    let env = Env::new(&[("ARCHITECT_SESSION", "tm-sup-x")])?;
    let (now, cap, _) = architect_case("rc-failed-same-account-no-fanout");
    let sub = FakeSub::default();
    let steps = ScriptSteps::new(&sub, &env.config).with_host(host(&env, &sub));
    let tmux = ScriptedTmux::new()
        .fallback("list-panes", &listing(&[("tm-sup-x", "%5", "claude")]))
        .fallback("list-windows", "")
        .fallback("capture-pane", &cap)
        .fallback("display-message", "tm-sup-x\n");
    let line = "architect rc off: the supervisor session is tm-sup-x, not tm-architect";
    cycle(&env, &tmux, now, &steps)?;
    assert_eq!(env.log().matches(line).count(), 1, "{}", env.log());
    cycle(&env, &tmux, now + 60.0, &steps)?;
    assert_eq!(env.log().matches(line).count(), 2, "{}", env.log());
    assert!(sub.ran("rc-restore.sh").is_empty(), "{:?}", sub.calls());
    Ok(())
}
