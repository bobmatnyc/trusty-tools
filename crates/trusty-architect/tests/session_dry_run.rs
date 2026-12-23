//! #12289 AC1: the session send path stays dry until the Architect clears a
//! live sender.
//!
//! The binary wires `DryRunSender`; `effort-send` then prints what it would
//! send and commits nothing. No session test reaches a real tmux: the
//! source scan below fails if a test builds the real tmux runner or a pane
//! sender. The ruled corrupt-state overwrite is pinned here too.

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
        "{entry} must wire DryRunSender; {TRAPS_FIRST}"
    );
    let mut impls = Vec::new();
    for (p, text) in session_sources() {
        impls.extend(text.matches(&sender_impl()).map(|_| p.clone()));
    }
    assert_eq!(
        impls.len(),
        1,
        "one PaneSender in src/session: {impls:?}; {TRAPS_FIRST}"
    );
    let dry = format!("{}DryRunSender", sender_impl());
    assert!(
        crate_file("src/session/mod.rs").contains(&dry),
        "{dry} must stay in mod.rs; {TRAPS_FIRST}"
    );
    // #12289 W3a-2: the control verbs' entry wires both dry-run seams.
    let control = crate_file("src/session/control.rs");
    let live = &control[control.find(&entry).unwrap()..];
    for wired in ["sender: &DryRunSender,", "fleet: &DryRunFleet,"] {
        assert!(
            live.contains(wired),
            "control {entry} must wire {wired}; {TRAPS_FIRST}"
        );
    }
    let mut fleets = Vec::new();
    for (p, text) in session_sources() {
        fleets.extend(text.matches(&fleet_impl()).map(|_| p.clone()));
    }
    assert_eq!(
        fleets.len(),
        1,
        "one FleetControl in src/session: {fleets:?}; {TRAPS_FIRST}"
    );
    let dry = format!("{}DryRunFleet", fleet_impl());
    assert!(
        crate_file("src/session/mod.rs").contains(&dry),
        "{dry} must stay in mod.rs; {TRAPS_FIRST}"
    );
    // #12289 W3a-3: ctx-cycle's entry wires the dry-run sender and the one
    // datg, the in-process ledger port; no other CycleDatg exists.
    let cycle = crate_file("src/session/ctx_cycle/cli.rs");
    let live = &cycle[cycle.find(&entry).unwrap()..];
    for wired in ["sender: &DryRunSender,", "datg: &datg,"] {
        assert!(
            live.contains(wired),
            "ctx-cycle {entry} must wire {wired}; {TRAPS_FIRST}"
        );
    }
    let mut datgs = Vec::new();
    for (p, text) in session_sources() {
        datgs.extend(text.matches(&datg_impl()).map(|_| p.clone()));
    }
    assert_eq!(datgs.len(), 1, "one CycleDatg in src/session: {datgs:?}");
    let live_datg = format!("{}LiveDatg", datg_impl());
    assert!(
        crate_file("src/session/ctx_cycle/mod.rs").contains(&live_datg),
        "{live_datg} must stay in ctx_cycle/mod.rs"
    );
}

/// Why: #12289 W3a-1b D5: `posted` and `relaunch-brief` only read; the AC1
/// guards must cover their files and find no key path in them.
/// What: both files are among the scanned session sources; neither names the
/// sender trait, a send-keys verb, a `.send(` call or `send_line(`, and the
/// verb table hands `posted` the read seam only.
/// Test: this test.
#[test]
fn the_posted_and_brief_ports_hold_no_key_sender() {
    let sources = session_sources();
    for leaf in ["posted.rs", "brief.rs"] {
        let (_, text) = sources
            .iter()
            .find(|(p, _)| p.ends_with(leaf))
            .unwrap_or_else(|| panic!("{leaf} is not scanned"));
        // #12289: code shapes of a key path (the trait, the verb, a send call,
        // ctx-cycle's two-step send), never prose such as "no key sender".
        for needle in [
            ["Pane", "Sender"].concat(),
            ["send", "-keys"].concat(),
            [".se", "nd("].concat(),
            ["send", "_line("].concat(),
        ] {
            assert!(!text.contains(&needle), "{leaf} names {needle}");
        }
    }
    let cli = crate_file("src/session/cli.rs");
    assert!(cli.contains("super::posted::posted(rest, d.tmux)"));
}

