//! A pseudo-terminal, and the `trusty-computer` CLI run with one as its `/dev/tty` (#12942).
//!
//! Why: the grant prompt reads the dialog code from `/dev/tty`; only a real
//! terminal shows what the operator sees, including the echo of what they type.
//! What: [`Pty::open`] wraps `openpty`. [`TtyCli::spawn`] starts the CLI in a
//! new session whose controlling terminal is the pty, and keeps everything
//! written to the terminal in a transcript.
//! Test: `tests/grant_prompt.rs`.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// One pseudo-terminal pair.
pub struct Pty {
    pub master: File,
    pub slave: File,
}

impl Pty {
    /// A new pair with the default (canonical, echoing) mode.
    pub fn open() -> Pty {
        let (mut master, mut slave) = (-1, -1);
        // SAFETY: both out-pointers are valid; the optional arguments are null.
        let rc = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(rc, 0, "openpty: {}", io::Error::last_os_error());
        // SAFETY: openpty returned two open descriptors this process owns.
        unsafe {
            Pty {
                master: File::from_raw_fd(master),
                slave: File::from_raw_fd(slave),
            }
        }
    }
}

/// The CLI running on a pty.
pub struct TtyCli {
    child: Child,
    master: File,
    transcript: Arc<Mutex<Vec<u8>>>,
    reader: JoinHandle<()>,
}

impl TtyCli {
    /// Run `trusty-computer --state <state> <args>` with the pty as its controlling terminal.
    pub fn spawn(state: &std::path::Path, args: &[&str]) -> TtyCli {
        let pty = Pty::open();
        let slave = pty.slave.as_raw_fd();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_trusty-computer"));
        cmd.arg("--state").arg(state).args(args);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // SAFETY: setsid and ioctl are async-signal-safe and touch no parent state.
        unsafe {
            cmd.pre_exec(move || {
                if libc::setsid() < 0 || libc::ioctl(slave, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = cmd.spawn().expect("spawn trusty-computer");
        drop(pty.slave);
        let transcript = Arc::new(Mutex::new(Vec::new()));
        let mut read_end = pty.master.try_clone().expect("clone master");
        let sink = Arc::clone(&transcript);
        let reader = std::thread::spawn(move || {
            let mut buf = [0u8; 512];
            // Ends on EIO once the CLI exits and the last slave descriptor closes.
            while let Ok(n @ 1..) = read_end.read(&mut buf) {
                sink.lock()
                    .expect("transcript")
                    .extend_from_slice(&buf[..n]);
            }
        });
        TtyCli {
            child,
            master: pty.master,
            transcript,
            reader,
        }
    }

    /// Everything written to the terminal so far.
    pub fn screen(&self) -> String {
        String::from_utf8_lossy(&self.transcript.lock().expect("transcript")).into_owned()
    }

    /// Wait (at most 15 s) until the terminal shows a prompt ending in `": "`.
    pub fn wait_for_prompt(&self) -> String {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let screen = self.screen();
            if screen.ends_with(": ") {
                return screen;
            }
            assert!(Instant::now() < deadline, "no prompt; screen: {screen:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Type `text` at the terminal.
    pub fn type_line(&mut self, text: &str) {
        self.master
            .write_all(format!("{text}\n").as_bytes())
            .expect("type at the pty");
    }

    /// Wait for the CLI to exit; answers its output and the whole terminal transcript.
    pub fn finish(self) -> (Output, String) {
        let out = self.child.wait_with_output().expect("trusty-computer exit");
        drop(self.master);
        self.reader.join().expect("pty reader");
        let screen =
            String::from_utf8_lossy(&self.transcript.lock().expect("transcript")).into_owned();
        (out, screen)
    }
}

/// True when `hay` holds `code` with no digit right before or after it.
///
/// A bare substring check would match inside a timestamp; a six-digit code is
/// a leak only as its own token.
pub fn has_token(hay: &str, code: &str) -> bool {
    hay.match_indices(code).any(|(i, _)| {
        let before = hay[..i].chars().next_back();
        let after = hay[i + code.len()..].chars().next();
        !before.is_some_and(|c| c.is_ascii_digit()) && !after.is_some_and(|c| c.is_ascii_digit())
    })
}
