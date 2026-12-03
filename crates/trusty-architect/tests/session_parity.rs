//! #12289: the session goldens replay against the port.
//!
//! `fixtures/session/gen.py` ran the frozen `effort-governor.py` (in
//! process, its clock pinned), `effort-send.sh` (against a stub tmux that
//! holds one pane, a stub `sleep`, and the frozen `input-state.py` and
//! governor), `turn-active.py` and `architect-idle.py`. The port runs each
//! case through a fake [`SessionTmux`] / [`PaneSender`] and a recording
//! clock, and must make the same tmux calls in the same order, print the
//! same stdout and exit code, and leave the same state file. `source` names
//! the Architect freeze commit (`0fbbc81eed`) and each script's blob id.
//! #12433: `golden.json`'s governor is the bundled copy (`bundled_source`).

mod golden_source;

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, UNIX_EPOCH};

use serde_json::{Value, json};
use trusty_architect::Clock;
use trusty_architect::session::cli::{Deps, run};
use trusty_architect::session::{PaneSender, SessionError, SessionTmux};

const ME_GOV: &str = "trusty-architect-session effort-governor";
type Calls = Rc<RefCell<Vec<Vec<String>>>>;

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/session")
}

fn golden() -> Value {
    serde_json::from_str(&std::fs::read_to_string(fixtures().join("golden.json")).unwrap()).unwrap()
}