/// Every `.rs` file under `src/session`, recursively (#12289 W3a-3: `ctx_cycle/`).
fn session_sources() -> Vec<(PathBuf, String)> {
    let mut out = Vec::new();
    rust_files(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src/session"),
        &mut out,
    );
    assert!(out.len() >= 15, "{} session sources", out.len());
    out
}

/// The datg impl needle, spelled so this file holds none.
fn datg_impl() -> String {
    ["Cycle", "Datg for "].concat()
}

/// #12289: the prerequisite the live wiring waits on, in every wiring assert.
const TRAPS_FIRST: &str = "wiring a live sender or fleet requires porting the INT/TERM/HUP traps \
     (wake-suppress cleanup) first — see #12289";

/// The fleet impl needle, spelled so this file holds none.
fn fleet_impl() -> String {
    ["Fleet", "Control for "].concat()
}

/// The host impl needle, spelled so this file holds none.
fn host_impl() -> String {
    ["Ho", "st for "].concat()
}

/// The sender impl needle, spelled so this file holds none.
fn sender_impl() -> String {
    ["Pane", "Sender for "].concat()
}

/// The real tmux runners' names, spelled so this file holds none of them.
fn real_runners() -> [String; 5] {
    [
        ["Tmux", "Cli"],
        ["Live", "Reads"],
        ["System", "Tmux"],
        ["run_", "live"],
        ["Live", "Host"],
    ]
    .map(|p| p.concat())
}

/// True when `text` reaches the session module or its binary.
// #12289: `session::` must start a path segment, so `il_session::` is not one.
fn session_related(text: &str) -> bool {
    let markers = ["trusty_architect::session", "trusty-architect-session"];
    let segment = text.match_indices("session::").any(|(i, _)| {
        !text[..i]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
    });
    segment || markers.iter().any(|m| text.contains(m))
}

/// What a session test may not hold, beyond the runners' names: a tmux
/// program literal: the quoted word tmux anywhere but as an index, or a
/// quoted path ending in tmux.
// #12289 AC1: an index (a `case[..]` JSON key) names no program.
fn tmux_program_literal(text: &str) -> Option<&'static str> {
    let quoted = ["\"tm", "ux\""].concat();
    let index = text
        .match_indices(&quoted)
        .any(|(i, _)| !text[..i].ends_with('['));
    if index {
        return Some("a tmux program literal");
    }
    text.contains(&["/tm", "ux\""].concat())
        .then_some("a tmux path literal")
}

/// Every `.rs` file under `dir`, recursively, `fixtures/` aside.
fn rust_files(dir: &Path, out: &mut Vec<(PathBuf, String)>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            if p.file_name().is_some_and(|n| n != "fixtures") {
                rust_files(&p, out);
            }
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push((p.clone(), std::fs::read_to_string(&p).unwrap()));
        }
    }
}

