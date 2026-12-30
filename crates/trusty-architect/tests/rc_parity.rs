//! #12281: the rc goldens replay against the port.
//!
//! `fixtures/rc/gen.py` ran the frozen `rc-restore.sh`, `rc-disconnect.sh`
//! (with `rc-lib.sh` and `input-state.py`) and `rc_urls.py` against a stub
//! tmux that answers from each case's scenario, a stub `sleep` that only
//! logs, and a `date` pinned to 12:00:00Z. Each case records every tmux argv
//! and sleep in order, stdout, the exit code and `relaunch.log`. The port
//! runs the same scenario through a fake [`RcTmux`] and a recording clock,
//! and must make the same calls in the same order, plus one box read after
//! each submitted command (`enter_reread`, #14264). `source` names the
//! Architect freeze commit (P2 `0fbbc81eed`) and each script's blob id.

mod enter_reread;

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::time::Duration;

use serde_json::Value;
use trusty_architect::Clock;
use trusty_architect::rc::cli::{Deps, run};
use trusty_architect::rc::{RcError, RcTmux, Via};

/// 2026-11-30T12:00:00Z, the stub `date`'s answer.
const NOW: f64 = 1_796_040_000.0;

type Calls = Rc<RefCell<Vec<Vec<String>>>>;

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/rc")
}

fn golden() -> Value {
    serde_json::from_str(&std::fs::read_to_string(fixtures().join("golden.json")).unwrap()).unwrap()
}

/// Why: a golden is parity evidence only against the script it came from;
/// the parity target is the Architect checkout at a phase freeze commit.
/// What: every `*.json` golden here carries `source` with a portable repo
/// label (no path), a 40-hex freeze sha, and one entry per script that ran.
/// Test: this test.
#[test]
fn every_golden_records_its_source() {
    let hex40 = |v: &Value| {
        v.as_str()
            .is_some_and(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))
    };
    let mut seen = 0;
    for e in std::fs::read_dir(fixtures()).unwrap() {
        let path = e.unwrap().path();
        if path.extension().is_none_or(|x| x != "json") {
            continue;
        }
        seen += 1;
        let doc: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let src = &doc["source"];
        let label = src["repo"].as_str().unwrap_or_default();
        assert!(
            !label.is_empty() && !label.contains(['/', '\\', '~']),
            "{}: no portable source repo label: {src}",
            path.display()
        );
        assert!(
            hex40(&src["sha"]),
            "{}: no freeze sha: {src}",
            path.display()
        );
        let scripts = src["scripts"].as_object().cloned().unwrap_or_default();
        for want in [
            "scripts/rc-lib.sh",
            "scripts/rc-restore.sh",
            "scripts/rc-disconnect.sh",
            "scripts/rc_urls.py",
            "scripts/input-state.py",
        ] {
            assert!(
                scripts.contains_key(want),
                "{}: {want} has no source",
                path.display()
            );
        }
        for (name, s) in &scripts {
            assert_eq!(s["repo"], src["repo"], "{name}");
            assert_eq!(s["sha"], src["sha"], "{name}");
            assert!(hex40(&s["blob"]), "{name}: no blob id");
        }
    }
    assert!(seen > 0, "no goldens found");
}

