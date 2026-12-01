//! #12289 AC1: the session send path stays dry until the Architect clears a
//! live sender.
//!
//! The binary wires `DryRunSender`; `effort-send` then prints what it would
//! send and commits nothing. No session test reaches a real tmux: the
//! source scan below fails if one constructs the real tmux runner.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use trusty_architect::Clock;
use trusty_architect::session::cli::{Deps, run};
use trusty_architect::session::{DryRunSender, SessionError, SessionTmux};

const BIN: &str = env!("CARGO_BIN_EXE_trusty-architect-session");
const RULE: &str = "────────────────────────────────────────";

/// An idle pane that records each read.
struct IdlePane(RefCell<Vec<String>>);

impl SessionTmux for IdlePane {
    fn read(&self, args: &[&str]) -> Result<(i32, Vec<u8>), SessionError> {
        self.0.borrow_mut().push(args.join(" "));
        let screen = format!("Done.\n{RULE}\n❯ \n{RULE}\n  ? for shortcuts\n");
        Ok((0, screen.into_bytes()))
    }
}

struct Still;

impl Clock for Still {
    fn now_unix(&self) -> f64 {
        1_791_694_800.0
    }

    fn sleep(&self, _: Duration) {
        panic!("a dry run never waits for an echo");
    }
}

/// Why: AC1: with the dry-run sender every gate still runs, no key is
/// sent, and the state is not committed.
/// What: an idle pane passes both gates; the verb prints the two calls it
/// would make on stderr, a `SKIP dry run` line, exits 1, writes no state.
/// Test: this test.
#[test]
fn dry_run_prints_what_it_would_send_and_commits_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("effort-state.json");
    let vars = [
        ("EFFORT_STATE", state.to_string_lossy().into_owned()),
        (
            "USAGE_LEDGER",
            dir.path().join("l.jsonl").to_string_lossy().into_owned(),
        ),
    ];
    let env = |k: &str| vars.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone());
    let pane = IdlePane(RefCell::default());
    let stdin = || Ok(Vec::new());
    let argv: Vec<String> = ["effort-send", "tm-a", "low"].map(str::to_owned).to_vec();
    let out = run(
        &argv,
        &Deps {
            tmux: &pane,
            sender: &DryRunSender,
            clock: &Still,
            env: &env,
            checkout: None,
            home: dir.path(),
            stdin: &stdin,
        },
    );
    assert_eq!(out.stdout, "tm-a SKIP dry run: /effort low not sent\n");
    assert_eq!(
        out.stderr,
        "would send: tmux send-keys -t =tm-a: -l /effort low\n\
         would send: tmux send-keys -t =tm-a: Enter\n"
    );
    assert_eq!(out.code, 1);
    assert_eq!(
        *pane.0.borrow(),
        [
            "capture-pane -t =tm-a: -p -e",
            "capture-pane -t =tm-a: -p -J"
        ]
    );
    assert!(!state.exists());
}

fn crate_file(rel: &str) -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(rel)).unwrap()
}

/// Why: AC1: the binary must send no keys until the Architect clears it.
/// What: the binary's entry point hands `DryRunSender` to the verbs, and
/// `DryRunSender` is the only `PaneSender` in the library.
/// Test: this test.
#[test]
fn the_binary_wires_the_dry_run_sender() {
    let cli = crate_file("src/session/cli.rs");
    let entry = format!("pub fn {}", real_runners()[3]);
    let live = &cli[cli.find(&entry).unwrap()..];
    assert!(
        live.contains("sender: &DryRunSender,"),
        "{entry} must wire DryRunSender"
    );
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/session");
    let mut impls = Vec::new();
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        let text = std::fs::read_to_string(&p).unwrap();
        impls.extend(text.matches("impl PaneSender for ").map(|_| p.clone()));
    }
    assert_eq!(impls.len(), 1, "one PaneSender in src/session: {impls:?}");
    assert!(crate_file("src/session/mod.rs").contains("impl PaneSender for DryRunSender"));
}

/// The real tmux runners' names, spelled so this file holds none of them.
fn real_runners() -> [String; 4] {
    [
        ["Tmux", "Cli"],
        ["Live", "Reads"],
        ["System", "Tmux"],
        ["run_", "live"],
    ]
    .map(|p| p.concat())
}