/// Why: AC1: no test may build a real pane sender, and no session test may
/// build the real tmux runner, so none can reach a live pane or socket.
/// What: scans every `.rs` file under `tests/` (this one included) and the
/// session sources' test modules (recursively). A file implementing
/// `PaneSender`, `FleetControl`, `Host` or `CycleDatg` fails when it also names `Command` or
/// `process::` (a fake records, a real one spawns); a session-related file (one naming `session::` or the
/// binary) fails on a real runner's name or a tmux program literal. Other
/// modules' tests run a stub tmux of their own and are not session-related.
/// Test: this test; proven able to fail by a probe file (#12289).
#[test]
fn no_test_builds_a_real_pane_sender_or_tmux() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files: Vec<(PathBuf, String)> = Vec::new();
    rust_files(&root.join("tests"), &mut files);
    let scanned = files.len();
    for (p, text) in session_sources() {
        if let Some(i) = text.find("#[cfg(test)]") {
            files.push((p, text[i..].to_owned()));
        }
    }
    assert!(scanned >= 100, "scan found {scanned} test files");
    let mut session = 0;
    for (p, text) in &files {
        let shown = p.display();
        // #12289 AC1: a fake sender records keys; one that spawns a
        // process could deliver them.
        // #12289 W3a-2: the same for a fake kill-server/resume and a fake host.
        // #12289 W3a-3: and a fake datg.
        for needle in [sender_impl(), fleet_impl(), host_impl(), datg_impl()] {
            if text.contains(&needle) {
                for spawn in ["Command", "process::"] {
                    assert!(!text.contains(spawn), "{shown}: `{needle}` beside {spawn}");
                }
            }
        }
        let in_src = p.starts_with(root.join("src"));
        if !(in_src || session_related(text)) {
            continue;
        }
        session += 1;
        for name in real_runners() {
            assert!(!text.contains(&name), "{shown}: names {name}");
        }
        if let Some(what) = tmux_program_literal(text) {
            panic!("{shown}: holds {what}");
        }
    }
    assert!(session >= 4, "{session} session files scanned");
}

/// Why: the #12289 ruling keeps the script's fail-open: a corrupt state
/// file reads as `{}`, so `--commit` overwrites it with the one entry.
/// What: a truncated state that held `tm-b`; after `--commit tm-a low` the
/// file holds only `tm-a`, with one stderr warning and exit 0.
/// Test: this test.
#[test]
fn commit_over_a_corrupt_state_keeps_only_the_new_entry() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("effort-state.json");
    let ledger = dir.path().join("l.jsonl");
    std::fs::write(&ledger, "").unwrap();
    let old = r#"{"sessions": {"tm-b": {"level": "low", "at": "2026-10-11T05:00:00Z""#;
    std::fs::write(&state, old).unwrap();
    let vars = [
        ("EFFORT_STATE", state.to_string_lossy().into_owned()),
        ("USAGE_LEDGER", ledger.to_string_lossy().into_owned()),
    ];
    let env = |k: &str| vars.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone());
    let pane = IdlePane(RefCell::default());
    let stdin = || Ok(Vec::new());
    let argv: Vec<String> = ["effort-governor", "--commit", "tm-a", "low"]
        .map(str::to_owned)
        .to_vec();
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
    assert_eq!((out.stdout.as_str(), out.code), ("", 0));
    assert_eq!(out.stderr.lines().count(), 1, "{}", out.stderr);
    assert!(out.stderr.contains(": warning: "), "{}", out.stderr);
    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&state).unwrap()).unwrap();
    let top: Vec<&String> = saved.as_object().unwrap().keys().collect();
    assert_eq!(top, ["sessions"]);
    let sessions: Vec<&String> = saved["sessions"].as_object().unwrap().keys().collect();
    assert_eq!(sessions, ["tm-a"]);
    assert_eq!(saved["sessions"]["tm-a"]["level"], "low");
    assert!(pane.0.borrow().is_empty());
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
        r#"{{"ts": "{ts}", "account": "acct-one@example.com", "pctwk": 96, "resetwk": "2099-01-05T15:00:00Z"}}"#
    );
    std::fs::write(d.join("ledger.jsonl"), format!("{row}\n")).unwrap();
    let (out, err, code) = bin(&["effort-governor", "--sessions", "tm-b,tm-a"], d, b"");
    assert_eq!(
        out,
        "tm-a low acct-one@example.com at 96%\ntm-b low acct-one@example.com at 96%\n"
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
