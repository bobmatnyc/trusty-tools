//! #12289 W3a-2: the control goldens replay against the port.
//!
//! `fixtures/session/gen.py control` ran the frozen `session-relaunch.sh`,
//! `self-clear.sh` and `fleet-restart.sh` (with the frozen `rc-lib.sh` and
//! `input-state.py`) against stub tmux, sleep, tm, ps and pgrep, and stub
//! `relaunch_brief.py`, `datg.py`, `architect-idle.py` and `turn-active.py`.
//! The port runs each case through one fake that answers as those stubs
//! do, and must make the same calls in the same order, write the same log,
//! print the same stdout and stderr, exit with the same code, and leave the
//! same lock and marker files. `source` names the freeze commit and blobs.
//! #12433: the relaunch cases ran the bundled `session-relaunch.sh`,
//! `rc-lib.sh` and `architect_config.py` (`bundled_source`); the port reads
//! the owner through `relaunch_owner`, as the script reads the case's config.
//! #14264: the port also reads the box after each command it submits
//! (`enter_reread`).

mod enter_reread;
mod golden_source;

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};
use trusty_architect::Clock;
use trusty_architect::session::control::{ControlDeps, relaunch_owner, run};
use trusty_architect::session::host::Host;
use trusty_architect::session::{FleetControl, PaneSender, SessionError, SessionTmux};

const RULE: &str = "────────────────────────────────────────";
const RCDLG: [&str; 3] = ["Remote Control", "Disconnect this session", "Show QR code"];
const LIVE_PID: &str = "777001";
const DEAD_PID: &str = "777002";

