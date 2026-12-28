//! The CLI interface: `trusty-markdown` with a path or stdin.

mod common;

use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use common::{SJIS_CSV, SJIS_TABLE, no_worker, survey, write};

const BIN: &str = env!("CARGO_BIN_EXE_trusty-markdown");

fn run(args: &[&str], worker: &Path, stdin: Option<&[u8]>) -> Output {
    let mut child = Command::new(BIN)
        .args(args)
        .arg("--worker")
        .arg(worker)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    if let Some(bytes) = stdin {
        input.write_all(bytes).unwrap();
    }
    drop(input);
    child.wait_with_output().unwrap()
}

fn stdout(o: &Output) -> String {
    assert!(
        o.status.success(),
        "exit {:?}: {}",
        o.status,
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8(o.stdout.clone()).unwrap()
}

#[test]
fn path_input_converts_csv_text_and_json() {
    let dir = tempfile::tempdir().unwrap();
    let w = no_worker(dir.path());
    let csv = write(dir.path(), "a.csv", SJIS_CSV);
    assert_eq!(stdout(&run(&[csv.to_str().unwrap()], &w, None)), SJIS_TABLE);
    let json = write(dir.path(), "a.json", "{\"k\": \"日本語\"}".as_bytes());
    assert_eq!(
        stdout(&run(&[json.to_str().unwrap()], &w, None)),
        "{\"k\": \"日本語\"}\n"
    );
}

#[test]
fn stdin_input_is_sniffed_or_named() {
    let dir = tempfile::tempdir().unwrap();
    let w = no_worker(dir.path());
    assert_eq!(stdout(&run(&[], &w, Some(b"[1, 2]"))), "[1, 2]\n");
    assert_eq!(
        stdout(&run(&["-", "--format", "csv"], &w, Some(SJIS_CSV))),
        SJIS_TABLE
    );
}

#[test]
fn failures_exit_1_with_a_kind() {
    let dir = tempfile::tempdir().unwrap();
    let w = no_worker(dir.path());
    let cases = [
        (survey("pdf"), "worker_missing"),
        (write(dir.path(), "x.doc", b"old"), "unsupported_format"),
        // No URL input: a URL is only a file name that does not exist.
        (dir.path().join("https:/example.com/a.pdf"), "io"),
    ];
    for (path, kind) in cases {
        let o = run(&[path.to_str().unwrap()], &w, None);
        let err = String::from_utf8_lossy(&o.stderr);
        assert_eq!(o.status.code(), Some(1), "{}: {err}", path.display());
        assert!(
            err.starts_with(&format!("trusty-markdown: error: {kind}: ")),
            "{err}"
        );
        assert!(o.stdout.is_empty());
    }
    let o = run(&["--format", "nope", "x"], &w, None);
    assert_eq!(o.status.code(), Some(2));
}

// #13950: 13.6 KB of CSV whose table is just over the default 64 MiB limit
// (70 MB before the fix), so the CLI's own limit is under test.
#[test]
fn csv_over_the_output_limit_exits_1() {
    let dir = tempfile::tempdir().unwrap();
    let csv = format!("{}{}\n", "a\n".repeat(3400), ",".repeat(6800));
    let path = write(dir.path(), "wide.csv", csv.as_bytes());
    let o = run(&[path.to_str().unwrap()], &no_worker(dir.path()), None);
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(
        o.status.code(),
        Some(1),
        "{} bytes of CSV became {} bytes: {err}",
        csv.len(),
        o.stdout.len()
    );
    assert!(
        err.starts_with("trusty-markdown: error: output_too_large: "),
        "{err}"
    );
    assert!(o.stdout.is_empty());
}

#[test]
fn xlsx_in_this_build_is_refused_or_converted() {
    let dir = tempfile::tempdir().unwrap();
    let o = run(
        &[survey("xlsx").to_str().unwrap()],
        &no_worker(dir.path()),
        None,
    );
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(1), "{err}");
    let worker_converts = trusty_summarizer::worker::WORKER_FORMATS.contains(&"xlsx");
    let want = if worker_converts {
        "worker_missing"
    } else {
        "unsupported_format"
    };
    assert!(err.contains(want), "{err}");
    // #13967: the refusal cites the advisory that keeps XLSX off.
    if !worker_converts {
        assert!(err.contains("RUSTSEC-2026-0436"), "{err}");
    }
}

#[test]
fn no_worker_anywhere_names_the_install_command() {
    // #13967: only trusty-markdown installed; CSV still converts.
    let dir = tempfile::tempdir().unwrap();
    let o = common::without_any_worker(dir.path())
        .arg(survey("pdf"))
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(1), "{err}");
    assert!(
        err.starts_with("trusty-markdown: error: worker_missing: "),
        "{err}"
    );
    assert!(err.contains(common::INSTALL), "{err}");
    // The binary's directory is both beside it and on PATH: listed once.
    let bin_dir = common::alone_dir(dir.path()).display().to_string();
    assert_eq!(err.matches(bin_dir.as_str()).count(), 1, "{err}");
    let csv = write(dir.path(), "a.csv", SJIS_CSV);
    let o = common::without_any_worker(dir.path())
        .arg(&csv)
        .output()
        .unwrap();
    assert_eq!(stdout(&o), SJIS_TABLE);
}

#[cfg(feature = "worker-tests")] // #13950 review: never a pass without running; see tests/common
#[test]
fn worker_formats_convert_from_path_and_stdin() {
    let w = common::worker();
    for ext in ["pdf", "docx", "pptx", "html"] {
        let md = stdout(&run(&[survey(ext).to_str().unwrap()], &w, None));
        for want in common::SURVEY_TEXT {
            assert!(md.contains(want), "{ext}: {want:?} missing from {md:?}");
        }
    }
    // Office ZIPs and PDFs are sniffed on stdin.
    for ext in ["pdf", "docx", "pptx"] {
        let bytes = std::fs::read(survey(ext)).unwrap();
        let md = stdout(&run(&[], &w, Some(&bytes)));
        assert!(md.contains(common::SURVEY_TEXT[0]), "stdin {ext}: {md:?}");
    }
}

/// #14382: the option reaches the worker, and a document over it exits 1
/// with nothing on stdout.
#[cfg(unix)]
#[test]
fn the_memory_limit_reaches_the_worker_and_names_itself() {
    let w = common::stand_in();
    let args = ["-", "--format", "html"];
    let limited = [&args[..], &["--memory-limit-mb", "7"]].concat();
    for (args, want) in [(&args[..], " 512\n"), (&limited, " 7\n")] {
        let md = stdout(&run(args, &w, Some(b"setting")));
        assert!(md.ends_with(want), "{md:?}");
    }
    let out = run(&limited, &w, Some(b"limit"));
    let error = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{error}");
    assert!(out.stdout.is_empty(), "{:?}", out.stdout);
    assert!(
        error.contains("error: worker_memory_limit: ") && error.contains("limit of 7 MB"),
        "{error}"
    );
    let out = run(&["-", "--memory-limit-mb", "0"], &w, None);
    assert_eq!(out.status.code(), Some(2), "a usage error");
}

/// #14378: HTML past the depth limit exits 1 and names the limit.
#[cfg(unix)]
#[test]
fn html_over_the_depth_limit_exits_1_and_names_the_limit() {
    let out = run(
        &["-", "--format", "html"],
        &common::stand_in(),
        Some(b"deep"),
    );
    let error = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{error}");
    assert!(out.stdout.is_empty(), "{:?}", out.stdout);
    assert!(
        error.starts_with("trusty-markdown: error: depth_limit: ") && error.contains("1024 levels"),
        "{error}"
    );
}