/// The stub tmux of `gen.py`, in Rust: same scenario, same answers.
struct Fake {
    scenario: Value,
    screens: Value,
    socket: Option<String>,
    calls: Calls,
    next_cap: Cell<usize>,
    /// `(verb, n)`: that verb's calls fail from its `n`th (1-based) on, as a
    /// tmux that cannot run or times out.
    fail: Option<(&'static str, usize)>,
    /// How many calls the failing verb has had so far.
    fail_seen: Cell<usize>,
    /// The box screen while a typed command waits for Enter, and whether Enter was pressed.
    typed: RefCell<(String, bool)>,
}

/// tmux's capture without `-e`: SGR escapes removed.
fn strip_sgr(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find("\x1b[") {
        out.push_str(&rest[..i]);
        let tail = &rest[i + 2..];
        let n = tail
            .bytes()
            .take_while(|b| b.is_ascii_digit() || *b == b';')
            .count();
        if tail[n..].starts_with('m') {
            rest = &tail[n + 1..];
        } else {
            out.push_str("\x1b[");
            rest = tail;
        }
    }
    out.push_str(rest);
    out
}

impl RcTmux for Fake {
    fn tmux(&self, via: Via, args: &[&str]) -> Result<(i32, Vec<u8>), RcError> {
        let mut argv: Vec<String> = Vec::new();
        if let (Via::Lib, Some(s)) = (via, &self.socket) {
            argv.extend(["-S".to_owned(), s.clone()]);
        }
        argv.extend(args.iter().map(|a| (*a).to_owned()));
        self.calls.borrow_mut().push(argv);
        if let Some((_, from)) = self.fail.filter(|(v, _)| *v == args[0])
            && self.fail_seen.replace(self.fail_seen.get() + 1) + 1 >= from
        {
            return Err(RcError::Tmux {
                verb: args[0].to_owned(),
                detail: "timed out after 10s".to_owned(),
            });
        }
        // Every rc call is `<verb> <flag> <target> ...`: the target is third.
        let target = args.get(2).copied().unwrap_or_default();
        Ok(match args[0] {
            "has-session" => {
                // #14264: the next session starts; no read after Enter is due.
                self.typed.borrow_mut().1 = false;
                let up = self.scenario["sessions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|s| s.as_str() == target.strip_prefix('='));
                (if up { 0 } else { 1 }, Vec::new())
            }
            "display" => {
                let cmd = self.scenario["display"].as_str().unwrap();
                (0, format!("{cmd}\n").into_bytes())
            }
            // #14264: the read after Enter is not in the frozen capture list. The
            // box is empty, or as it was when the scenario's `enter` is `lost`.
            "capture-pane" if args.contains(&"-e") && self.typed.borrow().1 => {
                let kept = self.typed.borrow().0.clone();
                let empty = self.screens["empty"].as_str().unwrap();
                let lost = self.scenario["enter"] == "lost";
                (0, if lost { kept } else { empty.to_owned() }.into_bytes())
            }
            "send-keys" => {
                let mut typed = self.typed.borrow_mut();
                typed.1 = args.last() == Some(&"Enter");
                (
                    i32::from(typed.1 && self.scenario["enter"] == "refused"),
                    Vec::new(),
                )
            }
            "capture-pane" => {
                let caps = self.scenario["caps"].as_array().unwrap();
                let n = self.next_cap.get();
                self.next_cap.set(n + 1);
                match caps[n.min(caps.len() - 1)].as_str() {
                    None => (1, Vec::new()),
                    Some(name) => {
                        let text = self.screens[name].as_str().unwrap();
                        let text = if args.contains(&"-e") {
                            text.to_owned()
                        } else {
                            strip_sgr(text)
                        };
                        if args.contains(&"-e") {
                            self.typed.borrow_mut().0.clone_from(&text);
                        }
                        let bytes = text.into_bytes();
                        (0, replace_ff(&bytes))
                    }
                }
            }
            _ => (0, Vec::new()),
        })
    }
}

/// `<0xff>` in a screen is the byte 0xff.
fn replace_ff(b: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i..].starts_with(b"<0xff>") {
            out.push(0xff);
            i += 6;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    out
}

/// A clock pinned at [`NOW`] that logs each sleep as the stub `sleep` does.
struct RecClock(Calls);

impl Clock for RecClock {
    fn now_unix(&self) -> f64 {
        NOW
    }