/// Why: a golden is parity evidence only against the script it came from.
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
            "{src}"
        );
        assert!(hex40(&src["sha"]), "no freeze sha: {src}");
        let scripts = src["scripts"].as_object().cloned().unwrap_or_default();
        // #12289 W3a-2: golden_control.json names its own scripts
        // (`the_control_golden_records_its_source`).
        let effort = path.file_name().is_some_and(|n| n == "golden.json");
        assert!(!scripts.is_empty(), "{}: no scripts", path.display());
        // #12433: the governor is recorded from the bundled copy.
        if effort {
            assert_eq!(
                golden_source::bundled_source_problems(&doc),
                Vec::<String>::new()
            );
            assert!(
                doc["bundled_source"]["scripts"]["effort-governor.py"].is_string(),
                "effort-governor.py has no bundled source"
            );
        }
        for want in [
            "effort-send.sh",
            "turn-active.py",
            "architect-idle.py",
            "usage.py",
            "input-state.py",
            "fleet-classify.py",
            "self-ctx.py",
        ]
        .into_iter()
        .filter(|_| effort)
        {
            assert!(
                scripts.contains_key(&format!("scripts/{want}")),
                "{want} has no source"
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

/// The stub tmux of `gen.py` for both verbs: `list-sessions` answers the
/// case's scenario; `capture-pane` / `send-keys` drive one pane.
struct Fake {
    socket: Option<String>,
    calls: Calls,
    list: Option<Value>,
    pane: RefCell<Value>,
}

impl Fake {
    fn record(&self, args: &[&str]) {
        let mut argv: Vec<String> = Vec::new();
        if let Some(s) = &self.socket {
            argv.extend(["-S".to_owned(), s.clone()]);
        }
        argv.extend(args.iter().map(|a| (*a).to_owned()));
        self.calls.borrow_mut().push(argv);
    }
}

const RULE: &str = "────────────────────────────────────────";

impl SessionTmux for Fake {
    fn read(&self, args: &[&str]) -> Result<(i32, Vec<u8>), SessionError> {
        if args[0] == "list-sessions" {
            let Some(sc) = &self.list else {
                return Err(SessionError::Tmux {
                    verb: "list-sessions".into(),
                    detail: "no tmux".into(),
                });
            };
            self.record(args);
            let code = i32::try_from(sc["exit"].as_i64().unwrap()).unwrap();
            return Ok((code, sc["out"].as_str().unwrap().as_bytes().to_vec()));
        }
        self.record(args);
        let st = self.pane.borrow();
        if st["capture_fail"].as_bool().unwrap() {
            return Ok((1, Vec::new()));
        }
        let s = |k: &str| st[k].as_str().unwrap().to_owned();
        let boxed = if !s("input").is_empty() {
            s("input") + &s("hint")
        } else if !s("suggestion").is_empty() {
            format!("\x1b[2m{}\x1b[0m", s("suggestion"))
        } else {
            String::new()
        };
        let mut rows: Vec<String> = serde_json::from_value(st["lines"].clone()).unwrap();
        if st["box"].as_bool().unwrap() {
            rows.extend([
                RULE.into(),
                format!("❯ {boxed}"),
                RULE.into(),
                "  ? for shortcuts".into(),
            ]);
        }
        let mut text = rows.join("\n") + "\n";
        if !args.contains(&"-e") {
            text = text.replace("\x1b[2m", "").replace("\x1b[0m", "");
        }
        Ok((0, replace_ff(text.as_bytes())))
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

impl PaneSender for Fake {
    fn live(&self) -> bool {
        true
    }

    fn send(&self, args: &[&str]) -> Result<i32, SessionError> {
        self.record(args);
        let mut st = self.pane.borrow_mut();
        match args[3] {
            "-l" => {
                st["suggestion"] = json!("");
                let add = match st["echo"].as_str().unwrap() {
                    "drop" => String::new(),
                    "double" => args[4].repeat(2),
                    _ => args[4].to_owned(),
                };
                let now = st["input"].as_str().unwrap().to_owned() + &add;
                st["input"] = json!(now);
            }
            "Enter" => {
                let typed = st["input"].clone();
                st["sent"].as_array_mut().unwrap().push(typed);
                st["input"] = json!("");
            }
            _ => {}
        }
        Ok(0)
    }
}

/// A clock pinned at `now` that logs each sleep as the stub `sleep` does.
struct RecClock(f64, Calls);

impl Clock for RecClock {
    fn now_unix(&self) -> f64 {
        self.0
    }

    fn sleep(&self, d: Duration) {
        let secs = format!("{}", d.as_secs_f64());
        self.1.borrow_mut().push(vec!["sleep".to_owned(), secs]);
    }
}

struct Ran {
    stdout: String,
    stderr: String,
    code: i32,
    calls: Vec<Vec<String>>,
    sent: Value,
}

/// Runs `argv` on a fresh fake; `vars` is the environment.
fn run_port(
    argv: Vec<String>,
    vars: Vec<(String, String)>,
    now: f64,
    list: Option<Value>,
    pane: Value,
    home: &Path,
) -> Ran {
    let socket = vars
        .iter()
        .find(|(k, _)| k == "TMUX_SOCKET")
        .map(|(_, v)| v.clone());
    let env = move |k: &str| vars.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let calls: Calls = Rc::default();
    let fake = Fake {
        socket,
        calls: calls.clone(),
        list,
        pane: RefCell::new(pane),
    };
    let clock = RecClock(now, calls.clone());
    let stdin = || Ok(Vec::new());
    let out = run(
        &argv,
        &Deps {
            tmux: &fake,
            sender: &fake,
            clock: &clock,
            env: &env,
            checkout: None,
            home,
            stdin: &stdin,
        },
    );
    let sent = fake.pane.borrow()["sent"].clone();
    let calls = calls.borrow().clone();
    Ran {
        stdout: out.stdout,
        stderr: out.stderr,
        code: out.code,
        calls,
        sent,
    }
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap().to_owned())
        .collect()
}

fn env_of(case: &Value) -> Vec<(String, String)> {
    case["env"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_owned()))
        .collect()
}

/// Cases where the port adds its one stderr warning (#12289 ruling).
const WARNS: [&str; 5] = [
    "gov_live_tmux_fails",
    "gov_live_tmux_missing",
    "gov_state_corrupt",
    "gov_state_not_a_dict",
    "gov_commit_corrupt_state",
];

/// Checks the port's stderr against the script's: the same text with the
/// program renamed, one `<prog>: <error>` line for a traceback, or one
/// warning line where the port adds it.
fn stderr_matches(name: &str, prog: &str, me: &str, want: &str, got: &str) -> Result<(), String> {
    if want.starts_with("TRACEBACK") {
        return if got.starts_with(&format!("{me}: ")) && got.lines().count() == 1 {
            Ok(())
        } else {
            Err(format!("{name}: traceback line {got:?}"))
        };
    }
    if WARNS.contains(&name) {
        let ok = want.is_empty()
            && got.lines().count() == 1
            && got.starts_with(&format!("{me}: warning: "));
        return if ok {
            Ok(())
        } else {
            Err(format!("{name}: warning {got:?}"))
        };
    }
    let want = want.replace(prog, me);
    if want == got {
        Ok(())
    } else {
        Err(format!("{name}: stderr {got:?} want {want:?}"))
    }
}

/// Why: the governor's parity bar: decisions, the state file it writes,
/// `list-sessions` calls, argparse errors and exit codes, as the frozen
/// script at a pinned clock.
/// What: replays every `governor` golden case in a fresh directory.
/// Test: this test.
#[test]
fn governor_goldens_replay() {
    let doc = golden();
    let now = doc["now"].as_f64().unwrap();
    let mut failed = Vec::new();
    for case in doc["governor"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("inbox/effort-state.json");
        let ledger = dir.path().join("ledger.jsonl");
        let lines = strings(&case["ledger"]);
        if !lines.is_empty() {
            std::fs::write(&ledger, lines.join("\n") + "\n").unwrap();
        }
        if let Some(text) = case["state"].as_str() {
            std::fs::create_dir_all(state.parent().unwrap()).unwrap();
            std::fs::write(&state, text).unwrap();
        }
        let mut vars = env_of(case);
        vars.push(("EFFORT_STATE".into(), state.to_string_lossy().into_owned()));
        vars.push(("USAGE_LEDGER".into(), ledger.to_string_lossy().into_owned()));
        let mut argv = vec!["effort-governor".to_owned()];
        argv.extend(strings(&case["argv"]));
        let list = Some(case["tmux"].clone()).filter(|t| !t.is_null());
        let ran = run_port(argv, vars, now, list, json!({}), dir.path());
        let after = std::fs::read_to_string(&state).ok();
        let want_calls: Vec<Vec<String>> = serde_json::from_value(case["calls"].clone()).unwrap();
        let mut bad = Vec::new();
        if ran.stdout != case["stdout"].as_str().unwrap() {
            bad.push(format!("stdout {:?}", ran.stdout));
        }
        if i64::from(ran.code) != case["code"].as_i64().unwrap() {
            bad.push(format!("code {}", ran.code));
        }
        if ran.calls != want_calls {
            bad.push(format!("calls {:?}", ran.calls));
        }
        if after.as_deref() != case["state_after"].as_str() {
            bad.push(format!("state {after:?}"));
        }
        let want_err = case["stderr"].as_str().unwrap();
        if let Err(e) = stderr_matches(name, "effort-governor.py", ME_GOV, want_err, &ran.stderr) {
            bad.push(e);
        }
        if !bad.is_empty() {
            failed.push(format!("{name}: {}", bad.join("; ")));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// `json.load` of the state with each session's `at` as `<AT>`.
fn state_shape(path: &Path) -> Value {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Value::Null;
    };
    let mut v: Value = serde_json::from_str(&text).unwrap();
    if let Some(sess) = v.get_mut("sessions").and_then(Value::as_object_mut) {
        for e in sess.values_mut() {
            if let Some(at) = e.get_mut("at") {
                assert_eq!(at.as_str().unwrap(), "2026-10-11T05:00:00Z");
                *at = json!("<AT>");
            }
        }
    }
    v
}

/// Why: the gated send's parity bar: the same tmux calls and sleeps in the
/// same order, the keys that reached the pane, stdout, exit code and state.
/// What: replays every `send` golden case against a fake pane that echoes as
/// the stub did.
/// Test: this test.
#[test]
fn send_goldens_replay() {
    let doc = golden();
    let now = doc["now"].as_f64().unwrap();
    let me = "trusty-architect-session effort-send";
    let mut failed = Vec::new();
    for case in doc["send"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut state = dir.path().join("inbox/effort-state.json");
        if case["state_under_file"].as_bool().unwrap() {
            std::fs::write(dir.path().join("afile"), "x").unwrap();
            state = dir.path().join("afile/effort-state.json");
        } else if let Some(text) = case["state"].as_str() {
            std::fs::create_dir_all(state.parent().unwrap()).unwrap();
            std::fs::write(&state, text).unwrap();
        }
        let ledger = dir.path().join("ledger.jsonl");
        let lines = strings(&case["ledger"]);
        if !lines.is_empty() {
            std::fs::write(&ledger, lines.join("\n") + "\n").unwrap();
        }
        let mut vars = env_of(case);
        vars.push(("EFFORT_STATE".into(), state.to_string_lossy().into_owned()));
        vars.push(("USAGE_LEDGER".into(), ledger.to_string_lossy().into_owned()));
        let mut argv = vec!["effort-send".to_owned()];
        argv.extend(strings(&case["argv"]));
        let ran = run_port(argv, vars, now, None, case["pane"].clone(), dir.path());
        let want_calls: Vec<Vec<String>> = serde_json::from_value(case["calls"].clone()).unwrap();
        let mut bad = Vec::new();
        if ran.stdout != case["stdout"].as_str().unwrap() {
            bad.push(format!("stdout {:?}", ran.stdout));
        }
        if i64::from(ran.code) != case["code"].as_i64().unwrap() {
            bad.push(format!("code {}", ran.code));
        }
        if ran.calls != want_calls {
            bad.push(format!("calls {:?}", ran.calls));
        }
        if ran.sent != case["sent"] {
            bad.push(format!("sent {}", ran.sent));
        }
        if state_shape(&state) != case["state_after"] {
            bad.push(format!("state {}", state_shape(&state)));
        }
        let want_err = case["stderr"].as_str().unwrap();
        let err_ok = match name {
            // input-state.py's own traceback: the port's box read is empty.
            "send_non_utf8_pane" => ran.stderr.is_empty(),
            "send_commit_fails" => ran.stderr.starts_with(&format!("{ME_GOV}: [Errno 17] ")),
            _ => stderr_matches(
                name,
                "SCRIPTS/effort-send.sh: line 14",
                me,
                want_err,
                &ran.stderr,
            )
            .is_ok(),
        };
        if !err_ok {
            bad.push(format!("stderr {:?}", ran.stderr));
        }
        if !bad.is_empty() {
            failed.push(format!("{name}: {}", bad.join("; ")));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// Runs `turn-active` with `stdin`.
fn turn(stdin: Vec<u8>) -> (i32, String) {
    let env = |_: &str| None;
    let calls: Calls = Rc::default();
    let fake = Fake {
        socket: None,
        calls: calls.clone(),
        list: None,
        pane: RefCell::new(json!({})),
    };
    let input = move || Ok(stdin.clone());
    let home = tempfile::tempdir().unwrap();
    let out = run(
        &["turn-active".to_owned()],
        &Deps {
            tmux: &fake,
            sender: &fake,
            clock: &RecClock(0.0, calls.clone()),
            env: &env,
            checkout: None,
            home: home.path(),
            stdin: &input,
        },
    );
    assert!(calls.borrow().is_empty(), "turn-active made a tmux call");
    (out.code, out.stderr)
}

/// Why: #12289 ruling: the frozen `turn-active.py` exited 3
/// (`KeyError: 'turn_active'`) on every capture; the port computes the
/// reading its docstring describes (running 0, idle 10).
/// What: each golden case records the script's fault; the port's code is
/// the intended one, and a stdin that is not UTF-8 stays exit 3 with the
/// script's own message.
/// Test: this test.
#[test]
fn turn_active_ports_the_intended_reading() {
    let doc = golden();
    let intended = [
        ("turn_spinner", 0),
        ("turn_idle", 10),
        ("turn_esc_to_interrupt", 0),
        ("turn_background_agents_only", 10),
        ("turn_no_box", 10),
        ("turn_empty_stdin", 10),
        ("turn_non_utf8_stdin", 3),
    ];
    let cases = doc["turn"].as_array().unwrap();
    assert_eq!(cases.len(), intended.len());
    for (case, (name, want)) in cases.iter().zip(intended) {
        assert_eq!(case["name"], name);
        assert_eq!(case["code"], 3, "{name}: the script's recorded fault");
        let hex = case["stdin_hex"].as_str().unwrap();
        let stdin: Vec<u8> = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect();
        let (code, stderr) = turn(stdin);
        assert_eq!(code, want, "{name}");
        if want == 3 {
            assert_eq!(stderr, case["stderr"].as_str().unwrap(), "{name}");
        } else {
            assert!(
                case["stderr"]
                    .as_str()
                    .unwrap()
                    .contains("KeyError: 'turn_active'"),
                "{name}"
            );
            assert!(stderr.is_empty(), "{name}: {stderr}");
        }
    }
}

fn set_mtime(p: &Path, t: f64) {
    let when = UNIX_EPOCH + Duration::from_secs_f64(t);
    let f = std::fs::File::options().read(true).open(p).unwrap();
    f.set_modified(when).unwrap();
}

/// Runs `architect-idle` with `args` at `now`, `checkout`/`home` for the
/// default transcript directory.
fn idle(
    args: Vec<String>,
    now: f64,
    checkout: Option<&Path>,
    home: &Path,
) -> (String, String, i32) {
    let env = |_: &str| None;
    let calls: Calls = Rc::default();
    let fake = Fake {
        socket: None,
        calls: calls.clone(),
        list: None,
        pane: RefCell::new(json!({})),
    };
    let stdin = || Ok(Vec::new());
    let mut argv = vec!["architect-idle".to_owned()];
    argv.extend(args);
    let out = run(
        &argv,
        &Deps {
            tmux: &fake,
            sender: &fake,
            clock: &RecClock(now, calls.clone()),
            env: &env,
            checkout,
            home,
            stdin: &stdin,
        },
    );
    (out.stdout, out.stderr, out.code)
}

/// Why: `check(path, now)`'s parity bar: the age rule (`.0f` rounding
/// included), the 64 KB tail and the record rules.
/// What: writes each golden body with mtime 1790000000 and runs the verb at
/// mtime + age.
/// Test: this test.
#[test]
fn idle_check_goldens_replay() {
    let doc = golden();
    let mut failed = Vec::new();
    for case in doc["check"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("s.jsonl");
        std::fs::write(&p, case["body"].as_str().unwrap()).unwrap();
        let mt = 1_790_000_000.0;
        set_mtime(&p, mt);
        let now = mt + case["age"].as_f64().unwrap();
        let (out, err, code) = idle(
            vec![p.to_string_lossy().into_owned()],
            now,
            None,
            dir.path(),
        );
        let ok = if case["crash"].is_null() {
            out == format!("{} (s.jsonl)\n", case["why"].as_str().unwrap()) && err.is_empty()
        } else {
            out.is_empty() && err.starts_with("trusty-architect-session architect-idle: ")
        };
        if !ok || i64::from(code) != case["code"].as_i64().unwrap() {
            failed.push(format!("{name}: {out:?} {err:?} {code}"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// Why: the command line's parity bar: an explicit path, the newest
/// transcript of the checkout's transcript directory, and the misses.
/// What: replays every `cli` golden case; the default directory is
/// `self-ctx.py`'s for a checkout under a temporary home.
/// Test: this test.
#[test]
fn idle_cli_goldens_replay() {
    let doc = golden();
    let mut failed = Vec::new();
    for case in doc["cli"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let home = tempfile::tempdir().unwrap();
        let checkout = home.path().join("arch");
        let proj =
            trusty_architect::self_ctx::default_dir(home.path(), &checkout.to_string_lossy());
        let base = if case["in_proj"].as_bool().unwrap() {
            proj
        } else {
            home.path().join("work")
        };
        let files = case["files"].as_object().unwrap();
        if !files.is_empty() || case["in_proj"].as_bool().unwrap() {
            std::fs::create_dir_all(&base).unwrap();
        }
        for (f, v) in files {
            let p = base.join(f.trim_end_matches('/'));
            if f.ends_with('/') {
                std::fs::create_dir_all(&p).unwrap();
            } else {
                std::fs::write(&p, v[0].as_str().unwrap()).unwrap();
            }
            set_mtime(&p, v[1].as_f64().unwrap());
        }
        let argv = strings(&case["argv"]);
        let mut args: Vec<String> = argv
            .iter()
            .take(1)
            .map(|a| base.join(a).to_string_lossy().into_owned())
            .collect();
        args.extend(argv.iter().skip(1).cloned());
        let (out, err, code) = idle(args, 1_700_000_000.0, Some(&checkout), home.path());
        let root = base.to_string_lossy();
        let want_out = case["stdout"].as_str().unwrap().replace("ROOT", &root);
        let want_err = case["stderr"].as_str().unwrap();
        let err_ok = if want_err.starts_with("TRACEBACK") {
            err.starts_with("trusty-architect-session architect-idle: [Errno 2] ")
        } else {
            err == want_err
        };
        if out != want_out || !err_ok || i64::from(code) != case["code"].as_i64().unwrap() {
            failed.push(format!("{name}: {out:?} {err:?} {code}"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}
