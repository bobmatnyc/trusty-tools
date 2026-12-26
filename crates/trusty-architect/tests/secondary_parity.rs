//! #12286: the secondary-guard goldens replay against the port.
//!
//! `fixtures/secondary/gen.py` ran the frozen `secondary-guard.sh` (for
//! `pre-tool`) and `secondary-guard.py` (every other command) at the P2
//! freeze `0fbbc81eed` on synthetic worlds. Each case records argv, stdin,
//! the world's files, extra environment, stdout, stderr, the exit code and
//! the files under `users/` the run created, changed or removed. The port
//! runs the same case through `secondary::cli::run` and must match. A
//! Python traceback is compared by its last line, which is all the port
//! prints. The owner's name is the golden's `owner` (the generator scrubbed
//! the scripts' hard-coded name to it). [`DEPARTURES`] lists the case whose
//! stdout the port changes on purpose.

mod golden_source;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use golden_source::source_problems;
use serde_json::Value;
use trusty_architect::secondary::cli::{Options, run};

fn golden() -> Value {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/secondary/golden.json");
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

/// Why: a golden is parity evidence only against the frozen scripts it came from.
/// What: `source` names the freeze commit and the four guard scripts.
/// Test: this test.
#[test]
fn secondary_golden_records_its_source() {
    let g = golden();
    assert_eq!(source_problems(&g), Vec::<String>::new());
    for s in [
        "secondary-guard.py",
        "secondary-guard.sh",
        "secondary_audit.py",
        "secondary_users.py",
    ] {
        assert!(g["source"]["scripts"].get(s).is_some(), "{s} has no source");
    }
}

fn build(w: &Path, files: &serde_json::Map<String, Value>) {
    for (rel, body) in files {
        let p = w.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        match body {
            Value::String(text) => {
                std::fs::write(&p, text.replace("<W>", &w.to_string_lossy())).unwrap()
            }
            Value::Object(o) if o.contains_key("dir") => std::fs::create_dir_all(&p).unwrap(),
            Value::Object(o) => {
                let hex = o["hex"].as_str().unwrap();
                let bytes: Vec<u8> = (0..hex.len())
                    .step_by(2)
                    .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
                    .collect();
                std::fs::write(&p, bytes).unwrap();
            }
            other => panic!("bad file spec {other}"),
        }
    }
}

fn snapshot(w: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd {
        let p = e.unwrap().path();
        if p.is_dir() {
            snapshot(w, &p, out);
        } else {
            let rel = p.strip_prefix(w).unwrap().to_string_lossy().into_owned();
            let text = String::from_utf8_lossy(&std::fs::read(&p).unwrap()).into_owned();
            out.insert(rel, text.replace(&*w.to_string_lossy(), "<W>"));
        }
    }
}

// #12286: the OS error class differs by platform (macOS PermissionError,
// Linux IsADirectoryError), so these cases compare stderr by this prefix only.
// Exit code, stdout and the changed set stay exact.
const PREFIX_ONLY: &[(&str, &str)] = &[("prompt-current-dir", "secondary-guard prompt: ")];

/// `(case, stdout)` the port answers on purpose; stderr, exit code and files
/// stay exact. #13879: `begin` prints the prompt to submit; the script printed
/// nothing.
const DEPARTURES: [(&str, &str); 1] = [(
    "begin-ok",
    "[SECONDARY USER zz-test via gchat req r9] Hi \u{e9} there\n",
)];

fn last_line(s: &str) -> &str {
    s.trim_end_matches('\n').rsplit('\n').next().unwrap_or("")
}

/// Why: the port must keep the Python guard's answers on every recorded case.
/// What: replays each golden case and compares stdout, stderr, the exit code
/// and the changed files; a `PREFIX_ONLY` case compares stderr by its prefix,
/// a `DEPARTURES` case takes its stdout from there.
/// Test: this test.
#[test]
fn secondary_cli_matches_python_goldens() {
    let g = golden();
    let owner = g["owner"].as_str().unwrap().to_owned();
    let mut failures = Vec::new();
    let mut seen_prefix_only = Vec::new();
    let mut departures = Vec::new();
    for case in g["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let w = std::fs::canonicalize(tmp.path()).unwrap();
        let ws = w.to_string_lossy().into_owned();
        let checkout = w.join("checkout");
        std::fs::create_dir_all(checkout.join("local")).unwrap();
        std::fs::write(
            checkout.join("local/user.md"),
            g["profile"].as_str().unwrap(),
        )
        .unwrap();
        let files = case["files"].as_object().unwrap();
        build(&w, files);
        let mut environ = vec![
            (
                "SECONDARY_USERS_DIR".to_owned(),
                w.join("users").to_string_lossy().into_owned(),
            ),
            (
                "SECONDARY_GUARD_NOW".to_owned(),
                g["now"].as_str().unwrap().to_owned(),
            ),
        ];
        for (k, v) in case["env"].as_object().unwrap() {
            environ.push((k.clone(), v.as_str().unwrap().replace("<W>", &ws)));
        }
        let opts = Options {
            environ,
            checkout: Some(checkout),
            owner: owner.clone(),
        };
        let argv: Vec<String> = case["argv"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a.as_str().unwrap().to_owned())
            .collect();
        let input = case["stdin"]
            .as_str()
            .unwrap()
            .replace("<W>", &ws)
            .into_bytes();
        let mut stdin = || Ok(input.clone());
        let out = run(&argv, &mut stdin, &opts);
        let (mut want_out, want_err) = (
            case["stdout"].as_str().unwrap(),
            case["stderr"].as_str().unwrap(),
        );
        if let Some(d) = DEPARTURES.iter().find(|d| d.0 == name) {
            departures.push(*d);
            want_out = d.1;
        }
        let got_out = out.stdout.replace(&ws, "<W>");
        let got_err = out.stderr.replace(&ws, "<W>");
        let prefix_only = PREFIX_ONLY
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, p)| *p);
        let err_ok = if let Some(prefix) = prefix_only {
            seen_prefix_only.push(name.to_owned());
            want_err.starts_with(prefix) && got_err.starts_with(prefix)
        } else if want_err.starts_with("Traceback") {
            last_line(want_err) == last_line(&got_err)
        } else {
            want_err == got_err
        };
        let mut after = BTreeMap::new();
        snapshot(&w, &w.join("users"), &mut after);
        let mut changed: BTreeMap<String, Value> = BTreeMap::new();
        for (k, v) in &after {
            match files.get(k) {
                Some(Value::Object(_)) => {}
                Some(Value::String(before)) if before == v => {}
                _ => {
                    changed.insert(k.clone(), Value::String(v.clone()));
                }
            }
        }
        for (k, v) in files {
            if v.is_string() && !after.contains_key(k) {
                changed.insert(k.clone(), Value::Null);
            }
        }
        let want_changed: BTreeMap<String, Value> = case["changed"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if got_out != want_out
            || !err_ok
            || i64::from(out.code) != case["code"].as_i64().unwrap()
            || changed != want_changed
        {
            failures.push(format!(
                "{name}:\n  stdout want {want_out:?}\n         got  {got_out:?}\n  stderr want {want_err:?}\n         got  {got_err:?}\n  code want {} got {}\n  changed want {want_changed:?}\n          got  {changed:?}",
                case["code"], out.code
            ));
        }
    }
    let expected: Vec<String> = PREFIX_ONLY.iter().map(|(n, _)| (*n).to_owned()).collect();
    assert_eq!(seen_prefix_only, expected, "a prefix-only case is missing");
    assert_eq!(departures, DEPARTURES, "every departure case ran");
    assert!(
        failures.is_empty(),
        "{} case(s) differ:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_trusty-architect-secondary-guard"))
}

