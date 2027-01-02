//! What `setup` needs from the Mac, behind one seam (#14847).
//!
//! Why: the real launchd domain, clipboard, `tm` and terminal must stay out of
//! every test, so [`crate::setup`] reaches them only through [`Machine`]. Files
//! and sockets are not here: they live under the `Layout`'s temp folders in a test.
//! What: [`Machine`] and its real form [`ThisMac`]; [`BrokerProcess`], which
//! tells an old build from a current one.
//! Test: `tests/setup.rs` runs every step over a fake; the unit tests below.

use std::io::{self, IsTerminal as _, Write as _};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::codesign::{Codesign as _, SystemCodesign};
use crate::launchd::{Launchctl, Outcome, SystemLaunchctl};

/// The process that answers on `operator.sock`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrokerProcess {
    /// Its executable, symlinks resolved.
    pub exe: PathBuf,
    /// When it started.
    pub started: SystemTime,
}

impl BrokerProcess {
    /// True when this process runs the file `exe` as it was last changed at `changed`.
    ///
    /// Why: an older broker tells no version, and `--version` reads the file on
    /// disk, so such a broker that outlived an upgrade is known only by its age.
    /// Test: `a_broker_older_than_its_file_is_an_old_build`.
    pub fn runs(&self, exe: &Path, changed: SystemTime) -> bool {
        self.exe == exe && self.started >= changed
    }
}

/// When the file at `exe` was last put in place or signed.
///
/// What: its status-change time, which, unlike the modification time, an
/// installer cannot carry over from an archive or a build folder.
/// Test: `a_replaced_file_has_a_new_change_time`.
pub fn changed(exe: &Path) -> io::Result<SystemTime> {
    let meta = std::fs::metadata(exe)?;
    let secs = u64::try_from(meta.ctime()).unwrap_or(0);
    let nanos = u32::try_from(meta.ctime_nsec()).unwrap_or(0);
    Ok(UNIX_EPOCH + Duration::new(secs, nanos))
}

/// The machine around `setup`. No method signs, revokes or unpairs.
pub trait Machine {
    /// Runs `launchctl`.
    fn launchctl(&self) -> &dyn Launchctl;
    /// Whether `exe` carries the release signature; reads only.
    fn signed(&self, exe: &Path) -> bool;
    /// The process behind `state/operator.sock`.
    fn broker(&self, state: &Path) -> io::Result<BrokerProcess>;
    /// The pid behind `state/operator.sock` and when it started. It needs no answer
    /// of the broker and, unlike [`Machine::broker`], not its replaced file (#14979).
    fn listener(&self, state: &Path) -> io::Result<(i32, SystemTime)>;
    /// Whether a person is at a terminal.
    fn interactive(&self) -> bool;
    /// Print one line.
    fn say(&self, line: &str);
    /// Ask and read one line; `None` when the input has ended.
    fn ask(&self, question: &str) -> Option<String>;
    /// Put `text` on the clipboard.
    fn copy(&self, text: &str) -> io::Result<()>;
    /// Run `tm` with `args`; an error when there is no `tm`.
    fn tm(&self, args: &[&str]) -> io::Result<Outcome>;
    /// Wait.
    fn pause(&self, time: Duration);
}

/// The real Mac.
#[derive(Debug, Default, Clone, Copy)]
pub struct ThisMac;

impl Machine for ThisMac {
    fn launchctl(&self) -> &dyn Launchctl {
        &SystemLaunchctl
    }

    fn signed(&self, exe: &Path) -> bool {
        SystemCodesign.verify(exe).unwrap_or(false)
    }

    fn broker(&self, state: &Path) -> io::Result<BrokerProcess> {
        broker_process(state)
    }

    fn listener(&self, state: &Path) -> io::Result<(i32, SystemTime)> {
        listening(state)
    }

    fn interactive(&self) -> bool {
        io::stdin().is_terminal() && io::stdout().is_terminal()
    }

    fn say(&self, line: &str) {
        // A closed output must not stop an install half-way, as `println!` would.
        let _ = writeln!(io::stdout(), "{line}");
    }

    fn ask(&self, question: &str) -> Option<String> {
        let mut out = io::stdout();
        let _ = write!(out, "{question}");
        let _ = out.flush();
        let mut line = String::new();
        match io::stdin().read_line(&mut line) {
            Ok(n) if n > 0 => Some(line.trim().to_owned()),
            _ => None,
        }
    }