/// Why: AC1: no session test may build the real tmux runner, so none can
/// reach a live pane or a real tmux socket.
/// What: scans every `tests/session_*.rs` file (this one included) and the
/// session sources' test modules for the real runners' names.
/// Test: this test.
#[test]
fn no_session_test_constructs_the_real_tmux() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files: Vec<(PathBuf, String)> = Vec::new();
    for e in std::fs::read_dir(root.join("tests")).unwrap() {
        let p = e.unwrap().path();
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        if name.starts_with("session_") && name.ends_with(".rs") {
            let text = std::fs::read_to_string(&p).unwrap();
            files.push((p, text));
        }
    }
    for e in std::fs::read_dir(root.join("src/session")).unwrap() {
        let p = e.unwrap().path();
        let text = std::fs::read_to_string(&p).unwrap();
        if let Some(i) = text.find("#[cfg(test)]") {
            files.push((p, text[i..].to_owned()));
        }
    }
    assert!(files.len() >= 3, "scan found {files:?}");
    for (p, text) in &files {
        for name in real_runners() {
            assert!(!text.contains(&name), "{}: names {name}", p.display());
        }
    }
}

fn bin(args: &[&str], dir: &Path, stdin: &[u8]) -> (String, String, i32) {
    let mut child = Command::new(BIN)
        .args(args)
        .current_dir(dir)
        .env_clear()
        .env("HOME", dir)
        .env("EFFORT_STATE", dir.join("effort-state.json"))
        .env("USAGE_LEDGER", dir.join("ledger.jsonl"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    child.stdin.take().unwrap().write_all(stdin).unwrap();
    let out = child.wait_with_output().unwrap();
    let text = |b: Vec<u8>| String::from_utf8(b).unwrap();
    (
        text(out.stdout),
        text(out.stderr),
        out.status.code().unwrap(),
    )
}

/// Why: the binary runs each verb end to end; only the verbs that make no
/// tmux call are run here, so no test reaches a real tmux server.
/// What: `turn-active` on a spinner, `architect-idle` on a fresh file,
/// `effort-governor --sessions`, `effort-send` with a bad level, a bad verb.
/// Test: this test.
#[test]
fn the_binary_runs_the_verbs_that_need_no_tmux() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let spinner = format!("✶ Thinking… (3s · ↓ 10 tokens)\n{RULE}\n❯ \n{RULE}\n");
    assert_eq!(bin(&["turn-active"], d, spinner.as_bytes()).2, 0);
    assert_eq!(bin(&["turn-active"], d, b"plain\n").2, 10);
    // The binary runs on the system clock: a fresh row, so it is not stale.
    let ts = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ");
    let row = format!(
        r#"{{"ts": "{ts}", "account": "acct-one@example.invalid", "pctwk": 96, "resetwk": "2099-01-05T15:00:00Z"}}"#
    );
    std::fs::write(d.join("ledger.jsonl"), format!("{row}\n")).unwrap();
    let (out, err, code) = bin(&["effort-governor", "--sessions", "tm-b,tm-a"], d, b"");
    assert_eq!(
        out,
        "tm-a low acct-one@example.invalid at 96%\ntm-b low acct-one@example.invalid at 96%\n"
    );
    assert_eq!((err.as_str(), code), ("", 0));
    let (out, _, code) = bin(&["effort-send", "tm-a", "high"], d, b"");
    assert_eq!((out.as_str(), code), ("tm-a SKIP bad level high\n", 1));
    std::fs::write(d.join("t.jsonl"), "{\"type\": \"system\"}\n").unwrap();
    // Just written: under MIN_AGE, so busy whatever the tail says.
    let (out, _, code) = bin(&["architect-idle", "t.jsonl"], d, b"");
    assert!(
        out.starts_with("busy: transcript written ") && out.ends_with("s ago (t.jsonl)\n"),
        "{out}"
    );
    assert_eq!(code, 1);
    assert_eq!(bin(&["nope"], d, b"").2, 2);
    assert!(!d.join("effort-state.json").exists());
}