    fn sleep(&self, d: Duration) {
        let secs = format!("{}", d.as_secs_f64());
        self.0.borrow_mut().push(vec!["sleep".to_owned(), secs]);
    }
}

/// One port run: the outcome, the calls, and the log text.
struct Ran {
    stdout: String,
    stderr: String,
    code: i32,
    calls: Vec<Vec<String>>,
    log: String,
}

fn run_case(
    case: &Value,
    screens: &Value,
    url_log: &[u8],
    fail: Option<(&'static str, usize)>,
) -> Ran {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("logs/relaunch.log");
    std::fs::create_dir_all(log.parent().unwrap()).unwrap();
    let url_path = dir.path().join("url.log");
    if case["with_log"].as_bool().unwrap_or(false) {
        std::fs::write(&url_path, url_log).unwrap();
    }
    let mut vars: Vec<(String, String)> = case["env"]
        .as_object()
        .map(|m| {
            m.iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_owned()))
                .collect()
        })
        .unwrap_or_default();
    vars.push(("RC_RESTORE_LOG".into(), log.to_string_lossy().into_owned()));
    vars.push(("RC_URL_LOG".into(), url_path.to_string_lossy().into_owned()));
    let socket = vars
        .iter()
        .find(|(k, _)| k == "TMUX_SOCKET")
        .map(|(_, v)| v.clone());
    let env = move |k: &str| vars.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let calls: Calls = Rc::default();
    let fake = Fake {
        scenario: case["scenario"].clone(),
        screens: screens.clone(),
        socket,
        calls: calls.clone(),
        next_cap: Cell::new(0),
        fail,
        fail_seen: Cell::new(0),
        typed: RefCell::default(),
    };
    let clock = RecClock(calls.clone());
    let mut argv = vec![case["verb"].as_str().unwrap().to_owned()];
    argv.extend(
        case["argv"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a.as_str().unwrap().to_owned()),
    );
    let out = run(
        &argv,
        &Deps {
            tmux: &fake,
            clock: &clock,
            env: &env,
            checkout: None,
        },
    );
    let calls = calls.borrow().clone();
    Ran {
        stdout: out.stdout,
        stderr: out.stderr,
        code: out.code,
        calls,
        log: std::fs::read_to_string(&log).unwrap_or_default(),
    }
}

fn url_log(doc: &Value) -> Vec<u8> {
    let hex = doc["url_log_hex"].as_str().unwrap();
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

fn cases(doc: &Value) -> Vec<Value> {
    doc["cases"].as_array().unwrap().clone()
}

fn find(doc: &Value, name: &str) -> Value {
    cases(doc).into_iter().find(|c| c["name"] == name).unwrap()
}

/// The port's own usage text where the script names its path.
fn port_stderr(name: &str) -> Option<&'static str> {
    match name {
        "restore_no_args" => Some("usage: trusty-architect-rc restore <session>...\n"),
        "disconnect_missing_arg" | "disconnect_empty_arg" => {
            Some("trusty-architect-rc: 1: usage: trusty-architect-rc disconnect <session>\n")
        }
        _ => None,
    }
}

/// Why: the parity bar for the slice: same tmux calls in the same order,
/// same sleeps, stdout, exit code and log lines as the frozen scripts.
/// What: replays every golden case; stderr must be empty where the script's
/// was empty or a Python traceback (a non-UTF-8 pane), else the port's
/// usage text.
/// Test: this test.
#[test]
fn every_golden_case_replays_against_the_port() {
    let doc = golden();
    let log = url_log(&doc);
    let mut failed = Vec::new();
    let mut n = 0;
    for case in cases(&doc) {
        n += 1;
        let name = case["name"].as_str().unwrap().to_owned();
        let ran = run_case(&case, &doc["screens"], &log, None);
        let frozen: Vec<Vec<String>> =
            serde_json::from_value(case["calls"].clone()).unwrap_or_default();
        let want_calls = enter_reread::with_reread(&frozen);
        let want_stderr = match (port_stderr(&name), case["stderr"].as_str().unwrap()) {
            (Some(s), _) => s,
            (None, "" | "TRACEBACK") => "",
            (None, other) => other,
        };
        let checks = [
            ("calls", ran.calls == want_calls, format!("{:?}", ran.calls)),
            ("stdout", ran.stdout == case["stdout"], ran.stdout.clone()),
            (
                "code",
                i64::from(ran.code) == case["code"],
                ran.code.to_string(),
            ),
            ("stderr", ran.stderr == want_stderr, ran.stderr.clone()),
            (
                "log",
                case["verb"] == "url" || ran.log == case["log"].as_str().unwrap_or(""),
                ran.log.clone(),
            ),
        ];
        for (what, ok, got) in checks {
            if !ok {
                failed.push(format!("{name}: {what} differs; port gave {got:?}"));
            }
        }
    }
    assert!(n >= 40, "only {n} golden cases");
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// Why: `TMUX_SOCKET` reaches `rc-lib.sh` and `input-state.py` only; the
/// scripts' own `has-session`, `display`, `capture-pane -p` and
/// `rename-window` go to the default server. A parity quirk, kept on purpose.
/// What: in the socket goldens, a call carries `-S` exactly when it is not
/// one of those four, and the port makes the same calls.
/// Test: this test.
#[test]
fn tmux_socket_reaches_only_the_rc_lib_calls() {
    let doc = golden();
    for name in ["restore_restored_socket", "disconnect_disconnected_socket"] {
        let case = find(&doc, name);
        let ran = run_case(&case, &doc["screens"], &[], None);
        let frozen: Vec<Vec<String>> = serde_json::from_value(case["calls"].clone()).unwrap();
        let want = enter_reread::with_reread(&frozen);
        assert_eq!(ran.calls, want, "{name}");
        for call in ran.calls.iter().filter(|c| c[0] != "sleep") {
            let raw = matches!(
                call[0].as_str(),
                "has-session" | "display" | "rename-window"
            ) || (call[0] == "capture-pane" && call.len() == 4);
            assert_eq!(call[0] != "-S", raw, "{name}: {call:?}");
        }
        assert!(
            ran.calls.iter().any(|c| c[0] == "-S"),
            "{name}: no socketed call"
        );
    }
}

/// Why: the scripts read a tmux that cannot run or hangs as an empty answer;
/// the port fails the session instead (fail-closed divergence).
/// What: a failing `send-keys` ends the restore at that call, exit 1; a
/// missing tmux fails `has-session` in both verbs.
/// Test: this test.
#[test]
fn a_tmux_failure_fails_the_session_closed() {
    let doc = golden();
    let case = find(&doc, "restore_restored");
    let ran = run_case(&case, &doc["screens"], &[], Some(("send-keys", 1)));
    assert_eq!(ran.code, 1);
    assert_eq!(
        ran.stdout,
        "tm-demo-01 failed tmux send-keys: timed out after 10s\n"
    );
    assert!(
        ran.stderr.contains("tmux send-keys: timed out"),
        "{}",
        ran.stderr
    );
    assert_eq!(
        ran.calls.last().unwrap()[0],
        "send-keys",
        "no call after a failed type: nothing was typed to clear"
    );
    for name in ["restore_restored", "disconnect_disconnected"] {
        let ran = run_case(
            &find(&doc, name),
            &doc["screens"],
            &[],
            Some(("has-session", 1)),
        );
        assert_eq!(ran.code, 1, "{name}");
        assert_eq!(ran.calls.len(), 1, "{name}");
        assert!(
            ran.stdout
                .ends_with("failed tmux has-session: timed out after 10s\n")
        );
    }
}

/// Why: #14264: tmux can refuse Enter, or accept it into a pane that takes no
/// input; either way the command was not sent, as `_rc_submit` reports it.
/// What: with Enter refused (exit 1) or lost (the box keeps the text), both
/// verbs fail with exit 1, log `NOT-DELIVERED` and press no further key.
/// Test: this test.
#[test]
fn an_enter_that_submits_nothing_is_not_reported_as_sent_14264() {
    let doc = golden();
    for (name, cmd) in [
        ("restore_restored", "/rename tm-demo-01"),
        ("disconnect_disconnected", "/remote-control"),
    ] {
        for (enter, why) in [
            ("refused", "tmux refused Enter"),
            ("lost", "still in the box after Enter"),
        ] {
            let mut case = find(&doc, name);
            case["scenario"]["enter"] = enter.into();
            let ran = run_case(&case, &doc["screens"], &[], None);
            assert_eq!(ran.code, 1, "{name} {enter}: {}", ran.stdout);
            assert!(!ran.log.contains(&format!("sent {cmd}")), "{}", ran.log);
            let line = format!("NOT-DELIVERED: {cmd} ({why})");
            assert!(ran.log.contains(&line), "{name} {enter}: {}", ran.log);
            let keys = ran
                .calls
                .iter()
                .filter(|c| c.iter().any(|a| a == "send-keys"));
            assert_eq!(keys.count(), 2, "{name} {enter}: {:?}", ran.calls);
        }
    }
}

/// Why: #12281: a failure after keys were sent must not leave the pane
/// changed. The scripts read a failed capture as empty and fall through to
/// C-u or the final Escape; the port fails closed but sends that key first.
/// What: a `capture-pane` that fails from its `n`th call on, in the
/// `send_cmd` echo poll, the connect dialog check, and the disconnect loop
/// (before and after `Down`): exit 1 with the same `failed tmux` line, and
/// the one call after the failing capture is the cleanup key.
/// Test: this test.
#[test]
fn a_failure_after_keys_were_sent_cleans_up_the_pane() {
    let doc = golden();
    let cases = [
        // Captures 1-2 are pre-type; the 3rd is the `/rename` echo poll.
        ("restore_restored", 3, "C-u"),
        // The 9th capture is the dialog check after `/remote-control`; the 4th
        // and the 8th read the box after Enter (#14264).
        ("restore_restored", 9, "Escape"),
        // The 5th capture is the first dialog check of the loop.
        ("disconnect_disconnected", 5, "Escape"),
        // The 7th capture is the dialog check after `Down`.
        ("disconnect_disconnected", 7, "Escape"),
    ];
    let mut failed = Vec::new();
    for (name, from, key) in cases {
        let ran = run_case(
            &find(&doc, name),
            &doc["screens"],
            &[],
            Some(("capture-pane", from)),
        );
        let n = ran.calls.len();
        let tail = &ran.calls[n.saturating_sub(2)..];
        let ok = ran.code == 1
            && ran.stdout == "tm-demo-01 failed tmux capture-pane: timed out after 10s\n"
            && tail.len() == 2
            && tail[0][0] == "capture-pane"
            && tail[1] == ["send-keys", "-t", "=tm-demo-01:", key];
        if !ok {
            failed.push(format!(
                "{name} capture #{from}: want exit 1 then {key}; got exit {} {:?} last calls {tail:?}",
                ran.code, ran.stdout
            ));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// Why: the scripts append to the log after keys are sent; a log that cannot
/// be written must stop the run before the first tmux call.
/// What: `RC_RESTORE_LOG` naming a directory is exit 1 with the error on
/// stderr and no tmux call, for both verbs.
/// Test: this test.
#[test]
fn an_unwritable_log_refuses_before_any_tmux_call() {
    let dir = tempfile::tempdir().unwrap();
    let log_dir = dir.path().to_string_lossy().into_owned();
    let env = move |k: &str| (k == "RC_RESTORE_LOG").then(|| log_dir.clone());
    let calls: Calls = Rc::default();
    let fake = Fake {
        scenario: serde_json::json!({"sessions": ["tm-demo-01"], "display": "claude", "caps": ["x"]}),
        screens: serde_json::json!({"x": ""}),
        socket: None,
        calls: calls.clone(),
        next_cap: Cell::new(0),
        fail: None,
        fail_seen: Cell::new(0),
        typed: RefCell::default(),
    };
    let clock = RecClock(calls.clone());
    for verb in ["restore", "disconnect"] {
        let argv = [verb.to_owned(), "tm-demo-01".to_owned()];
        let deps = Deps {
            tmux: &fake,
            clock: &clock,
            env: &env,
            checkout: None,
        };
        let out = run(&argv, &deps);
        assert_eq!(out.code, 1, "{verb}");
        assert!(
            out.stderr.contains("cannot write"),
            "{verb}: {}",
            out.stderr
        );
        assert!(calls.borrow().is_empty(), "{verb}: tmux was called");
    }
}

/// Why: the shipped binary is what the questions session will call.
/// What: `url` prints the logged URL (exit 0); no verb is exit 2; `restore`
/// with no session is the usage line (exit 1); with no log variable and no
/// checkout, `url` is refused (exit 1). None of these reaches tmux.
/// Test: this test.
#[test]
fn the_binary_prints_a_logged_url_and_refuses_bad_usage() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("relaunch.log");
    std::fs::write(
        &log,
        "12:00:00Z tm-demo-01 rc: https://claude.ai/code/session_FIXTURE0001\n",
    )
    .unwrap();
    let bin = || {
        let mut c = Command::new(env!("CARGO_BIN_EXE_trusty-architect-rc"));
        c.current_dir(dir.path())
            .env_remove("RC_URL_LOG")
            .env_remove("RC_RESTORE_LOG");
        c
    };
    let out = bin()
        .args(["url", "tm-demo-01"])
        .env("RC_URL_LOG", &log)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(out.stdout, b"https://claude.ai/code/session_FIXTURE0001\n");
    let out = bin().output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    let out = bin().arg("restore").output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        out.stderr,
        b"usage: trusty-architect-rc restore <session>...\n"
    );
    let out = bin().args(["url", "tm-demo-01"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("no Architect checkout"));
}
