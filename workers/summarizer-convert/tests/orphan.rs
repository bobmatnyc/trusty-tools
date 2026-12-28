//! #13950: a killed host leaves no worker behind, and a live one keeps its
//! worker.
//!
//! The host is a real process, `trusty-summarizer` (built into this target
//! directory; see `tests/sizes.rs`), or this test process. The worker is
//! `examples/stand_in_worker.rs`: its watch is the real worker's
//! (`trusty_summarizer::worker::watch`), and its converting thread can be
//! made to hang. The real binary, under the `trusty-markdown` hosts, is in
//! `crates/trusty-markdown/tests/orphan.rs`.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use trusty_summarizer::convert::{ConvertInput, Converter};
use trusty_summarizer::{ConvertConfig, WorkerConverter};

const REAL: &str = env!("CARGO_BIN_EXE_trusty-summarizer-convert");

/// Bound on every wait; the worker's own watch takes about half a second.
const LIMIT: Duration = Duration::from_secs(10);

/// `name` in this target directory, which Cargo's final artifacts share.
fn built(name: &str) -> PathBuf {
    let path = Path::new(REAL).with_file_name(name);
    assert!(
        path.is_file(),
        "{} is not built; see README.md, \"Build and test\"",
        path.display()
    );
    path
}

/// Polls `done` until it is true or [`LIMIT`] passes; returns the last answer.
fn wait_for(mut done: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + LIMIT;
    loop {
        if done() {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Whether process `pid` runs; a zombie does not.
fn running(pid: &str) -> bool {
    let out = Command::new("ps")
        .args(["-o", "stat=", "-p", pid])
        .output()
        .unwrap();
    let stat = String::from_utf8_lossy(&out.stdout);
    !stat.trim().is_empty() && !stat.trim().starts_with('Z')
}

/// The host and its worker, both ended when the test ends in any way.
struct Pair {
    host: Child,
    worker: Option<String>,
}

impl Drop for Pair {
    fn drop(&mut self) {
        let _ = self.host.kill();
        let _ = self.host.wait();
        if let Some(pid) = self.worker.as_deref().filter(|p| running(p)) {
            let _ = Command::new("kill").args(["-KILL", pid]).status();
        }
    }
}

#[test]
fn a_worker_stuck_in_a_document_exits_when_its_host_is_killed() {
    let tmp = tempfile::tempdir().unwrap();
    let pid_file = tmp.path().join("worker.pid");
    let doc = tmp.path().join("a.html");
    std::fs::write(&doc, format!("hang:{}", pid_file.display())).unwrap();
    let config = tmp.path().join("config.toml");
    let stand_in = built("examples/stand_in_worker");
    std::fs::write(&config, format!("[convert]\nworker = {stand_in:?}\n")).unwrap();
    let host = Command::new(built("trusty-summarizer"))
        .current_dir(tmp.path())
        .env_remove("TRUSTY_SUMMARIZER_CONFIG")
        // #13629: no session, so no row reaches the operator's ledger.
        .env_remove("CLAUDE_CODE_SESSION_ID")
        .arg("--config")
        .arg(&config)
        .args(["summarize", "--no-warm", "--no-cache"])
        .arg(&doc)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut pair = Pair { host, worker: None };
    // The worker writes its pid from the converting thread, then hangs there.
    let started = wait_for(|| {
        let text = std::fs::read_to_string(&pid_file).unwrap_or_default();
        pair.worker = text.strip_suffix('\n').map(str::to_string);
        pair.worker.is_some()
    });
    assert!(started, "the worker did not get the document");
    let pid = pair.worker.clone().unwrap();
    assert!(running(&pid), "the worker is stuck, not gone");

    pair.host.kill().unwrap(); // SIGKILL
    pair.host.wait().unwrap();
    assert!(
        wait_for(|| !running(&pid)),
        "worker {pid} still runs {LIMIT:?} after its host was killed"
    );
}

/// The watch is tied to the host process, not to the thread that started the
/// worker (Linux's `PR_SET_PDEATHSIG` is), so a pooled worker lives on.
#[test]
fn a_live_host_keeps_a_worker_whose_starting_thread_ended() {
    let converter = WorkerConverter::new(&ConvertConfig {
        worker: Some(built("examples/stand_in_worker")),
        workers: 1,
        ..ConvertConfig::default()
    });
    let convert = || {
        let input = ConvertInput {
            path: Path::new("a.html"),
            bytes: b"pid",
            format: "html",
        };
        converter.convert(&input).unwrap()
    };
    let first = std::thread::scope(|s| s.spawn(convert).join().unwrap());
    let pid = first.strip_prefix("pid ").unwrap();
    // Longer than several looks of the watch.
    let end = Instant::now() + Duration::from_secs(2);
    while Instant::now() < end {
        assert!(running(pid), "worker {pid} left a live host");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(convert(), first, "the same worker serves the next document");
}
