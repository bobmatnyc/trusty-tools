//! #12289 W3a-1b: the `posted.sh`, `relay-marker.py` and `relaunch_brief.py`
//! goldens replay against the port.
//!
//! `fixtures/posted_brief/gen.py` ran the bundled scripts (#12433) on
//! synthetic panes and briefs: `relay-marker.py` with the pane on stdin,
//! `posted.sh` against a stub pane reader that logs its argv, and
//! `relaunch_brief.py render` and `sync` on temp dirs. Each case here runs
//! the port's verb: stdout and exit code must match, every capture call
//! must match in order, and every sync must leave the same bytes, the same
//! files and the same written-or-not. Stderr must be empty when the
//! script's was; otherwise the port's line is checked by its prefix (the
//! usage lines name the port, a failed capture names its exit code). No
//! case sends a key: the recording sender must see no call.

mod golden_source;

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use serde_json::Value;
use trusty_architect::Clock;
use trusty_architect::session::cli::{Deps, run};
use trusty_architect::session::posted::{find_relays, relay_marker};
use trusty_architect::session::{PaneSender, SessionError, SessionTmux};

fn golden() -> Value {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/posted_brief/golden.json");
    serde_json::from_str(&std::fs::read_to_string(p).expect("golden")).expect("json")
}

fn cases(kind: &str) -> Vec<Value> {
    golden()["cases"]
        .as_array()
        .expect("cases")
        .iter()
        .filter(|c| c["kind"] == kind)
        .cloned()
        .collect()
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .expect("array")
        .iter()
        .map(|a| a.as_str().expect("string").to_owned())
        .collect()
}

/// The stub pane reader of `gen.py`: answers the case's capture, logs argv.
struct Capture {
    scenario: Value,
    calls: RefCell<Vec<Vec<String>>>,
}

impl SessionTmux for Capture {
    fn read(&self, args: &[&str]) -> Result<(i32, Vec<u8>), SessionError> {
        self.calls
            .borrow_mut()
            .push(args.iter().map(|a| (*a).to_owned()).collect());
        let code = i32::try_from(self.scenario["exit"].as_i64().expect("exit")).expect("code");
        let out = self.scenario["out"].as_str().expect("out").as_bytes();
        Ok((code, out.to_vec()))
    }
}

/// A reader whose call cannot run.
struct Broken;

impl SessionTmux for Broken {
    fn read(&self, _: &[&str]) -> Result<(i32, Vec<u8>), SessionError> {
        Err(SessionError::Tmux {
            verb: "capture-pane".into(),
            detail: "no server".into(),
        })
    }
}

/// A live sender that records each call and delivers nothing.
#[derive(Default)]
struct NoKeys(RefCell<usize>);

impl PaneSender for NoKeys {
    fn live(&self) -> bool {
        true
    }

    fn send(&self, _: &[&str]) -> Result<i32, SessionError> {
        *self.0.borrow_mut() += 1;
        Ok(0)
    }
}

struct Still;

impl Clock for Still {
    fn now_unix(&self) -> f64 {
        1_791_694_800.0
    }

    fn sleep(&self, _: Duration) {
        panic!("neither verb waits");
    }
}

/// One `trusty-architect-session <verb> <args>` run on fakes.
fn verb(
    name: &str,
    args: &[String],
    tmux: &dyn SessionTmux,
    keys: &NoKeys,
) -> trusty_architect::spec_drift::Outcome {
    let home = PathBuf::from("/nonexistent-posted-brief-home");
    let env = |_: &str| -> Option<String> { None };
    let stdin = || Ok(Vec::new());
    let argv: Vec<String> = std::iter::once(name.to_owned())
        .chain(args.iter().cloned())
        .collect();
    run(
        &argv,
        &Deps {
            tmux,
            sender: keys,
            clock: &Still,
            env: &env,
            checkout: None,
            home: &home,
            stdin: &stdin,
        },
    )
}

