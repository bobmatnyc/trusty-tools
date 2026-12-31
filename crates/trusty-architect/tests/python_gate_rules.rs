//! #12294: the rules of the parity gate that need no Python.
//!
//! Why: a gate run that compared nothing for a writer must fail, and a stored
//! recording of Python output is evidence only when it names its Python commit.
//! What: the zero rule of [`python_gate::Tally`], the exit rule of
//! [`python_gate::expect_exit`], and the source of every
//! `.json` and `.jsonl` file under `tests/fixtures`: a `source` or
//! `bundled_source` record in the file, or a row of `fixtures/sources.json`.
//! A row's `commit` is a commit id, `unknown`, or `input` for a file that is
//! not Python output; the longest matching path wins.
//! Test: this file.

mod python_gate;

use std::fs;
use std::path::{Path, PathBuf};

use python_gate::{Tally, expect_exit};
use serde_json::Value;

type R<T = ()> = Result<T, Box<dyn std::error::Error>>;

#[test]
#[should_panic(expected = "0 cases compared for ilio.py")]
fn a_writer_with_no_compared_case_fails() {
    let mut tally = Tally::new("self-test", &["datg.py", "ilio.py"]);
    tally.add("datg.py", 3);
    tally.require_every_writer();
}

#[test]
fn a_run_with_a_case_per_writer_passes() {
    let mut tally = Tally::new("self-test", &["datg.py", "ilio.py"]);
    tally.add("datg.py", 3);
    tally.add("ilio.py", 1);
    tally.require_every_writer();
}

/// The message holds the label, the code and all of stderr.
#[test]
#[should_panic(
    expected = "digest: python ended with exit code Some(1), expected one of [0]; its stderr:\nboom"
)]
fn an_unexpected_python_exit_shows_its_code_and_stderr() {
    expect_exit("digest", Some(1), "boom", &[0]);
}

/// A crash exits 1 and a usage error 2, the codes of a refusal; neither passes as one.
#[test]
fn a_python_crash_is_never_an_expected_refusal() {
    for (code, stderr) in [
        (
            Some(1),
            "Traceback (most recent call last):\nAttributeError: x\n",
        ),
        (
            Some(2),
            "usage: datg.py [-h]\ndatg.py: error: invalid choice\n",
        ),
        (None, ""),
    ] {
        let ran = std::panic::catch_unwind(|| expect_exit("refusal", code, stderr, &[1, 2]));
        assert!(ran.is_err(), "{code:?} {stderr:?} passed");
    }
}

#[test]
fn an_expected_refusal_passes() {
    expect_exit("refusal", Some(1), "datg: no such task\n", &[1]);
    expect_exit("conflict", Some(3), "", &[0, 3]);
}

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

/// Every `.json` and `.jsonl` file under `dir`, relative to `root`, with `/` separators.
fn recordings(root: &Path, dir: &Path, out: &mut Vec<String>) -> R {
    for e in fs::read_dir(dir)? {
        let p = e?.path();
        if p.is_dir() {
            recordings(root, &p, out)?;
        } else if p.extension().is_some_and(|x| x == "json" || x == "jsonl") {
            out.push(p.strip_prefix(root)?.to_string_lossy().into_owned());
        }
    }
    Ok(())
}

fn is_commit(s: &str) -> bool {
    (7..=40).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Whether the file itself records its Python commit.
fn names_its_commit(path: &Path) -> bool {
    let Ok(text) = fs::read_to_string(path) else {
        return false;
    };
    let Ok(v) = serde_json::from_str::<Value>(&text) else {
        return false;
    };
    ["source", "bundled_source"].iter().any(|record| {
        ["commit", "sha"]
            .iter()
            .any(|k| v[*record][*k].as_str().is_some_and(is_commit))
    })
}

/// Why: a recording with no named Python commit cannot be told from a stale one.
/// What: fails on a file with neither its own source record nor a row, on a row
/// whose commit is not one of the three forms or gives no evidence, and on a row
/// path that matches no file.
#[test]
fn every_recording_names_its_python_commit() -> R {
    let root = fixtures();
    let rows: Value = serde_json::from_str(&fs::read_to_string(root.join("sources.json"))?)?;
    let mut table: Vec<(String, bool)> = Vec::new();
    let mut bad = Vec::new();
    for row in rows.as_array().ok_or("sources.json is a list")? {
        let commit = row["commit"].as_str().ok_or("commit")?;
        if !(is_commit(commit) || commit == "unknown" || commit == "input") {
            bad.push(format!("{commit:?} is not a commit, unknown or input"));
        }
        if row["from"].as_str().is_none_or(str::is_empty) {
            bad.push(format!("the {commit} row gives no evidence: {row}"));
        }
        for p in row["paths"].as_array().ok_or("paths")? {
            table.push((p.as_str().ok_or("path")?.to_owned(), false));
        }
    }
    let mut files = Vec::new();
    recordings(&root, &root, &mut files)?;
    files.retain(|f| f != "sources.json");
    assert!(files.len() > 1000, "only {} fixture files", files.len());
    for f in &files {
        let mut covered = names_its_commit(&root.join(f));
        for (path, used) in &mut table {
            let under = f
                .strip_prefix(path.as_str())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'));
            if under {
                *used = true;
                covered = true;
            }
        }
        if !covered {
            bad.push(format!("{f} names no Python commit and has no row"));
        }
    }
    let mut paths: Vec<&String> = table.iter().map(|(p, _)| p).collect();
    paths.sort();
    for pair in paths.windows(2).filter(|w| w[0] == w[1]) {
        bad.push(format!("{} has two rows", pair[0]));
    }
    bad.extend(
        table
            .iter()
            .filter(|(_, used)| !used)
            .map(|(p, _)| format!("row path {p} matches no file")),
    );
    assert!(bad.is_empty(), "{}", bad.join("\n"));
    Ok(())
}
