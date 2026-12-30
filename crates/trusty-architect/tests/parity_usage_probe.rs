//! #12030 P3c4: `usage-probe.sh`'s port, `usage::probe` and the
//! `trusty-architect-usage-probe` binary, against
//! `tests/fixtures/9801/probe.jsonl`, written by the prototype's script
//! (`regen_9801.py`).
//!
//! What: every `probe` case of `corpus_9801.json` runs [`probe::run`] against
//! the corpus's own fake tmux (a sh stand-in whose state lives in files) with
//! the clock fixed at `probe_now`; it must give the golden's exit code,
//! stdout, stderr, tmux argv and ledger bytes. The argv is compared after
//! dropping the port's two crate-wide extra tokens: the leading `-u` (#11543)
//! and the `--` after `send-keys -l`. The ported Python tests and the
//! lifecycle tests run the binary with an emptied environment: `PATH` is the
//! fake tmux's directory and the system's, `HOME` a temp dir. No test starts
//! a real tmux, touches the real home or reaches the network.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::Value;
use trusty_architect::FakeClock;
use trusty_architect::poller::steps::usage::probe::{self, Probe, ProbeArgs, probe_tmux};
use trusty_architect::poller::steps::usage::{ProbeLauncher, ScriptProbe, UsagePaths, UtcTime};

// #12153: stubs go through the crate's one ETXTBSY-safe writer.
mod exec_stub;
// #14264: the recorded fakes predate the copy-mode prefix.
mod copy_mode_stub;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const BIN: &str = env!("CARGO_BIN_EXE_trusty-architect-usage-probe");
const ACCT: &str = "a@example.com";

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/9801")
        .join(name)
}

fn corpus() -> TestResult<Value> {
    Ok(serde_json::from_str(&fs::read_to_string(fixture(
        "corpus_9801.json",
    ))?)?)
}

fn golden(name: &str) -> TestResult<Vec<(String, Value)>> {
    let mut out = Vec::new();
    for line in fs::read_to_string(fixture(name))?.lines() {
        let v: Value = serde_json::from_str(line)?;
        out.push((v[0].as_str().unwrap_or_default().to_owned(), v[1].clone()));
    }
    Ok(out)
}