fn golden() -> Value {
    let p =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/session/golden_control.json");
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

/// One fake for every seam, answering as `gen.py`'s control stubs do.
struct Fake {
    st: RefCell<Value>,
    calls: RefCell<Vec<Vec<String>>>,
    now: f64,
}

fn s(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_owned()
}

fn strip_sgr(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(i) = rest.find("\x1b[") {
        out.push_str(&rest[..i]);
        let tail = &rest[i + 2..];
        let n = tail
            .bytes()
            .take_while(|b| b.is_ascii_digit() || *b == b';')
            .count();
        if tail.as_bytes().get(n) == Some(&b'm') {
            rest = &tail[n + 1..];
        } else {
            out.push_str("\x1b[");
            rest = tail;
        }
    }
    out + rest
}

impl Fake {
    fn record(&self, argv: Vec<String>) {
        self.calls.borrow_mut().push(argv);
    }

    fn screen(p: &Value) -> String {
        let mut rows: Vec<String> = serde_json::from_value(p["lines"].clone()).unwrap();
        if s(&p["cmd"]) == "zsh" {
            rows.push("user@host ~ % ".into());
        } else if p["dialog"].as_bool().unwrap() {
            rows.extend([
                "Background work is running".into(),
                "  ❯ 1. Exit and stop tasks".into(),
                "    2. Cancel".into(),
            ]);
        } else {
            let (input, sugg) = (s(&p["input"]), s(&p["sugg"]));
            let boxed = if !input.is_empty() {
                input
            } else if !sugg.is_empty() {
                format!("\x1b[2m{sugg}\x1b[0m")
            } else {
                String::new()
            };
            let rc = if p["rc_on"].as_bool().unwrap() {
                " · /rc"
            } else {
                ""
            };
            rows.extend([
                RULE.into(),
                format!("❯ {boxed}"),
                RULE.into(),
                format!("  ? for shortcuts{rc}"),
            ]);
        }
        rows.join("\n") + "\n"
    }

    /// The stub tmux: records `args` and answers `(exit code, stdout)`.
    fn tmux(&self, args: &[&str]) -> (i32, String) {
        self.record(args.iter().map(|a| (*a).to_owned()).collect());
        let a: &[&str] = if args.first() == Some(&"-S") {
            &args[2..]
        } else {
            args
        };
        let mut st = self.st.borrow_mut();
        let target = a.iter().position(|x| *x == "-t").map(|i| {
            a[i + 1]
                .trim_start_matches('=')
                .trim_end_matches(':')
                .to_owned()
        });
        let has = |st: &Value| {
            target
                .as_ref()
                .is_some_and(|t| st["panes"].get(t).is_some())
        };
        match a[0] {
            "list-sessions" => {
                let list = st["list"].as_array_mut().unwrap();
                let ans = if list.len() == 1 {
                    list[0].clone()
                } else {
                    list.remove(0)
                };
                (ans["exit"].as_i64().unwrap() as i32, s(&ans["out"]))
            }
            "kill-server" => (st["kill_exit"].as_i64().unwrap() as i32, String::new()),
            "display" | "display-message" => {
                let fmt = *a.last().unwrap();
                match fmt {
                    "#{socket_path}" => (0, s(&st["socket_path"])),
                    "#{pid}" => (0, format!("{}\n", s(&st["pid"]))),
                    _ if !has(&st) => (1, String::new()),
                    "#{pane_current_command}" => {
                        (0, format!("{}\n", s(&st["panes"][target.unwrap()]["cmd"])))
                    }
                    "#{pane_pid}" => (
                        0,
                        format!("{}\n", s(&st["panes"][target.unwrap()]["pane_pid"])),
                    ),
                    _ => (0, String::new()),
                }
            }
            "capture-pane" => {
                if !has(&st) {
                    return (1, String::new());
                }
                let p = &st["panes"][target.unwrap()];
                if p["fail"].as_bool().unwrap() {
                    return (1, String::new());
                }
                let text = Self::screen(p);
                (
                    0,
                    if a.contains(&"-e") {
                        text
                    } else {
                        strip_sgr(&text)
                    },
                )
            }
            "send-keys" => {
                if !has(&st) {
                    return (1, String::new());
                }
                let i = a.iter().position(|x| *x == "-t").unwrap();
                let k = &a[i + 2..];
                let p = &mut st["panes"][target.unwrap()];
                Self::keys(p, k);
                (0, String::new())
            }
            _ => (0, String::new()),
        }
    }

    fn keys(p: &mut Value, k: &[&str]) {
        let starts = |p: &Value, key: &str, text: &str| {
            p[key]
                .as_array()
                .unwrap()
                .iter()
                .any(|x| text.starts_with(x.as_str().unwrap()))
        };
        let push_lines = |p: &mut Value, add: &[&str]| {
            let arr = p["lines"].as_array_mut().unwrap();
            arr.extend(add.iter().map(|l| json!(l)));
        };
        match k[0] {
            "-l" => {
                let text = k[1];
                if starts(p, "mangle", text) {
                    p["input"] = json!(s(&p["input"]) + "X" + text);
                    p["sugg"] = json!("");
                } else if !starts(p, "drop", text) {
                    p["input"] = json!(s(&p["input"]) + text);
                    p["sugg"] = json!("");
                }
            }
            "C-u" => {
                if !p["cu_ignored"].as_bool().unwrap() {
                    p["input"] = json!("");
                }
            }
            "Escape" => {
                let kept: Vec<Value> = p["lines"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|l| !RCDLG.contains(&l.as_str().unwrap()))
                    .cloned()
                    .collect();
                p["lines"] = Value::Array(kept);
            }
            "Enter" => {
                if p["dialog"].as_bool().unwrap() {
                    p["dialog"] = json!(false);
                    p["cmd"] = json!("zsh");
                    p["lines"] = json!(["Stopped."]);
                    return;
                }
                let line = s(&p["input"]);
                p["input"] = json!("");
                p["sent"].as_array_mut().unwrap().push(json!(line));
                if line == "/exit" {
                    match s(&p["on_exit"]).as_str() {
                        "zsh" => {
                            p["cmd"] = json!("zsh");
                            p["lines"] = json!(["Bye."]);
                        }
                        "dialog" => p["dialog"] = json!(true),
                        _ => {}
                    }
                } else if line == "tm" && s(&p["cmd"]) == "zsh" {
                    if s(&p["on_tm"]) == "claude" {
                        p["cmd"] = json!("claude");
                        p["lines"] = json!(["Claude Code v9", "Restored."]);
                    } else {
                        push_lines(p, &["tm: starting"]);
                    }
                } else if line == "/clear" {
                    p["lines"] = json!(["(no content)"]);
                } else if line.starts_with("/remote-control") {
                    match s(&p["rc"]).as_str() {
                        "url" => {
                            push_lines(
                                p,
                                &["Remote Control: https://claude.ai/code/session_NEW01"],
                            );
                            p["rc_on"] = json!(true);
                        }
                        "dialog" => push_lines(p, &RCDLG),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    fn pop(&self, key: &str) -> i32 {
        let mut st = self.st.borrow_mut();
        let seq = st[key].as_array_mut().unwrap();
        let v = if seq.len() == 1 {
            seq[0].clone()
        } else {
            seq.remove(0)
        };
        v.as_i64().unwrap() as i32
    }
}

impl SessionTmux for Fake {
    fn read(&self, args: &[&str]) -> Result<(i32, Vec<u8>), SessionError> {
        let (code, out) = self.tmux(args);
        Ok((code, out.into_bytes()))
    }
}

impl PaneSender for Fake {
    fn live(&self) -> bool {
        true
    }

    fn send(&self, args: &[&str]) -> Result<i32, SessionError> {
        Ok(self.tmux(args).0)
    }
}

impl FleetControl for Fake {
    fn live(&self) -> bool {
        true
    }

    fn kill_server(&self, socket: &str) -> Result<i32, SessionError> {
        Ok(self.tmux(&["-S", socket, "kill-server"]).0)
    }

    fn resume(&self, session: &str) -> Result<String, SessionError> {
        self.record(
            ["tm", "sessions", "resume", session]
                .map(str::to_owned)
                .to_vec(),
        );
        Ok(s(&self.st.borrow()["tm_out"]).replace("{s}", session))
    }
}

impl Host for Fake {
    fn pid(&self) -> u32 {
        777_003
    }

    fn alive(&self, pid: &str) -> bool {
        pid == LIVE_PID
    }

    fn python(&self, script: &Path, args: &[&str]) -> Result<(i32, String, String), String> {
        let name = script.file_name().unwrap().to_string_lossy().into_owned();
        let mut argv = vec!["py".to_owned(), name.clone()];
        argv.extend(args.iter().map(|a| (*a).to_owned()));
        self.record(argv);
        assert_eq!(name, "relaunch_brief.py");
        let st = self.st.borrow();
        if args[0] == "sync" {
            return Ok((
                st["sync"].as_i64().unwrap() as i32,
                String::new(),
                String::new(),
            ));
        }
        let out = match s(&st["render"]).as_str() {
            "echo" => format!("Resume via {}", args[1..].join(" ")),
            "long" => (0..90)
                .map(|i| format!("step{i:03}"))
                .collect::<Vec<_>>()
                .join(" "),
            _ => String::new(),
        };
        Ok((0, out, String::new()))
    }

    fn datg(&self, args: &[&str]) -> (i32, String) {
        let mut argv = vec!["py".to_owned(), "datg.py".to_owned()];
        argv.extend(args.iter().map(|a| (*a).to_owned()));
        self.record(argv);
        let st = self.st.borrow();
        if args.last() == Some(&"fresh") {
            return (st["fresh"].as_i64().unwrap() as i32, String::new());
        }
        (
            st["digest"][0].as_i64().unwrap() as i32,
            s(&st["digest"][1]),
        )
    }

    fn architect_idle(&self) -> i32 {
        self.record(vec!["py".into(), "architect-idle.py".into()]);
        self.pop("idle")
    }

    fn turn_active(&self, _capture: &str) -> i32 {
        self.record(vec!["py".into(), "turn-active.py".into()]);
        self.pop("turn")
    }

    fn ps_pri(&self, pid: &str) -> String {
        self.record(["ps", "-o", "pri=", "-p", pid].map(str::to_owned).to_vec());
        if pid.is_empty() {
            String::new()
        } else {
            "  31".to_owned()
        }
    }

    fn pgrep_first(&self, pattern: &str) -> String {
        self.record(["pgrep", "-f", pattern].map(str::to_owned).to_vec());
        "4242".to_owned()
    }

    fn uid(&self) -> u32 {
        501
    }
}

impl Clock for Fake {
    fn now_unix(&self) -> f64 {
        self.now
    }

    fn sleep(&self, d: Duration) {
        self.record(vec!["sleep".into(), format!("{}", d.as_secs_f64())]);
    }
}

/// `gen.py`'s `lay`: the case's files under `root`.
fn lay(root: &Path, files: &Value) {
    for f in files.as_array().unwrap() {
        let f = f.as_str().unwrap();
        let (path, body) = f.split_once('=').unwrap_or((f, ""));
        let full = root.join(path);
        if path.ends_with('/') {
            std::fs::create_dir_all(&full).unwrap();
            continue;
        }
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        let body = body.replace("<LIVE>", LIVE_PID).replace("<DEAD>", DEAD_PID);
        std::fs::write(
            &full,
            if body.is_empty() {
                "{}".to_owned()
            } else {
                body
            },
        )
        .unwrap();
    }
}

/// Departures whose stderr differs from the script's (#12289).
fn stderr_ok(name: &str, want: &str, got: &str) -> bool {
    match name {
        // Bash's unbound-variable error is a usage line.
        "rel_missing_session" => {
            got == "trusty-architect-session session-relaunch: the <session> argument is missing\n"
        }
        _ => want == got,
    }
}

fn replay(section: &str, verb: &str) {
    let doc = golden();
    let now = doc["now"].as_f64().unwrap();
    let mut failed = Vec::new();
    for case in doc[section].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let root: PathBuf = dir.path().canonicalize().unwrap();
        let rs = root.to_string_lossy().into_owned();
        lay(&root, &case["files"]);
        let sub = |v: &Value| s(v).replace("ROOT", &rs);
        let vars: Vec<(String, String)> = case["env"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), sub(v)))
            .collect();
        let env = |k: &str| vars.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        // gen.py ran each case with HOME at its root.
        let owner_env = |k: &str| {
            if k == "HOME" {
                Some(rs.clone())
            } else {
                env(k)
            }
        };
        let owner = || relaunch_owner(Some(&root), &owner_env);
        let fake = Fake {
            st: RefCell::new(case["state"].clone()),
            calls: RefCell::default(),
            now,
        };
        let mut argv = vec![verb.to_owned()];
        argv.extend(case["argv"].as_array().unwrap().iter().map(sub));
        let out = run(
            &argv,
            &ControlDeps {
                tmux: &fake,
                sender: &fake,
                fleet: &fake,
                host: &fake,
                clock: &fake,
                env: &env,
                checkout: Some(&root),
                owner: &owner,
            },
        );
        let n = |t: &str| t.replace(&rs, "ROOT").replace(LIVE_PID, "PID");
        let calls: Vec<Vec<String>> = fake
            .calls
            .borrow()
            .iter()
            .map(|c| c.iter().map(|a| n(a)).collect())
            .collect();
        let mut want_calls: Vec<Vec<String>> =
            serde_json::from_value(case["calls"].clone()).unwrap();
        // #14264: relaunch and fleet submit through `send_cmd`, self-clear does not.
        if section != "self_clear" {
            want_calls = enter_reread::with_reread(&want_calls);
        }
        let mut errs = Vec::new();
        if calls != want_calls {
            let at = calls
                .iter()
                .zip(&want_calls)
                .position(|(a, b)| a != b)
                .unwrap_or(calls.len().min(want_calls.len()));
            errs.push(format!(
                "calls differ at {at}: got {:?} want {:?} (len {} vs {})",
                calls.get(at),
                want_calls.get(at),
                calls.len(),
                want_calls.len()
            ));
        }
        if out.code != case["code"].as_i64().unwrap() as i32 {
            errs.push(format!("code {} want {}", out.code, case["code"]));
        }
        if n(&out.stdout) != s(&case["stdout"]) {
            errs.push(format!(
                "stdout {:?} want {:?}",
                n(&out.stdout),
                case["stdout"]
            ));
        }
        if !stderr_ok(name, &s(&case["stderr"]), &n(&out.stderr)) {
            errs.push(format!(
                "stderr {:?} want {:?}",
                n(&out.stderr),
                case["stderr"]
            ));
        }
        for (rel, want) in case["logs"].as_object().unwrap() {
            let got = std::fs::read_to_string(root.join(rel)).unwrap_or_default();
            if n(&got) != s(want) {
                errs.push(format!("log {rel}: {:?} want {want:?}", n(&got)));
            }
        }
        for (rel, want) in case["exists"].as_object().unwrap() {
            if root.join(rel).exists() != want.as_bool().unwrap() {
                errs.push(format!("{rel} exists != {want}"));
            }
        }
        let st = fake.st.borrow();
        for (pane, want) in case["sent"].as_object().unwrap() {
            let got: Vec<String> = st["panes"][pane]["sent"]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| n(&s(x)))
                .collect();
            if json!(got) != *want {
                errs.push(format!("{pane} sent {got:?} want {want}"));
            }
        }
        if !errs.is_empty() {
            failed.push(format!("{name}: {}", errs.join("; ")));
        }
    }
    assert!(
        failed.is_empty(),
        "{} cases differ:\n{}",
        failed.len(),
        failed.join("\n")
    );
}

/// Why: the relaunch parity bar: every step, log line and key in order.
/// What: replays every `relaunch` golden case.
/// Test: this test.
#[test]
fn relaunch_goldens_replay() {
    replay("relaunch", "session-relaunch");
}

/// Why: the self-clear parity bar, the lock and the marker included.
/// What: replays every `self_clear` golden case.
/// Test: this test.
#[test]
fn self_clear_goldens_replay() {
    replay("self_clear", "self-clear");
}

/// Why: the fleet-restart parity bar, the unlisted-session guard included.
/// What: replays every `fleet` golden case.
/// Test: this test.
#[test]
fn fleet_goldens_replay() {
    replay("fleet", "fleet-restart");
}

/// Why: a golden is parity evidence only against the scripts it came from.
/// What: `golden_control.json` names the repo (no path), the freeze sha,
/// and a blob id for every script that ran and every one it stubbed.
/// Test: this test.
#[test]
fn the_control_golden_records_its_source() {
    let doc = golden();
    // #12433: the relaunch scripts are the bundled copy's.
    assert_eq!(
        golden_source::bundled_source_problems(&doc),
        Vec::<String>::new()
    );
    for n in ["session-relaunch.sh", "rc-lib.sh", "architect_config.py"] {
        assert!(
            doc["bundled_source"]["scripts"][n].is_string(),
            "{n} has no bundled source"
        );
    }
    let src = &doc["source"];
    assert_eq!(src["sha"].as_str().unwrap().len(), 40);
    assert!(!s(&src["repo"]).contains('/'));
    for (group, names) in [
        (
            "scripts",
            &[
                "session-relaunch.sh",
                "self-clear.sh",
                "fleet-restart.sh",
                "rc-lib.sh",
                "input-state.py",
            ][..],
        ),
        (
            "stubbed",
            &[
                "relaunch_brief.py",
                "datg.py",
                "architect-idle.py",
                "turn-active.py",
            ][..],
        ),
    ] {
        for n in names {
            let e = &src[group][format!("scripts/{n}")];
            assert_eq!(e["sha"], src["sha"], "{n}");
            assert_eq!(e["blob"].as_str().map(str::len), Some(40), "{n}");
        }
    }
}

/// `fleet` seams whose `kill-server` also closes the reader of the
/// `restart.log` FIFO, so every later log write fails (EPIPE).
struct KillBreaksLog<'a> {
    fake: &'a Fake,
    reader: std::sync::mpsc::Receiver<std::fs::File>,
}

impl FleetControl for KillBreaksLog<'_> {
    fn live(&self) -> bool {
        true
    }

    fn kill_server(&self, socket: &str) -> Result<i32, SessionError> {
        drop(self.reader.recv().unwrap());
        self.fake.kill_server(socket)
    }

    fn resume(&self, session: &str) -> Result<String, SessionError> {
        self.fake.resume(session)
    }
}

