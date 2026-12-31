//! The open cases of a parity suite: those its test cannot compare with a
//! recording of the Python script.
//!
//! `tests/fixtures/open_cases/<suite>.txt` is the only list of them, one
//! `<case>: <reason>` per line; blank lines and `#` lines are skipped.

use std::io::Write;
use std::path::{Path, PathBuf};

/// One line of a list.
pub struct OpenCase {
    pub name: String,
    pub reason: String,
}

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

/// The open cases of `suite`; a line with no reason or a repeated case fails.
pub fn load(suite: &str) -> Vec<OpenCase> {
    let path = fixtures().join("open_cases").join(format!("{suite}.txt"));
    let body = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let mut out: Vec<OpenCase> = Vec::new();
    for line in body.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (name, reason) = line
            .split_once(": ")
            .unwrap_or_else(|| panic!("{}: no reason in {line:?}", path.display()));
        assert!(
            out.iter().all(|c| c.name != name),
            "{}: {name} is listed twice",
            path.display()
        );
        out.push(OpenCase {
            name: name.to_owned(),
            reason: reason.to_owned(),
        });
    }
    out
}

/// Prints one `NOT RECORDED: <case>: <reason>` line per case.
pub fn announce(cases: &[OpenCase]) {
    // libtest captures `eprintln!` of a passing test, not the stream itself.
    // The first newline ends a `test <name> ... ` a single-threaded run left open.
    let mut text = String::from("\n");
    for c in cases {
        text.push_str(&format!("NOT RECORDED: {}: {}\n", c.name, c.reason));
    }
    std::io::stderr()
        .write_all(text.as_bytes())
        .expect("write to stderr");
}

/// What `fixtures/<script> --list` prints: the generator's cases, as JSON.
/// The generator needs no Architect checkout for it and writes nothing.
pub fn generator_cases(script: &str) -> serde_json::Value {
    let out = std::process::Command::new("python3")
        .args(["-I", "-B"])
        .arg(fixtures().join(script))
        .arg("--list")
        .output()
        .expect("this test needs python3 on PATH to list the generator's cases");
    assert!(
        out.status.success(),
        "{script} --list: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("the list is JSON")
}