fn s(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

/// A case dir: `bin/tmux` (the corpus fake), `tmux/` (its state), `inbox/`
/// and `ARCHITECT.md`, so the binary finds a checkout here.
struct Case {
    dir: tempfile::TempDir,
}

impl Case {
    fn new(mode: &str, input: &str) -> TestResult<Self> {
        let dir = tempfile::tempdir()?;
        let c = Self { dir };
        fs::create_dir_all(c.bin())?;
        fs::create_dir_all(c.state())?;
        fs::create_dir_all(c.root().join("inbox"))?;
        fs::write(c.root().join("ARCHITECT.md"), "")?;
        let fake =
            s(&corpus()?["probe_fake_tmux"]).replace("__DIR__", &c.state().to_string_lossy());
        exe(&c.tmux(), &copy_mode_stub::under_copy_mode(&fake))?;
        fs::write(c.state().join("mode"), mode)?;
        fs::write(c.state().join("input"), input)?;
        if mode == "suggestion" {
            fs::write(c.state().join("suggestion"), "")?;
        }
        Ok(c)
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }
    fn bin(&self) -> PathBuf {
        self.root().join("bin")
    }
    fn state(&self) -> PathBuf {
        self.root().join("tmux")
    }
    fn tmux(&self) -> PathBuf {
        self.bin().join("tmux")
    }
    fn ledger(&self) -> PathBuf {
        self.root().join("ledger.jsonl")
    }

    fn paths(&self) -> UsagePaths {
        UsagePaths {
            ledger: self.ledger(),
            cache: self.root().join("cache.json"),
            claude_json: self.root().join("claude.json"),
            probe_script: self.root().join("probe.sh"),
            probe_log: self.root().join("inbox/usage-probe.log"),
        }
    }

    /// The fake's argv log, one call per line, fields ended by U+001F.
    fn calls(&self) -> TestResult<Vec<Vec<String>>> {
        let log = self.state().join("log");
        if !log.exists() {
            return Ok(Vec::new());
        }
        Ok(fs::read_to_string(log)?
            .lines()
            .map(|l| {
                let mut f: Vec<String> = l.split('\u{1f}').map(str::to_owned).collect();
                f.pop();
                f
            })
            .collect())
    }

    fn ledger_text(&self) -> TestResult<Option<String>> {
        match fs::read_to_string(self.ledger()) {
            Ok(t) => Ok(Some(t)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// The text `-l` typed, in order.
    fn typed(&self) -> TestResult<Vec<String>> {
        Ok(self
            .calls()?
            .into_iter()
            .filter(|c| c.iter().any(|a| a == "-l"))
            .filter_map(|mut c| c.pop())
            .collect())
    }

    /// The binary as the poller starts it, in an emptied environment.
    fn command(&self, argv: &[&str], extra: &[(&str, &str)]) -> Command {
        let mut cmd = Command::new(BIN);
        cmd.env_clear()
            .current_dir(self.root())
            .args(argv)
            .env("PATH", format!("{}:/usr/bin:/bin", self.bin().display()))
            .env("HOME", self.root())
            .env("USAGE_LEDGER", self.ledger())
            .env("USAGE_CLAUDE_JSON", self.root().join("claude.json"))
            .env("SUPERVISOR_INBOX_DIR", self.root().join("inbox"))
            .env("USAGE_STATUSLINE_CACHE", self.root().join("cache.json"))
            .envs([
                ("RC_ECHO_TRIES", "2"),
                ("RC_ECHO_SLEEP", "0"),
                ("USAGE_WAIT_TRIES", "2"),
                ("USAGE_WAIT_SLEEP", "0"),
            ])
            .envs(extra.iter().copied());
        cmd
    }
}

fn exe(path: &Path, body: &str) -> TestResult {
    // #12153: no write fd a sibling test's fork can inherit, so exec never ETXTBSYs.
    exec_stub::write_executable(path, body)?;
    Ok(())
}

/// The port's argv with its two extra tokens dropped: a leading `-u` and the
/// `--` after `-l`.
fn normalize(calls: Vec<Vec<String>>) -> Vec<Vec<String>> {
    calls
        .into_iter()
        .map(|mut c| {
            if c.first().map(String::as_str) == Some("-u") {
                c.remove(0);
            }
            if let Some(i) = c.iter().position(|a| a == "-l")
                && c.get(i + 1).map(String::as_str) == Some("--")
            {
                c.remove(i + 1);
            }
            c
        })
        .collect()
}

/// `(code, stdout, stderr, calls, ledger)` of one run.
type Ran = (i64, String, String, Vec<Vec<String>>, Option<String>);

/// Runs one corpus case through [`probe::run`]: `(code, stdout, stderr,
/// calls, ledger)`, with the case dir as `<scratch>`.
fn run_case(case: &Value, now: f64) -> TestResult<Ran> {
    let c = Case::new(s(&case["mode"]), s(&case["input"]))?;
    if let Some(text) = case["ledger"].as_str() {
        fs::write(c.ledger(), text)?;
    }
    let root = c.root().to_string_lossy().into_owned();
    let env_map: Vec<(String, String)> = case["env"]
        .as_object()
        .map(|m| {
            m.iter()
                .map(|(k, v)| (k.clone(), s(v).replace("<scratch>", &root)))
                .collect()
        })
        .unwrap_or_default();
    let env = move |k: &str| env_map.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let argv: Vec<String> = case["argv"]
        .as_array()
        .map(|a| a.iter().map(|v| s(v).to_owned()).collect())
        .unwrap_or_default();
    let out = match ProbeArgs::parse("usage-probe.sh", &argv) {
        Err(refused) => refused,
        Ok(args) => {
            let tmux = probe_tmux(&env, c.tmux());
            let clock = FakeClock::new(now);
            let paths = c.paths();
            let p = Probe {
                tmux: &tmux,
                clock: &clock,
                env: &env,
                paths: &paths,
            };
            probe::run(&args, &p)
        }
    };
    let clean = |t: &str| t.replace(&root, "<scratch>");
    let calls = normalize(c.calls()?)
        .into_iter()
        .map(|call| call.iter().map(|a| clean(a)).collect())
        .collect();
    Ok((
        i64::from(out.code),
        clean(&out.stdout),
        clean(&out.stderr),
        calls,
        c.ledger_text()?,
    ))
}

fn golden_calls(v: &Value) -> Vec<Vec<String>> {
    v.as_array()
        .map(|calls| {
            calls
                .iter()
                .map(|c| {
                    c.as_array()
                        .map(|a| a.iter().map(|x| s(x).to_owned()).collect())
                        .unwrap_or_default()
                })
                .collect()
        })
        .unwrap_or_default()
}

/// #12301: `send_guarded`'s re-read, the `-e` and `-J` captures just before
/// the first `send-keys`, dropped so the argv compares with the 2088d57a4b
/// freeze, whose `rc_send_cmd` had no re-read (it came later, #12301; the
/// 3422ecff goldens in `tests/fixtures/send_guarded_reread_12301` carry it).
/// Only that exact pair is dropped; any other shape is left to fail.
fn without_reread(mut calls: Vec<Vec<String>>) -> Vec<Vec<String>> {
    // The argv from the verb on, past a `-S <socket>` prefix.
    let verb = |c: &[String]| -> Vec<String> {
        let at = c
            .iter()
            .position(|a| a == "capture-pane" || a == "send-keys");
        at.map(|i| c[i..].to_vec()).unwrap_or_default()
    };
    let Some(i) = calls
        .iter()
        .position(|c| verb(c).first().is_some_and(|v| v == "send-keys"))
    else {
        return calls;
    };
    let boxed = ["capture-pane", "-t", "%1", "-p", "-e"];
    let screen = ["capture-pane", "-t", "%1", "-p", "-J", "-S", "-200"];
    if i >= 2 && verb(&calls[i - 2]) == boxed && verb(&calls[i - 1]) == screen {
        calls.drain(i - 2..i);
    }
    calls
}

/// Every `probe` case gives the prototype's exit code, stdout, stderr, tmux
/// argv and ledger bytes. A missing argument's stderr is compared from the
/// argument number on: the script's names its own path and line.
#[test]
fn probe_matches_python_goldens() -> TestResult {
    let corpus = corpus()?;
    let now = UtcTime::parse_iso(s(&corpus["probe_now"]))?.timestamp();
    let cases = corpus["probe"].as_array().cloned().unwrap_or_default();
    let want = golden("probe.jsonl")?;
    assert_eq!(cases.len(), want.len());
    assert!(cases.len() >= 17, "{} cases", cases.len());
    for (case, (name, g)) in cases.iter().zip(&want) {
        assert_eq!(s(&case["name"]), name);
        let (code, stdout, stderr, calls, ledger) = run_case(case, now)?;
        assert_eq!(Some(code), g["code"].as_i64(), "{name}: code");
        assert_eq!(stdout, s(&g["stdout"]), "{name}: stdout");
        if let Some(tail) = stderr.strip_prefix("usage-probe.sh: ") {
            assert!(
                s(&g["stderr"]).ends_with(&format!(": {tail}")),
                "{name}: {stderr:?} vs {}",
                g["stderr"]
            );
        } else {
            assert_eq!(stderr, s(&g["stderr"]), "{name}: stderr");
        }
        assert_eq!(
            without_reread(calls),
            golden_calls(&g["calls"]),
            "{name}: calls"
        );
        assert_eq!(ledger.as_deref(), g["ledger"].as_str(), "{name}: ledger");
    }
    Ok(())
}

/// Ruling `probe_send_reading_fails_closed`: test_usage.py's own fake draws
/// the box between ASCII-dash rules. The script types into it; the port's
/// send reading sees no box, so it skips before any key.
#[test]
fn probe_skips_a_box_its_send_reading_cannot_read() -> TestResult {
    let corpus = corpus()?;
    let now = UtcTime::parse_iso(s(&corpus["probe_now"]))?.timestamp();
    let proto = fs::read_to_string(fixture("rulings.jsonl"))?
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| v["case"] == "usage_probe:dash_rule_box")
        .ok_or("no dash_rule_box ruling")?;
    assert_eq!(proto["ruling"], "probe_send_reading_fails_closed");
    assert_eq!(
        proto["prototype"]["code"], 0,
        "the script typed and ingested"
    );
    let (code, stdout, _, calls, ledger) = run_case(&corpus["probe_dashes"], now)?;
    assert_eq!(code, 2);
    assert!(
        stdout.ends_with("skip: input box is no-prompt\n"),
        "{stdout:?}"
    );
    assert!(calls.iter().all(|c| c[0] != "send-keys"), "{calls:?}");
    assert_eq!(ledger, None);
    Ok(())
}

// Python: test_usage_probe_types_reads_escapes_and_ingests
#[test]
fn test_usage_probe_types_reads_escapes_and_ingests() -> TestResult {
    let c = Case::new("ok", "")?;
    let out = c.command(&["tm-x", "%1", ACCT], &[]).output()?;
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let rec: Value = serde_json::from_str(c.ledger_text()?.as_deref().unwrap_or("").trim())?;
    let got = [
        &rec["source"],
        &rec["account"],
        &rec["pct5h"],
        &rec["pctwk"],
    ];
    let want = [
        Value::from("usage-cmd"),
        Value::from(ACCT),
        Value::from(9),
        Value::from(84),
    ];
    assert_eq!(got, want.iter().collect::<Vec<_>>().as_slice());
    assert_eq!(c.typed()?, ["/usage"]);
    assert!(c.state().join("esc").exists(), "Escape closes /usage");
    Ok(())
}

// Python: test_usage_probe_never_types_over_a_draft_or_a_running_turn
#[test]
fn test_usage_probe_never_types_over_a_draft_or_a_running_turn() -> TestResult {
    let draft = Case::new("ok", "half a thought")?;
    let out = draft.command(&["tm-x", "%1", ACCT], &[]).output()?;
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(draft.typed()?.is_empty() && draft.ledger_text()?.is_none());
    let busy = Case::new("busy", "")?;
    let out = busy.command(&["tm-x", "%1", ACCT], &[]).output()?;
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(busy.typed()?.is_empty());
    Ok(())
}

/// With no Architect checkout at or above the working directory the binary
/// exits 1 before any tmux call.
#[test]
fn probe_without_a_checkout_touches_no_pane() -> TestResult {
    let c = Case::new("ok", "")?;
    fs::remove_file(c.root().join("ARCHITECT.md"))?;
    let out = c.command(&["tm-x", "%1", ACCT], &[]).output()?;
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("no Architect checkout"));
    assert!(c.calls()?.is_empty());
    Ok(())
}

fn alive(pid: &str) -> bool {
    pid.parse::<i32>()
        // SAFETY: signal 0 only probes; a reaped pid answers ESRCH.
        .is_ok_and(|p| unsafe { libc::kill(p, 0) } == 0)
}

fn wait_for(path: &Path, within: Duration) -> String {
    let end = Instant::now() + within;
    while Instant::now() < end {
        if let Ok(t) = fs::read_to_string(path)
            && t.ends_with('\n')
        {
            return t;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    String::new()
}

/// Fail-Open Check: a tmux call that never exits is killed and reaped at the
/// call's timeout. At the box read that is `missing` (exit 2, no key); once
/// `/usage` shows, the capture is empty, so nothing is recorded (exit 1).
#[test]
fn a_tmux_timeout_is_reaped_and_records_nothing() -> TestResult {
    for (mode, want) in [("hang", 2), ("hang_shown", 1)] {
        let c = Case::new(mode, "")?;
        let env = |k: &str| {
            [
                ("RC_ECHO_TRIES", "2"),
                ("RC_ECHO_SLEEP", "0"),
                ("USAGE_WAIT_TRIES", "2"),
                ("USAGE_WAIT_SLEEP", "0"),
            ]
            .iter()
            .find(|(n, _)| *n == k)
            .map(|(_, v)| (*v).to_owned())
        };
        // #10428: a first exec on macOS can outlast the timeout; warm it up.
        let warm = Command::new(c.tmux())
            .args("copy-mode -q -t %1 ; send-keys -t %1 x".split(' '))
            .status()?;
        assert!(warm.success());
        fs::remove_file(c.state().join("log"))?;
        let timeout = Duration::from_secs(1);
        let tmux = probe_tmux(&env, c.tmux()).with_timeout(timeout);
        let clock = FakeClock::new(1_791_390_000.0);
        let paths = c.paths();
        let p = Probe {
            tmux: &tmux,
            clock: &clock,
            env: &env,
            paths: &paths,
        };
        let args = ProbeArgs::parse("p", &["tm-x", "%1", ACCT].map(str::to_owned))
            .map_err(|o| o.stderr)?;
        let start = Instant::now();
        let out = probe::run(&args, &p);
        let elapsed = start.elapsed();
        assert_eq!(out.code, want, "{mode}: {}{}", out.stdout, out.stderr);
        assert!(elapsed < Duration::from_secs(8), "{mode}: {elapsed:?}");
        assert_eq!(c.ledger_text()?, None, "{mode}: no reading");
        let pids = wait_for(&c.state().join("pids"), Duration::from_secs(1));
        let tmux_pid = pids.split_whitespace().next().unwrap_or("");
        assert!(!tmux_pid.is_empty(), "{mode}: the fake wrote no pid");
        assert!(!alive(tmux_pid), "{mode}: tmux {tmux_pid} was not reaped");
        if mode == "hang" {
            assert!(c.typed()?.is_empty(), "no key after a failed read");
        }
    }
    Ok(())
}

/// The poller's launcher over the binary: a tmux under the probe that never
/// exits is killed with the probe's whole process group at the launcher's
/// deadline, and both are gone well within the bound.
#[test]
fn a_hung_tmux_under_the_probe_is_killed_with_its_group_and_reaped() -> TestResult {
    let c = Case::new("hang", "")?;
    let wrapper = c.root().join("probe.sh");
    let env = format!(
        "PATH='{bin}:/usr/bin:/bin' HOME='{root}' USAGE_LEDGER='{root}/ledger.jsonl' \
         USAGE_CLAUDE_JSON='{root}/claude.json' SUPERVISOR_INBOX_DIR='{root}/inbox' \
         USAGE_STATUSLINE_CACHE='{root}/cache.json' RC_ECHO_TRIES=2 RC_ECHO_SLEEP=0",
        bin = c.bin().display(),
        root = c.root().display()
    );
    exe(
        &wrapper,
        &format!(
            "#!/bin/sh\ncd '{}' || exit 1\nexec /usr/bin/env -i {env} '{BIN}' \"$@\"\n",
            c.root().display()
        ),
    )?;
    // #10428: a first exec on macOS can outlast the deadline; warm both up.
    assert_eq!(
        Command::new(&wrapper).status()?.code(),
        Some(1),
        "no arguments"
    );
    let warm = Command::new(c.tmux())
        .args("copy-mode -q -t %1 ; send-keys -t %1 x".split(' '))
        .status()?;
    assert!(warm.success());
    let probe = ScriptProbe::new(&c.paths()).with_deadline(Duration::from_millis(1500));
    let start = Instant::now();
    probe.launch("tm-x", "%1", ACCT)?;
    let line = wait_for(&c.state().join("pids"), Duration::from_secs(10));
    let both: Vec<&str> = line.split_whitespace().collect();
    assert_eq!(both.len(), 2, "tmux and probe pids: {line:?}");
    while both.iter().any(|p| alive(p)) && start.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(50));
    }
    let gone = both.iter().all(|p| !alive(p));
    let took = start.elapsed();
    // Best-effort cleanup when the assertion below is about to fail.
    let _ = Command::new("kill")
        .args(["-KILL", "--", &format!("-{}", both[1])])
        .stderr(std::process::Stdio::null())
        .status();
    assert!(gone, "probe and tmux outlived the deadline: {line:?}");
    assert!(
        took >= Duration::from_millis(1500),
        "killed before the deadline: {took:?}"
    );
    assert_eq!(c.ledger_text()?, None);
    Ok(())
}

/// #12195: a `/usage` screen in the pane, as the corpus fake draws it.
fn usage_screen(pct5h: u32, pctwk: u32) -> String {
    format!(
        "  Current session\n  {pct5h}% used\n  Resets 4:50pm (America/New_York)\n  \
         Current week (all models)\n  {pctwk}% used\n  Resets Oct 9 at 3am (America/New_York)\n"
    )
}

/// #12195: `above`, then the input box holding `input`.
fn pane_text(above: &str, input: &str) -> String {
    let rule = "─".repeat(40);
    format!("{above}{rule}\n❯ {input}\n{rule}\n")
}

/// #12195: one probe run over a scripted pane. The capture-pane answers are
/// the box read, the pre-send capture, `send_guarded`'s two re-read
/// captures (#12301) and the echo read, then `after` for every later
/// capture. `(code, stdout, ledger)`.
fn run_scripted(above: &str, after: &str) -> TestResult<(i32, String, Option<String>)> {
    let tmux = trusty_architect::ScriptedTmux::new()
        .script("capture-pane", &pane_text(above, ""))
        .script("capture-pane", &pane_text(above, ""))
        .script("capture-pane", &pane_text(above, ""))
        .script("capture-pane", &pane_text(above, ""))
        .script("capture-pane", &pane_text(above, "/usage"))
        .fallback("capture-pane", after)
        .fallback("send-keys", "");
    run_probe(&tmux)
}

/// #12195: one probe run over `tmux`, with the waits at 2 x 0 s.
fn run_probe(tmux: &trusty_architect::ScriptedTmux) -> TestResult<(i32, String, Option<String>)> {
    let c = Case::new("ok", "")?;
    let env = |k: &str| {
        [
            ("RC_ECHO_TRIES", "2"),
            ("RC_ECHO_SLEEP", "0"),
            ("USAGE_WAIT_TRIES", "2"),
            ("USAGE_WAIT_SLEEP", "0"),
        ]
        .iter()
        .find(|(n, _)| *n == k)
        .map(|(_, v)| (*v).to_owned())
    };
    let now = UtcTime::parse_iso(s(&corpus()?["probe_now"]))?.timestamp();
    let clock = FakeClock::new(now);
    let paths = c.paths();
    let p = Probe {
        tmux,
        clock: &clock,
        env: &env,
        paths: &paths,
    };
    let args =
        ProbeArgs::parse("p", &["tm-x", "%1", ACCT].map(str::to_owned)).map_err(|o| o.stderr)?;
    let out = probe::run(&args, &p);
    Ok((out.code, out.stdout, c.ledger_text()?))
}

/// #12195: an earlier `/usage` screen still in scrollback, and no new screen
/// after the send (the pane unchanged, or scrolled by one line), records no
/// figures and exits 1.
#[test]
fn a_stale_usage_screen_in_scrollback_records_nothing() -> TestResult {
    let old = format!("earlier output\n{}", usage_screen(50, 60));
    let scrolled = pane_text(&usage_screen(50, 60), "");
    for (name, after) in [("unchanged", pane_text(&old, "")), ("scrolled", scrolled)] {
        let (code, stdout, ledger) = run_scripted(&old, &after)?;
        assert_eq!(code, 1, "{name}: {stdout}");
        assert!(
            stdout.ends_with("fail: no /usage figures in the capture\n"),
            "{name}: {stdout:?}"
        );
        assert_eq!(ledger, None, "{name}: no reading");
    }
    Ok(())
}

/// #12195: a new `/usage` screen below an old one is recorded, with its own
/// figures, even though its `Resets` lines repeat the old screen's.
#[test]
fn a_fresh_usage_screen_below_a_stale_one_is_recorded() -> TestResult {
    let old = usage_screen(50, 60);
    let after = pane_text(&format!("{old}{}", usage_screen(9, 84)), "");
    let (code, stdout, ledger) = run_scripted(&old, &after)?;
    assert_eq!(code, 0, "{stdout}");
    let rec: Value = serde_json::from_str(ledger.as_deref().unwrap_or("").trim())?;
    assert_eq!(
        (&rec["pct5h"], &rec["pctwk"]),
        (&Value::from(9), &Value::from(84))
    );
    Ok(())
}

/// #12195 Fail-Open Check: a pre-send capture that fails or comes back empty
/// leaves no baseline. The probe skips (exit 2) before any key, so a stale
/// `/usage` screen in a later capture is never read or recorded.
#[test]
fn a_failed_pre_send_capture_sends_and_records_nothing() -> TestResult {
    let old = format!("earlier output\n{}", usage_screen(50, 60));
    for name in ["failed", "empty"] {
        let tmux =
            trusty_architect::ScriptedTmux::new().script("capture-pane", &pane_text(&old, ""));
        let tmux = match name {
            "failed" => tmux.fail("capture-pane", "boom"),
            _ => tmux.script("capture-pane", ""),
        }
        .script("capture-pane", &pane_text(&old, "/usage"))
        .fallback("capture-pane", &pane_text(&old, ""))
        .fallback("send-keys", "");
        let (code, stdout, ledger) = run_probe(&tmux)?;
        assert_eq!(code, 2, "{name}: {stdout}");
        assert!(
            stdout.ends_with("skip: no pre-send capture\n"),
            "{name}: {stdout:?}"
        );
        assert!(tmux.sends().is_empty(), "{name}: {:?}", tmux.sends());
        assert_eq!(ledger, None, "{name}: no reading");
    }
    Ok(())
}