/// Stderr: empty when the script's was, else the port's line starts with
/// what the case allows.
fn stderr_ok(got: &str, want: &str, prefixes: &[&str]) -> bool {
    if want.is_empty() {
        return got.is_empty();
    }
    prefixes.iter().any(|p| got.starts_with(p))
}

/// Why: a golden is parity evidence only against the script it came from.
/// What: `bundled_source` names an allowed trusty-tools commit and the
/// three scripts' blobs.
/// Test: this test.
#[test]
fn posted_brief_golden_records_its_source() {
    let g = golden();
    assert_eq!(
        golden_source::bundled_source_problems(&g),
        Vec::<String>::new()
    );
    for s in ["posted.sh", "relay-marker.py", "relaunch_brief.py"] {
        assert!(
            g["bundled_source"]["scripts"][s].is_string(),
            "{s} has no source"
        );
    }
}

/// Why: D2: the parser decides whether a relay goes out; it must read a
/// pane exactly as `relay-marker.py` does.
/// What: every marker case (both roles, minute stamps, unicode digits,
/// self-name filtering, the input-box split, CRLF, bad `since`): the port's
/// stdout and exit code equal the script's.
/// Test: this test.
#[test]
fn relay_marker_goldens_replay() {
    let all = cases("marker");
    assert!(all.len() >= 25, "{} marker cases", all.len());
    let mut problems = Vec::new();
    for c in &all {
        let name = c["name"].as_str().expect("name");
        let got = relay_marker(c["stdin"].as_str().expect("stdin"), &strings(&c["argv"]));
        if got.stdout != c["stdout"].as_str().expect("stdout")
            || i64::from(got.code) != c["code"].as_i64().expect("code")
            || !stderr_ok(
                &got.stderr,
                c["stderr"].as_str().expect("err"),
                &["usage: "],
            )
        {
            problems.push(format!("{name}: got {got:?} want {c}"));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
    // The pure parser: the relays of the first pane from 13:15, own excluded.
    let text = all[0]["stdin"].as_str().expect("stdin");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(find_relays(&lines, "13:15Z", "").len(), 3);
    assert_eq!(find_relays(&lines, "13:15Z", "lin").len(), 2);
}

/// Why: D2: the guard reads one capture and decides; it must never send.
/// What: every posted case through the verb: the capture argv, stdout and
/// exit code equal the script's and the live sender sees no call. A reader
/// that cannot run, or a capture that is not UTF-8, exits 2 with no NONE.
/// Test: this test.
#[test]
fn posted_goldens_replay_and_send_nothing() {
    let all = cases("posted");
    assert!(all.len() >= 10, "{} posted cases", all.len());
    let keys = NoKeys::default();
    let mut problems = Vec::new();
    for c in &all {
        let name = c["name"].as_str().expect("name");
        let pane = Capture {
            scenario: c["capture"].clone(),
            calls: RefCell::default(),
        };
        let got = verb("posted", &strings(&c["argv"]), &pane, &keys);
        let calls: Vec<Vec<String>> = c["calls"]
            .as_array()
            .expect("calls")
            .iter()
            .map(strings)
            .collect();
        let allowed = ["usage: ", "tm-api ERROR cannot capture the pane: "];
        if got.stdout != c["stdout"].as_str().expect("stdout")
            || i64::from(got.code) != c["code"].as_i64().expect("code")
            || *pane.calls.borrow() != calls
            || !stderr_ok(&got.stderr, c["stderr"].as_str().expect("err"), &allowed)
        {
            problems.push(format!(
                "{name}: got {got:?} calls {:?} want {c}",
                pane.calls.borrow()
            ));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
    let args: Vec<String> = ["tm-api", "13:00Z"].map(str::to_owned).to_vec();
    let got = verb("posted", &args, &Broken, &keys);
    assert_eq!((got.stdout.as_str(), got.code), ("", 2));
    assert!(
        got.stderr
            .starts_with("tm-api ERROR cannot capture the pane: ")
    );
    let bad = Capture {
        scenario: serde_json::json!({"out": "", "exit": 0}),
        calls: RefCell::default(),
    };
    let got = trusty_architect::session::posted::posted(&args, &bad);
    assert_eq!(got.code, 0, "an empty pane is checked: NONE");
    struct NotUtf8;
    impl SessionTmux for NotUtf8 {
        fn read(&self, _: &[&str]) -> Result<(i32, Vec<u8>), SessionError> {
            Ok((0, vec![b'\xff', b'\n']))
        }
    }
    let got = verb("posted", &args, &NotUtf8, &keys);
    assert_eq!((got.stdout.as_str(), got.code), ("", 2));
    assert_eq!(*keys.0.borrow(), 0, "posted sent a key");
}

/// Every file under `dir`, relative, sorted.
fn listing(dir: &Path) -> Vec<String> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
        for e in std::fs::read_dir(dir).expect("read_dir") {
            let p = e.expect("entry").path();
            if p.is_dir() {
                walk(root, &p, out);
            } else {
                let rel = p.strip_prefix(root).expect("rel");
                out.push(rel.to_string_lossy().into_owned());
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

/// Why: D1: the resume text is typed into a PM pane and the brief is
/// tracked by git; both must be the script's bytes.
/// What: every render case (both kinds, literal braces, the cron sentence,
/// usage errors) through the verb: stdout and exit code equal the script's.
/// Every sync case (create, no-op, CRLF no-op, stamped header kept, no
/// heading, empty file): exit 0, the same text after, the same files and
/// whether it wrote (a written file's mtime moves off 1).
/// Test: this test.
#[test]
fn relaunch_brief_goldens_replay() {
    let keys = NoKeys::default();
    let mut problems = Vec::new();
    let renders = cases("render");
    assert!(renders.len() >= 12, "{} render cases", renders.len());
    for c in &renders {
        let got = verb("relaunch-brief", &strings(&c["argv"]), &Broken, &keys);
        if got.stdout != c["stdout"].as_str().expect("stdout")
            || i64::from(got.code) != c["code"].as_i64().expect("code")
            || !stderr_ok(
                &got.stderr,
                c["stderr"].as_str().expect("err"),
                &["usage: "],
            )
        {
            problems.push(format!("render {}: got {got:?} want {c}", c["argv"]));
        }
    }
    let syncs = cases("sync");
    assert!(syncs.len() >= 8, "{} sync cases", syncs.len());
    let one = UNIX_EPOCH + Duration::from_secs(1);
    for c in &syncs {
        let name = c["name"].as_str().expect("name");
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(c["rel"].as_str().expect("rel"));
        if let Some(text) = c["existing"].as_str() {
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(&path, text).expect("write");
            std::fs::File::options()
                .write(true)
                .open(&path)
                .and_then(|f| f.set_modified(one))
                .expect("mtime");
        }
        let arg = path.to_string_lossy().into_owned();
        let got = verb("relaunch-brief", &["sync".to_owned(), arg], &Broken, &keys);
        let after = std::fs::read_to_string(&path).unwrap_or_default();
        let moved = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .is_ok_and(|m| m != one);
        let written = c["existing"].is_null() || moved;
        let files: Vec<Value> = listing(dir.path()).into_iter().map(Value::from).collect();
        if (got.code, got.stdout.as_str(), got.stderr.as_str()) != (0, "", "")
            || after != c["after"].as_str().expect("after")
            || Value::Bool(written) != c["written"]
            || Value::Array(files.clone()) != c["files"]
        {
            problems.push(format!(
                "sync {name}: got {got:?} written {written} files {files:?}\n{after}"
            ));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
    assert_eq!(*keys.0.borrow(), 0, "relaunch-brief sent a key");
}
