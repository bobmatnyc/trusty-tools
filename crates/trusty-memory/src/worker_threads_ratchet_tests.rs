//! Mechanical guard (#12757): every multi-thread `#[tokio::test]` in this
//! crate sets `worker_threads`.
//!
//! Why: an unpinned `flavor = "multi_thread"` runtime starts one worker per
//! core. libtest runs one test per core at once, so the suite started cores²
//! workers and drove a 16-core host to a load of 100 (#12757).
//! What: scans every `.rs` file under `src/`, `tests/`, `benches/` and
//! `examples/` for a `#[tokio::test(` attribute, joined across lines up to its
//! closing `)]`, that names `multi_thread` without `worker_threads`.
//! Test: this file IS the test module.

use std::path::{Path, PathBuf};

/// Crate directories the scan walks; a missing one is skipped.
const SCANNED_DIRS: &[&str] = &["src", "tests", "benches", "examples"];

/// The 1-based line numbers of multi-thread tokio test attributes in `src`
/// that leave `worker_threads` unset.
///
/// Test: `the_ratchet_detects_an_unpinned_multi_thread_test`.
fn unpinned_attrs(src: &str) -> (usize, Vec<usize>) {
    let mut multi = 0usize;
    let mut offenders = Vec::new();
    let lines: Vec<&str> = src.lines().collect();
    let mut i = 0usize;
    while i < lines.len() {
        if !lines[i].trim_start().starts_with("#[tokio::test(") {
            i += 1;
            continue;
        }
        let start = i;
        let mut attr = lines[i].to_string();
        while !attr.contains(")]") && i + 1 < lines.len() {
            i += 1;
            attr.push_str(lines[i]);
        }
        if attr.contains("multi_thread") {
            multi += 1;
            if !attr.contains("worker_threads") {
                offenders.push(start + 1);
            }
        }
        i += 1;
    }
    (multi, offenders)
}

/// The ratchet: no multi-thread tokio test in this crate is unpinned.
///
/// Test: this function IS the test;
/// `the_ratchet_detects_an_unpinned_multi_thread_test` proves the detection.
#[test]
fn multi_thread_tests_pin_worker_threads() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    for dir in SCANNED_DIRS {
        let dir = root.join(dir);
        if dir.is_dir() {
            walk(&dir, &mut files);
        }
    }
    files.sort();
    let mut multi = 0usize;
    let mut offenders = Vec::new();
    for path in &files {
        let text = std::fs::read_to_string(path)
            .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        let (found, lines) = unpinned_attrs(&text);
        multi += found;
        let rel = path.strip_prefix(root).unwrap_or(path).display();
        offenders.extend(lines.into_iter().map(|l| format!("{rel}:{l}")));
    }
    assert!(
        multi > 100,
        "the scan found only {multi} multi-thread tokio tests in {} files — a broken walk \
         reports a clean crate",
        files.len()
    );
    assert!(
        offenders.is_empty(),
        "these multi-thread tokio tests leave `worker_threads` unset, so each starts one \
         worker per core while libtest runs one test per core (#12757). Add \
         `worker_threads = 2`, or the smallest count the test needs:\n  {}",
        offenders.join("\n  ")
    );
}

/// The detection fires on an unpinned attribute, single- or multi-line, and
/// not on a pinned one, a current-thread one, or prose.
///
/// Test: this function IS the test.
#[test]
fn the_ratchet_detects_an_unpinned_multi_thread_test() {
    let unpinned = "#[tokio::test(flavor = \"multi_thread\")]\nasync fn t() {}\n";
    assert_eq!(unpinned_attrs(unpinned), (1, vec![1]));

    let split = "fn a() {}\n    #[tokio::test(\n        flavor = \"multi_thread\",\n    )]\n";
    assert_eq!(unpinned_attrs(split), (1, vec![2]));

    let pinned = "#[tokio::test(flavor = \"multi_thread\", worker_threads = 2)]\n";
    assert_eq!(unpinned_attrs(pinned), (1, vec![]));

    let split_pin = "#[tokio::test(\n  flavor = \"multi_thread\",\n  worker_threads = 4\n)]\n";
    assert_eq!(unpinned_attrs(split_pin), (1, vec![]));

    let current = "#[tokio::test]\n#[tokio::test(start_paused = true)]\n";
    assert_eq!(unpinned_attrs(current), (0, vec![]));

    let prose = "/// #[tokio::test(flavor = \"multi_thread\")]\nfn f() {}\n";
    assert_eq!(unpinned_attrs(prose), (0, vec![]));
}

/// Collect every `.rs` file under `dir`.
fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
        .filter_map(Result::ok);
    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            walk(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}
