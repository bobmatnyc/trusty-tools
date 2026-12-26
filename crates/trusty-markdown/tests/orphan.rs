//! #13950: SIGKILL of the CLI or of `trusty-markdown mcp` leaves no
//! converter worker behind. The hosts and the worker are the real binaries.
//!
//! What: `--worker` names a script that records its process id and execs the
//! real worker with stdin from a FIFO this test holds open. So the worker
//! says hello to its host, then its converting thread blocks for good: the
//! host's own closed pipe can never wake it. Closing the FIFO ends the
//! worker, so a failed test leaves no process either.
#![cfg(all(unix, feature = "worker-tests"))]

mod common;

use std::fs::File;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::json;

/// Bound on every wait; the worker's own watch takes about half a second.
const LIMIT: Duration = Duration::from_secs(10);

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

/// Whether `fifo` holds bytes nobody has read.
fn unread(fifo: &File) -> bool {
    let mut poll = libc::pollfd {
        fd: fifo.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: `poll` points at one valid pollfd for the whole call.
    unsafe { libc::poll(&mut poll, 1, 0) > 0 }
}

/// The `--worker` script and the FIFO the real worker reads.
struct Blocked {
    script: PathBuf,
    pid_file: PathBuf,
    fifo: File,
}

impl Blocked {
    fn new(dir: &Path) -> Self {
        let (script, pid_file, path) = (dir.join("worker"), dir.join("pid"), dir.join("fifo"));
        let made = Command::new("mkfifo").arg(&path).status().unwrap();
        assert!(made.success());
        // Read and write, so neither this open nor the worker's blocks.
        let fifo = File::options().read(true).write(true).open(&path).unwrap();
        let text = format!(
            "#!/bin/sh\necho $$ > '{}'\nexec '{}' < '{}'\n",
            pid_file.display(),
            common::worker().display(),
            path.display()
        );
        std::fs::write(&script, text).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        Blocked {
            script,
            pid_file,
            fifo,
        }
    }

    /// Waits until the worker has said hello and blocks reading a document
    /// that never comes; returns its process id.
    fn wait_until_stuck(&mut self) -> String {
        // The worker reads stdin only after its hello, so a header that has
        // left the FIFO proves the hello is out. Its 9 bytes never follow.
        self.fifo
            .write_all(b"{\"id\":0,\"format\":\"html\",\"len\":9}\n")
            .unwrap();
        assert!(wait_for(|| !unread(&self.fifo)), "no worker read the FIFO");
        let pid = std::fs::read_to_string(&self.pid_file).unwrap();
        pid.trim().to_string()
    }
}

/// Kills and reaps the host when the test ends in any way.
struct Host(Child);

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

// One test for both hosts: the script is written while no other test in this
// process forks, so Linux never sees it as `Text file busy`.
#[test]
fn a_stuck_worker_exits_when_the_cli_or_the_mcp_server_is_killed() {
    let mut left = Vec::new();
    for mcp in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        // Dropped before `dir` and after `host`: that ends the worker.
        let mut blocked = Blocked::new(dir.path());
        std::fs::copy(common::survey("html"), dir.path().join("a.html")).unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_trusty-markdown"));
        cmd.current_dir(dir.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if mcp {
            cmd.arg("mcp");
        } else {
            cmd.arg("a.html");
        }
        cmd.arg("--worker").arg(&blocked.script);
        let mut host = Host(cmd.spawn().unwrap());
        if mcp {
            let call = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params":
                {"name": trusty_markdown::mcp::TOOL, "arguments": {"path": "a.html"}}});
            writeln!(host.0.stdin.as_mut().unwrap(), "{call}").unwrap();
        }
        let pid = blocked.wait_until_stuck();
        assert!(running(&pid), "mcp={mcp}: the worker is stuck, not gone");

        host.0.kill().unwrap(); // SIGKILL
        host.0.wait().unwrap();
        if !wait_for(|| !running(&pid)) {
            left.push(format!("mcp={mcp}: worker {pid}"));
        }
    }
    assert!(
        left.is_empty(),
        "still running {LIMIT:?} after the host was killed: {left:?}"
    );
}
