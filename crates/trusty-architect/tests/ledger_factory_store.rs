//! #12301 ruling B: a Python writer and the live factory step on a copy of
//! one dashboard store.
//!
//! Why: until the poller flip is proven the dashboard, the Architect's scripts
//! and the Rust step update the same task document; neither may lose the
//! other's write.
//! What: a synthetic store is copied, then `dashboard-db.py update` runs
//! against the copy on the document the Rust step updates in the same moment,
//! many rounds. Each round every successful write counts once in the version
//! and its field survives. Without python3 the test prints a `SKIP:` line and
//! passes; with python3 and no scripts it panics. `ARCHITECT_SCRIPTS`
//! overrides the script dir.
//! With `ARCHITECT_PARITY_GATE` set a missing python3 fails instead (#12294).
//! Test: `python_and_the_live_factory_step_share_a_store_copy`,
//! `the_gate_names_a_missing_python`.

mod cycle_support;
mod factory_live_support;
mod python_gate;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::Duration;

use cycle_support::TestResult;
use factory_live_support::{NOW, json_at, step, tmux, world};
use python_gate::{Tally, assert_gate_names, expect_exit, skip};
use serde_json::json;
use trusty_architect::poller::steps::scripts::{ChildOutput, Subprocess};

/// Races on the one document.
const ROUNDS: i64 = 12;
const ITEM: &str = "local/owner-queue/items/T05.json";

/// No child may start: the band is closed, so no cue is due to go out.
struct NoChild;

impl Subprocess for NoChild {
    fn spawn_detached(&self, _: &[String], _: Option<&Path>) -> io::Result<u32> {
        Err(io::Error::other("no child in this test"))
    }
    fn output(&self, _: &[String], _: Duration) -> io::Result<ChildOutput> {
        Err(io::Error::other("no child in this test"))
    }
}

/// The vendored scripts dir, or `None` with a `SKIP:` line when python3 does not run.
fn scripts() -> Option<PathBuf> {
    let runs = Command::new("python3")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !runs {
        skip(
            "ledger_factory_store::python_and_the_live_factory_step_share_a_store_copy",
            "python3 does not run",
        );
        return None;
    }
    let dir = std::env::var_os("ARCHITECT_SCRIPTS")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../trusty-mpm/src/assets/architect/scripts")
        });
    assert!(
        dir.join("dashboard-db.py").is_file(),
        "python3 runs but dashboard-db.py is missing under {}",
        dir.display()
    );
    Some(dir)
}

/// `dashboard-db.py --root <store> update items T05 --json <data>`.
fn py_update(scripts: &Path, store: &Path, data: &str) -> io::Result<Output> {
    Command::new("python3")
        .arg(scripts.join("dashboard-db.py"))
        .arg("--root")
        .arg(store)
        .args(["update", "items", "T05", "--json", data])
        .env("DASHBOARD_FORMAT", "dir")
        .stdin(Stdio::null())
        .output()
}

/// Copies the files under `from` to `to`.
fn copy_tree(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir_all(to)?;
    for e in fs::read_dir(from)? {
        let p = e?.path();
        let name = p.file_name().unwrap_or_default();
        if p.is_dir() {
            copy_tree(&p, &to.join(name))?;
        } else {
            fs::copy(&p, to.join(name))?;
        }
    }
    Ok(())
}

#[test]
fn python_and_the_live_factory_step_share_a_store_copy() -> TestResult {
    let Some(scripts) = scripts() else {
        return Ok(());
    };
    let mut tally = Tally::new(
        "ledger_factory_store::python_and_the_live_factory_step_share_a_store_copy",
        &["dashboard-db.py update"],
    );
    let (source, dir) = (tempfile::tempdir()?, tempfile::tempdir()?);
    world(source.path(), "")?;
    fs::write(
        source.path().join("inbox/poll-state.json"),
        r#"{"band": "hold"}"#,
    )?;
    let original = fs::read(source.path().join(ITEM))?;
    copy_tree(source.path(), dir.path())?;
    let root = dir.path();
    let store = root.join("local/owner-queue");
    for n in 1..=ROUNDS {
        // A newer `done` report each round, so the Rust step has an update.
        let at = format!("2026-11-30T07:{n:02}:00Z");
        let msg = json!({"ts": at, "kind": "done", "session": "pm-beta",
            "text": format!("factory run: {n} issues closed")});
        fs::write(root.join("inbox/pm-messages.jsonl"), format!("{msg}\n"))?;
        let before = json_at(root, ITEM)?["version"].as_i64().ok_or("version")?;
        let gate = Arc::new(Barrier::new(2));
        let (g, s, st) = (Arc::clone(&gate), scripts.clone(), store.clone());
        let python = thread::spawn(move || {
            g.wait();
            py_update(&s, &st, &json!({"detail": format!("note {n}")}).to_string())
        });
        gate.wait();
        let got = step(root, &NoChild, &tmux(), NOW)?;
        let out = python.join().map_err(|_| "python thread")??;
        expect_exit(
            &format!("python update {n}"),
            out.status.code(),
            &String::from_utf8_lossy(&out.stderr),
            &[0],
        );
        let doc = json_at(root, ITEM)?;
        assert_eq!(doc["detail"], format!("note {n}"), "Python's field is kept");
        let rust = i64::from(!got.failed);
        assert_eq!(
            doc["version"].as_i64(),
            Some(before + 1 + rust),
            "each applied write counts once: {got:?}"
        );
        if got.failed {
            // Python wrote between the step's read and its update.
            assert!(got.logged("factory tasks ERROR Conflict"), "{got:?}");
        } else {
            assert_eq!(doc["factory"]["last_run_at"], at, "Rust's field is kept");
        }
        // The next cycle applies what a conflict held back.
        let next = step(root, &NoChild, &tmux(), NOW)?;
        assert!(!next.failed, "{next:?}");
        assert_eq!(json_at(root, ITEM)?["factory"]["last_run_at"], at);
        tally.add("dashboard-db.py update", 1);
    }
    let left = fs::read_dir(store.join("items"))?.count();
    assert_eq!(left, 1, "no temporary file is left");
    assert_eq!(fs::read(source.path().join(ITEM))?, original, "a copy");
    tally.finish();
    Ok(())
}

/// #12294: a gate run with no python3 on `PATH` fails and names it; a plain run skips.
#[test]
fn the_gate_names_a_missing_python() -> TestResult {
    let empty = tempfile::tempdir()?;
    assert_gate_names(
        "python_and_the_live_factory_step_share_a_store_copy",
        &[],
        &[("PATH", empty.path())],
        "python3 does not run",
    );
    Ok(())
}
