//! Unit tests for the recorder's read probe (`probe_reads`).

use std::collections::BTreeMap;
use std::path::PathBuf;

use super::{Python, Sandbox, Snapshot, probe_reads};

/// #12471: a lookup of a missing file under a symlinked path (macOS `/tmp`
/// is `/private/tmp`) cannot be canonicalized whole; it is still inside the
/// script dir or the sandbox, never an outside read.
#[test]
fn probe_counts_a_missing_lookup_under_a_symlinked_dir_as_inside() {
    let tmp = tempfile::tempdir().unwrap();
    let real = tmp.path().join("real");
    std::fs::create_dir_all(real.join("scripts")).unwrap();
    std::fs::create_dir_all(real.join("sb")).unwrap();
    std::fs::write(real.join("scripts/driver.py"), "").unwrap();
    let link = tmp.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let dir = Sandbox::new("probe-test").unwrap();
    let log = dir.root().join("probe.log");
    let missing = [
        link.join("scripts/__pycache__/driver.cpython-312.pyc"),
        link.join("sb/__pycache__/gone.cpython-312.pyc"),
    ];
    let mut text = "probe\tstart\n".to_owned();
    for p in &missing {
        text.push_str(&format!("r\t{}\n", p.display()));
    }
    std::fs::write(&log, text).unwrap();
    let py = Python {
        interpreter: PathBuf::from("python3"),
        prefix: Vec::new(),
        dir,
        log,
    };
    let reads = probe_reads(
        &py,
        &link.join("scripts/driver.py"),
        &link.join("sb"),
        &Snapshot::new(),
        &BTreeMap::new(),
    );
    assert_eq!(reads.unwrap(), Vec::<String>::new());
}

/// #12471: a missing file outside the sandbox and the script dir is still
/// an outside read after the symlinked prefix is resolved.
#[test]
fn probe_still_refuses_a_missing_lookup_outside_the_sandbox() {
    let tmp = tempfile::tempdir().unwrap();
    let real = tmp.path().join("real");
    std::fs::create_dir_all(real.join("scripts")).unwrap();
    std::fs::create_dir_all(real.join("sb")).unwrap();
    std::fs::create_dir_all(real.join("live")).unwrap();
    std::fs::write(real.join("scripts/driver.py"), "").unwrap();
    let link = tmp.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let dir = Sandbox::new("probe-test").unwrap();
    let log = dir.root().join("probe.log");
    let text = format!(
        "probe\tstart\nr\t{}\n",
        link.join("live/state.json").display()
    );
    std::fs::write(&log, text).unwrap();
    let py = Python {
        interpreter: PathBuf::from("python3"),
        prefix: Vec::new(),
        dir,
        log,
    };
    let err = probe_reads(
        &py,
        &link.join("scripts/driver.py"),
        &link.join("sb"),
        &Snapshot::new(),
        &BTreeMap::new(),
    )
    .unwrap_err();
    assert!(
        matches!(err, super::ReplayError::External { count: 1, .. }),
        "{err}"
    );
}
