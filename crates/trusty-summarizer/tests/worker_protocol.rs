//! The host against workers older than itself.
//!
//! Why (#14378): a worker before protocol 2 cuts deeply nested HTML and
//! answers `ok`, so the host must refuse it at the hello, for plain text and
//! for Markdown, before any document is sent. #13965: a worker of this
//! protocol that does not list Markdown must not be asked for it.
//!
//! What: each worker is a shell stub with that worker's hello line, not a build of the tag (that
//! needs Xberg). It is faithful to 0.2.2's hello and request
//! handling: it prints the exact hello line 0.2.2 writes, reads each request
//! header taking only `id` and `len` (0.2.2's `Request` ignores other keys),
//! reads `len` bytes and answers `ok` with them as the text. It also appends
//! each header to `requests.log`, so a test can see whether a document was
//! sent at all.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use trusty_summarizer::convert::{ConvertInput, Converter};
use trusty_summarizer::worker::proto::{CONVERTER_NAME, Hello, OutputKind};
use trusty_summarizer::{ConvertConfig, WorkerConverter, worker};

/// The hello line `trusty-summarizer-convert` 0.2.2 writes, verbatim.
const V022_HELLO: &str =
    r#"{"hello":"trusty-summarizer-convert","converter":"xberg-1.3.10+w1","protocol":1}"#;

/// Writes a stub worker that says `hello` into `dir` and returns its path.
fn stub_worker(dir: &Path, hello: &str) -> PathBuf {
    let log = dir.join("requests.log");
    let script = format!(
        "#!/bin/sh\n\
         printf '%s\\n' '{hello}'\n\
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

/// #14378: every worker before protocol 2 (0.2.2, and 0.3.0, which lists its
/// outputs) drops the text of deeply nested HTML and reports success, so
/// neither output is taken from it, and no document is sent.
#[test]
fn a_worker_that_cuts_deep_html_is_refused_at_the_hello() {
    let v030 = V022_HELLO.replace('}', r#","outputs":["plain","markdown"]}"#);
    for hello in [V022_HELLO, &v030] {
        for output in [OutputKind::Plain, OutputKind::Markdown] {
            let tmp = tempfile::tempdir().unwrap();
            let stub = stub_worker(tmp.path(), hello);
            assert!(worker::probe(&config(&stub)).is_err(), "{hello}");
            let converter = WorkerConverter::with_output(&config(&stub), output);
            let err = convert(&converter).unwrap_err();
            assert_eq!(err.kind(), "worker_protocol", "{output:?} {hello}: {err}");
            let msg = err.to_string();
            assert!(
                msg.contains("`xberg-1.3.10+w1` protocol 1") && msg.contains(CONVERTER_NAME),
                "{msg}"
            );
            assert_eq!(requests(tmp.path()), "", "a document was sent: {msg}");
        }
    }
}

/// Regression (#13965): a worker of this protocol whose hello lists no
/// Markdown is refused for Markdown before any document is sent, and still
/// serves plain text with a request line that carries no `output`.
#[test]
fn a_worker_that_lists_no_markdown_serves_plain_only() {
    let tmp = tempfile::tempdir().unwrap();
    let hello = serde_json::to_string(&Hello {
        outputs: Vec::new(),
        ..Hello::current()
    })
    .unwrap();
    let stub = stub_worker(tmp.path(), &hello);
    let md = WorkerConverter::with_output(&config(&stub), OutputKind::Markdown);
    let err = convert(&md).unwrap_err();
    assert_eq!(err.kind(), "worker_protocol", "{err}");
    let msg = err.to_string();
    assert!(msg.contains("not the Markdown output asked for"), "{msg}");
    assert_eq!(requests(tmp.path()), "", "a document was sent: {msg}");
    assert_eq!(worker::probe(&config(&stub)).unwrap(), stub);
    let plain = WorkerConverter::new(&config(&stub));
    assert_eq!(convert(&plain).unwrap(), "hello");
    assert_eq!(
        requests(tmp.path()),
        "{\"id\":0,\"format\":\"html\",\"len\":5}\n"
    );
}