    fn copy(&self, text: &str) -> io::Result<()> {
        let mut child = Command::new("/usr/bin/pbcopy")
            .env("LC_CTYPE", "UTF-8")
            .stdin(Stdio::piped())
            .spawn()?;
        let wrote = match child.stdin.take() {
            Some(mut pipe) => pipe.write_all(text.as_bytes()),
            None => Err(io::Error::other("no pipe to pbcopy")),
        };
        let status = child.wait()?;
        wrote?;
        if status.success() {
            Ok(())
        } else {
            Err(io::Error::other("pbcopy failed"))
        }
    }

    fn tm(&self, args: &[&str]) -> io::Result<Outcome> {
        let out = Command::new("tm")
            .args(args)
            .stdin(Stdio::null())
            .output()?;
        Ok(Outcome {
            code: out.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }

    fn pause(&self, time: Duration) {
        std::thread::sleep(time);
    }
}

#[cfg(target_os = "macos")]
fn broker_process(state: &Path) -> io::Result<BrokerProcess> {
    let (pid, started) = listening(state)?;
    Ok(BrokerProcess {
        exe: crate::peer_darwin::process_exe(pid)?,
        started,
    })
}

#[cfg(target_os = "macos")]
fn listening(state: &Path) -> io::Result<(i32, SystemTime)> {
    let wire = std::os::unix::net::UnixStream::connect(state.join("operator.sock"))?;
    let pid = crate::peer_darwin::kernel_pid(&wire)?;
    Ok((pid, process_started(pid)?))
}

#[cfg(not(target_os = "macos"))]
fn broker_process(_state: &Path) -> io::Result<BrokerProcess> {
    Err(io::Error::other("setup requires macOS"))
}

#[cfg(not(target_os = "macos"))]
fn listening(_state: &Path) -> io::Result<(i32, SystemTime)> {
    Err(io::Error::other("setup requires macOS"))
}

/// The start time of `pid`, from the kernel.
#[cfg(target_os = "macos")]
fn process_started(pid: i32) -> io::Result<SystemTime> {
    // SAFETY: `proc_bsdinfo` is plain integers and byte arrays; all zero is a valid value.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: the buffer is `size` writable bytes of the type this flavor fills.
    let n =
        unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size) };
    if n != size {
        return Err(io::Error::other("cannot read the broker's start time"));
    }
    let since =
        Duration::from_secs(info.pbi_start_tvsec) + Duration::from_micros(info.pbi_start_tvusec);
    Ok(UNIX_EPOCH + since)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_broker_older_than_its_file_is_an_old_build() {
        let at = |s| UNIX_EPOCH + Duration::from_secs(s);
        let exe = Path::new("/opt/bin/trusty-browser");
        let p = BrokerProcess {
            exe: exe.to_path_buf(),
            started: at(100),
        };
        assert!(p.runs(exe, at(99)) && p.runs(exe, at(100)));
        assert!(
            !p.runs(exe, at(101)),
            "the file was replaced after the start"
        );
        assert!(!p.runs(Path::new("/other/trusty-browser"), at(99)));
    }

    #[test]
    fn a_replaced_file_has_a_new_change_time() {
        let dir = tempfile::tempdir().expect("dir");
        let (exe, new) = (dir.path().join("exe"), dir.path().join("new"));
        std::fs::write(&exe, "1").expect("write");
        let before = changed(&exe).expect("stat");
        std::thread::sleep(Duration::from_millis(20));
        // An installer that keeps an old modification time.
        let file = std::fs::File::create(&new).expect("create");
        file.set_modified(UNIX_EPOCH).expect("old mtime");
        std::fs::rename(&new, &exe).expect("rename");
        assert!(changed(&exe).expect("stat") > before);
    }

    /// #14978: the real lookup that decides every restart, over this process's own socket.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_broker_lookup_names_the_process_that_listens() {
        let dir = tempfile::tempdir().expect("dir");
        assert!(ThisMac.broker(dir.path()).is_err(), "nobody listens");
        let sock = dir.path().join("operator.sock");
        let _listener = std::os::unix::net::UnixListener::bind(sock).expect("bind");
        let p = ThisMac.broker(dir.path()).expect("the listener");
        let exe = std::env::current_exe().and_then(|e| e.canonicalize());
        assert_eq!(p.exe, exe.expect("exe"));
        assert!(p.started < SystemTime::now(), "{:?}", p.started);
        assert!(p.runs(&p.exe, p.started));
        let (pid, started) = ThisMac.listener(dir.path()).expect("the listener");
        assert_eq!(pid, std::process::id() as i32);
        assert_eq!(started, p.started);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_kernel_names_this_process_and_its_start() {
        let started = process_started(std::process::id() as i32).expect("started");
        let age = SystemTime::now().duration_since(started).expect("past");
        assert!(age < Duration::from_secs(24 * 3600), "{age:?}");
        assert!(process_started(i32::MAX).is_err());
    }
}