/// Why: after `kill-server` the script logs with `>>`, which never stops
/// it, so a lost `restart.log` must not strand the killed sessions (#12289).
/// What: replays `fl_ok` with `restart.log` a FIFO whose reader closes at
/// the kill: every call after it still runs, both panes get
/// `/tm-session-resume`, stderr carries one warning, and the exit is 1 (the
/// script's status is its last `log`).
/// Test: this test.
#[test]
fn fleet_resumes_after_the_kill_when_the_log_fails() {
    let doc = golden();
    let case = doc["fleet"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "fl_ok")
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let fifo = root.join("inbox/restart.log");
    std::fs::create_dir_all(root.join("inbox")).unwrap();
    let c_path = std::ffi::CString::new(fifo.to_string_lossy().as_bytes()).unwrap();
    // SAFETY: `c_path` is a valid NUL-terminated path that outlives the call.
    let made = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
    assert_eq!(made, 0, "mkfifo {}", fifo.display());
    let (tx, rx) = std::sync::mpsc::channel();
    let path = fifo.clone();
    std::thread::spawn(move || tx.send(std::fs::File::open(path).unwrap()).unwrap());
    let fake = Fake {
        st: RefCell::new(case["state"].clone()),
        calls: RefCell::default(),
        now: doc["now"].as_f64().unwrap(),
    };
    let fleet = KillBreaksLog {
        fake: &fake,
        reader: rx,
    };
    let env = |k: &str| (k == "TMUX_SOCKET").then(|| "/tmp/fleet-fixture.sock".to_owned());
    let argv: Vec<String> = ["fleet-restart", "tm-a", "tm-b"]
        .map(str::to_owned)
        .to_vec();
    let out = run(
        &argv,
        &ControlDeps {
            tmux: &fake,
            sender: &fake,
            fleet: &fleet,
            host: &fake,
            clock: &fake,
            env: &env,
            checkout: Some(&root),
            owner: &|| Err("unused".to_owned()),
        },
    );
    let want: Vec<Vec<String>> = serde_json::from_value(case["calls"].clone()).unwrap();
    assert_eq!(*fake.calls.borrow(), want);
    let st = fake.st.borrow();
    for pane in ["tm-a", "tm-b"] {
        assert_eq!(st["panes"][pane]["sent"], json!(["/tm-session-resume"]));
    }
    assert_eq!((out.stdout.as_str(), out.code), ("", 1));
    assert_eq!(out.stderr.lines().count(), 1, "{}", out.stderr);
    assert!(
        out.stderr
            .starts_with("trusty-architect-session fleet-restart: warning: cannot write "),
        "{}",
        out.stderr
    );
}