fn run_bin(dir: &Path, args: &[&str], stdin: &str) -> std::process::Output {
    use std::io::Write;
    let mut child = Command::new(bin())
        .args(args)
        .current_dir(dir)
        .env("SECONDARY_USERS_DIR", dir.join("users"))
        .env_remove("SECONDARY_GUARD_NOW")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // #12286: the binary may allow and exit before reading stdin, so a
    // BrokenPipe on the write is expected; any other write error fails.
    let mut pipe = child.stdin.take().unwrap();
    if let Err(e) = pipe.write_all(stdin.as_bytes()) {
        assert_eq!(e.kind(), std::io::ErrorKind::BrokenPipe, "stdin write: {e}");
    }
    drop(pipe);
    child.wait_with_output().unwrap()
}

/// Why: with no live secondary context the hook must allow at once (Dc6).
/// What: the shipped binary, no `current.json`: empty stdout, exit 0.
/// Test: this test.
#[test]
fn secondary_guard_binary_allows_without_context() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir(tmp.path().join("users")).unwrap();
    let out = run_bin(tmp.path(), &["pre-tool", "--role", "architect"], "not json");
    assert_eq!(
        (out.stdout.as_slice(), out.status.code()),
        (&b""[..], Some(0))
    );
}

/// Why: AC2 (#12034): a malformed call with a live context must deny.
/// What: the shipped binary on `current.json` present and non-JSON stdin
/// prints a deny decision and exits 0.
/// Test: this test.
#[test]
fn secondary_guard_binary_denies_a_malformed_call() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir(tmp.path().join("users")).unwrap();
    std::fs::write(tmp.path().join("users/current.json"), "{}").unwrap();
    let out = run_bin(tmp.path(), &["pre-tool"], "not json");
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("\"permissionDecision\": \"deny\""), "{text}");
    assert_eq!(out.status.code(), Some(0));
}
