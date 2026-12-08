//! #12153: `FakeDir` stubs are installed with no write fd open in this
//! process, keep the pre-fix bytes and mode, and fail closed when `cp` fails.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::super::install::{INSTALL_STEP, install_with};
use super::*;

fn answers() -> BTreeMap<String, Vec<FakeAnswer>> {
    let ok = FakeAnswer {
        argv: None,
        stdout: "ok\n".into(),
        stderr: String::new(),
        exit: 0,
        rpc: None,
    };
    BTreeMap::from([("gh".to_owned(), vec![ok])])
}

fn same(s: &str) -> String {
    s.to_owned()
}

/// The stub names in `dir`, sorted; a leftover staged file shows up here.
fn names(dir: &Path) -> Vec<String> {
    let mut out: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    out.sort();
    out
}

#[test]
fn fake_dir_stubs_exec_while_a_sibling_thread_forks() {
    // Forkers whose children sleep before exec, holding every fd they
    // inherited; a stub written in-process is then busy when exec'd.
    let stop = Arc::new(AtomicBool::new(false));
    let forkers: Vec<_> = (0..8)
        .map(|_| {
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let mut cmd = Command::new("/bin/true");
                    // SAFETY: the hook calls only usleep, which is
                    // async-signal-safe, between fork and exec.
                    unsafe {
                        cmd.pre_exec(|| {
                            libc::usleep(5_000);
                            Ok(())
                        });
                    }
                    let _ = cmd.status();
                }
            })
        })
        .collect();
    let mut failed = Vec::new();
    for round in 0..30 {
        let fakes = FakeDir::new(&answers(), &same).unwrap();
        for name in names(fakes.bin()) {
            if let Err(e) = Command::new(fakes.bin().join(&name)).output() {
                failed.push(format!("round {round} {name}: {e}"));
            }
        }
    }
    stop.store(true, Ordering::Relaxed);
    for f in forkers {
        f.join().unwrap();
    }
    assert!(failed.is_empty(), "stub exec failed: {failed:?}");
}

#[test]
fn fake_dir_stubs_keep_their_bytes_and_mode_0755() {
    let stubs = answers();
    let fakes = FakeDir::new(&stubs, &same).unwrap();
    // The pre-fix writer, verbatim: `fs::write` then chmod 0755.
    let old = tempfile::tempdir().unwrap();
    let log = fakes.log.to_string_lossy().into_owned();
    let traps = GUARDED.iter().filter(|g| !stubs.contains_key(**g));
    let scripts = stubs
        .iter()
        .map(|(n, a)| (n.as_str(), stub(n, a, &log, &same)))
        .chain(traps.map(|n| (*n, trap(n, &log))));
    for (name, script) in scripts {
        let path = old.path().join(name);
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    assert_eq!(names(fakes.bin()), names(old.path()));
    for name in names(old.path()) {
        let (new, was) = (fakes.bin().join(&name), old.path().join(&name));
        assert_eq!(std::fs::read(&new).unwrap(), std::fs::read(&was).unwrap());
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o7777;
        assert_eq!((mode(&new), mode(&was)), (0o755, 0o755), "{name}");
    }
}

fn missing_cp(path: &Path, contents: &[u8]) -> Result<(), ReplayError> {
    install_with(Path::new("/nonexistent-12153/cp"), path, contents)
}

fn failing_cp(path: &Path, contents: &[u8]) -> Result<(), ReplayError> {
    install_with(Path::new("/usr/bin/false"), path, contents)
}

#[test]
fn a_missing_or_failing_cp_is_an_install_error_with_no_stub_left() {
    for cp in [missing_cp as Installer, failing_cp] {
        match FakeDir::build(&answers(), &same, cp) {
            Err(ReplayError::Io { what, .. }) => assert_eq!(what, INSTALL_STEP),
            Err(e) => panic!("wrong error: {e}"),
            Ok(_) => panic!("a cp failure was ignored"),
        }
    }
    // A file already at the final path must not survive a failed install,
    // so a version that ignores cp's exit status fails here.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("gh");
    std::fs::write(&path, "partial").unwrap();
    match failing_cp(&path, b"#!/bin/sh\nexit 0\n") {
        Err(ReplayError::Io { what, .. }) => assert_eq!(what, INSTALL_STEP),
        Err(e) => panic!("wrong error: {e}"),
        Ok(()) => panic!("a cp exit failure was ignored"),
    }
    assert!(names(dir.path()).is_empty(), "{:?}", names(dir.path()));
}
