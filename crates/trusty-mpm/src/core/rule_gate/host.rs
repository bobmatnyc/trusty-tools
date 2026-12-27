//! Processes, files and folders of the host, each with a limit.
//!
//! Why: the policy, the artifact and the candidate are not trusted, so none of
//! them may stall the gate, fill its memory or outlive it.
//! What: [`run`] ends the whole process group of a tool and limits its output;
//! [`read_regular`] and [`open_regular`] refuse a pipe or a device;
//! [`private_dir`] makes a temporary folder only the caller can enter;
//! [`program`] finds a tool in fixed folders only.
//! Test: this file's unit tests; `code_left_running_cannot_write_a_record`.

use std::fs::File;
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::time::Duration;

use super::error::{GateError, tool};
use super::stop;
use crate::core::bounded_proc::{RawRules, run_bounded_raw};

/// The folders tools are taken from. The caller's `PATH` is not used: an empty
/// or relative entry in it would name the candidate's own folder.
pub const TOOL_FOLDERS: [&str; 4] = ["/usr/bin", "/bin", "/usr/local/bin", "/opt/homebrew/bin"];

/// How much of a tool's stderr an error shows, in characters.
const SHOWN_STDERR: usize = 2000;

/// What an ended tool left behind.
#[derive(Debug)]
pub struct Ended {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    /// The start of stderr, as text.
    pub stderr: String,
}

/// Run `cmd` for at most `limit` and `max_output` bytes per stream.
///
/// What: a run that is too long, prints too much, is stopped by a signal, or
/// leaves a member of its process group running is a tool error.
pub fn run(
    name: &str,
    cmd: Command,
    input: Option<Vec<u8>>,
    limit: Duration,
    max_output: u64,
) -> Result<Ended, GateError> {
    let rules = RawRules {
        max_output: Some(max_output),
        end_group: true,
        stop: Some(stop::requested),
    };
    let out = run_bounded_raw(cmd, input, limit, rules);
    stop::proceed()?;
    let out = out.map_err(|e| tool(format!("{name} {e}")))?;
    if out.group_alive {
        return Err(tool(format!("{name} left a process that cannot be ended")));
    }
    if out.overflow {
        return Err(tool(format!("{name} printed more than {max_output} bytes")));
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    Ok(Ended {
        status: out.status,
        stdout: out.stdout,
        stderr: stderr.trim().chars().take(SHOWN_STDERR).collect(),
    })
}

/// The absolute path of `name` in [`TOOL_FOLDERS`].
pub fn program(name: &str) -> Result<PathBuf, GateError> {
    TOOL_FOLDERS
        .iter()
        .map(|folder| Path::new(folder).join(name))
        .find(|path| path.is_file())
        .ok_or_else(|| tool(format!("{name} is in none of {}", TOOL_FOLDERS.join(", "))))
}

/// Open `path` if it is a regular file, or a link to one.
///
/// What: opened without waiting, so a named pipe cannot stall the call.
/// Test: `only_a_regular_file_is_read`.
pub fn open_regular(path: &Path) -> io::Result<File> {
    let mut options = File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    if file.metadata()?.is_file() {
        Ok(file)
    } else {
        Err(io::Error::other("not a regular file"))
    }
}

/// The bytes of the regular file at `path`.
pub fn read_regular(path: &Path) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    open_regular(path)?.read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// A temporary folder with mode 0700, removed when dropped.
///
/// Test: `a_private_folder_is_closed_to_others`.
pub fn private_dir() -> Result<tempfile::TempDir, GateError> {
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    builder
        .tempdir()
        .map_err(|e| tool(format!("no temporary folder: {e}")))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn only_a_regular_file_is_read() {
        let dir = private_dir().expect("folder");
        let file = dir.path().join("file");
        std::fs::write(&file, b"x").expect("write");
        assert_eq!(read_regular(&file).expect("read"), b"x");

        let pipe = dir.path().join("pipe");
        let made = Command::new("mkfifo").arg(&pipe).status().expect("mkfifo");
        assert!(made.success());
        for other in [pipe.as_path(), Path::new("/dev/zero"), dir.path()] {
            let error = read_regular(other).expect_err("refused");
            assert!(error.to_string().contains("not a regular file"), "{error}");
        }
    }

    #[test]
    fn a_private_folder_is_closed_to_others() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = private_dir().expect("folder");
        let mode = dir
            .path()
            .metadata()
            .expect("metadata")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    #[test]
    fn too_much_output_is_a_tool_error() {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "printf 12345"]);
        let error = run("toy", cmd, None, Duration::from_secs(20), 4).expect_err("too much");
        assert_eq!(error.to_string(), "ERROR: toy printed more than 4 bytes");
    }

    #[test]
    fn a_tool_outside_the_fixed_folders_is_not_found() {
        assert!(program("git").expect("git").is_absolute());
        assert_eq!(program("no-such-tool").expect_err("none").exit_code(), 2);
    }
}
