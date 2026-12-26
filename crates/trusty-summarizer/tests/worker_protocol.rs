//! #13965: the host against a worker from trusty-summarizer 0.2.2.
//!
//! Why: protocol 1 is kept under the additive-field rule (`worker::proto`,
//! "Versioning"). A 0.2.2 worker ignores a request's `output` field and
//! answers plain text, so a Markdown host must refuse it at the hello, and a
//! plain host must keep using it.
//!
//! What: the 0.2.2 worker is a shell stub, not a build of the tag (that
//! needs Xberg and rustc 1.98). It is faithful to 0.2.2's hello and request
//! handling: it prints the exact hello line 0.2.2 writes, reads each request
//! header taking only `id` and `len` (0.2.2's `Request` ignores other keys),
//! reads `len` bytes and answers `ok` with them as the text. It also appends
//! each header to `requests.log`, so a test can see whether a document was
//! sent at all.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use trusty_summarizer::convert::{ConvertInput, Converter};
use trusty_summarizer::worker::proto::{Hello, OutputKind};
use trusty_summarizer::{ConvertConfig, WorkerConverter, worker};

/// The hello line `trusty-summarizer-convert` 0.2.2 writes, verbatim.
const V022_HELLO: &str =
    r#"{"hello":"trusty-summarizer-convert","converter":"xberg-1.3.10+w1","protocol":1}"#;

/// Writes the 0.2.2 stub worker into `dir` and returns its path.
fn v022_worker(dir: &Path) -> PathBuf {
    let log = dir.join("requests.log");
    let script = format!(
        "#!/bin/sh\n\
         printf '%s\\n' '{V022_HELLO}'\n\
         while read -r line; do\n\
         printf '%s\\n' \"$line\" >> '{log}'\n\
         id=${{line#*\\\"id\\\":}}; id=${{id%%[,\\}}]*}}\n\
         len=${{line#*\\\"len\\\":}}; len=${{len%%[,\\}}]*}}\n\
         body=$(/usr/bin/head -c \"$len\")\n\
         printf '{{\"status\":\"ok\",\"id\":%s,\"text\":\"%s\"}}\\n' \"$id\" \"$body\"\n\
         done\n",
        log = log.display()
    );
    let path = dir.join("trusty-summarizer-convert");
    write_executable(&path, &script);
    path
}

/// Why (#13965): on Linux, `std::fs::write` here gave `Text file busy`
/// (ETXTBSY) at the exec. While this process held the stub open for
/// writing, a parallel test forked a child. That child kept a copy of the
/// write fd until its own exec, and Linux refuses to exec a file that any
/// process has open for writing. Close-on-exec, fsync, or a rename do not
/// help: the fd still exists in the forked child, on the same inode.
/// What: writes `content` to `path` through a `cat` child process, waits for
/// it to exit, then sets mode 0755. This process never opens `path` for
/// writing, so no fork of it can inherit a write fd, and the `cat` process
/// has exited before any exec.
/// Test: `a_stub_written_beside_concurrent_forks_always_execs`
fn write_executable(path: &Path, content: &str) {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut cat = Command::new("/bin/sh")
        .args(["-c", "cat > \"$1\"", "sh"])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = cat.stdin.take().unwrap();
    stdin.write_all(content.as_bytes()).unwrap();
    drop(stdin);
    assert!(cat.wait().unwrap().success(), "writing {}", path.display());
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// #13965: the stub writer against the race that made the Linux CI gate red.
/// Eight threads each write a fresh stub and exec it at once, 10 times, so
/// every exec has sibling threads forking around it. With `std::fs::write`
/// this fails on Linux with `Text file busy`; macOS has no ETXTBSY for this
/// case, so only a Linux run can show the old failure.
#[test]
fn a_stub_written_beside_concurrent_forks_always_execs() {
    let tmp = tempfile::tempdir().unwrap();
    std::thread::scope(|s| {
        for t in 0..8 {
            let dir = tmp.path();
            s.spawn(move || {
                for i in 0..10 {
                    let stub = dir.join(format!("stub-{t}-{i}"));
                    write_executable(&stub, "#!/bin/sh\nexit 0\n");
                    let status = std::process::Command::new(&stub).status();
                    assert!(
                        status.as_ref().is_ok_and(|s| s.success()),
                        "{}: {status:?}",
                        stub.display()
                    );
                }
            });
        }
    });
}

fn config(worker: &Path) -> ConvertConfig {
    ConvertConfig {
        worker: Some(worker.to_path_buf()),
        workers: 1,
        ..ConvertConfig::default()
    }
}

fn convert(converter: &WorkerConverter) -> trusty_summarizer::Result<String> {
    converter.convert(&ConvertInput {
        path: Path::new("a.html"),
        bytes: b"hello",
        format: "html",
    })
}

fn requests(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("requests.log")).unwrap_or_default()
}

/// The stub's hello is this build's hello with no `outputs`. When protocol
/// or converter name changes, this fails, and the stub, this file and the
/// decision in `worker::proto` must be revisited together.
#[test]
fn the_v022_hello_is_this_build_without_outputs() {
    let parsed: Hello = serde_json::from_str(V022_HELLO).unwrap();
    assert_eq!(
        parsed,
        Hello {
            outputs: Vec::new(),
            ..Hello::current()
        }
    );
}

/// Regression (#13965): at the #13950 head the host accepted a 0.2.2 hello
/// for Markdown and sent it the document; the plain answer was caught only
/// afterwards. Now the hello is refused and no document is sent.
#[test]
fn a_markdown_host_refuses_a_v022_worker_at_the_hello() {
    let tmp = tempfile::tempdir().unwrap();
    let stub = v022_worker(tmp.path());
    let md = WorkerConverter::with_output(&config(&stub), OutputKind::Markdown);
    let err = convert(&md).unwrap_err();
    assert_eq!(err.kind(), "worker_protocol", "{err}");
    let msg = err.to_string();
    assert!(
        msg.contains("not the Markdown output asked for") && msg.contains("0.2.2"),
        "{msg}"
    );
    assert_eq!(requests(tmp.path()), "", "a document was sent: {msg}");
}

/// #14382: a worker from before the memory limit ignores the setting and
/// converts as it did, without a limit.
#[test]
fn a_worker_without_a_memory_limit_still_converts() {
    let tmp = tempfile::tempdir().unwrap();
    let stub = v022_worker(tmp.path());
    let plain = WorkerConverter::new(&ConvertConfig {
        memory_limit_mb: 1,
        ..config(&stub)
    });
    assert_eq!(convert(&plain).unwrap(), "hello");
}

/// Plain text, the summarizer's use, keeps working with a 0.2.2 worker: the
/// reason protocol 1 was kept rather than bumped.
#[test]
fn a_plain_host_still_uses_a_v022_worker() {
    let tmp = tempfile::tempdir().unwrap();
    let stub = v022_worker(tmp.path());
    assert_eq!(worker::probe(&config(&stub)).unwrap(), stub);
    let plain = WorkerConverter::new(&config(&stub));
    assert_eq!(convert(&plain).unwrap(), "hello");
    assert_eq!(
        requests(tmp.path()),
        "{\"id\":0,\"format\":\"html\",\"len\":5}\n"
    );
}
