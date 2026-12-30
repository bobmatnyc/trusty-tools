//! #14382: the real worker at its memory limit, through the host and alone.
//! The limits are small, so no worker here uses much memory.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use trusty_summarizer::convert::{ConvertInput, Converter};
use trusty_summarizer::worker::memory_limit::{MEMORY_LIMIT_ENV, MEMORY_LIMIT_EXIT};
use trusty_summarizer::worker::proto::OutputKind;
use trusty_summarizer::{ConvertConfig, Result, WorkerConverter};

const REAL: &str = env!("CARGO_BIN_EXE_trusty-summarizer-convert");
const OUTPUTS: [OutputKind; 2] = [OutputKind::Plain, OutputKind::Markdown];

fn converter(output: OutputKind, memory_limit_mb: u64) -> WorkerConverter {
    let config = ConvertConfig {
        worker: Some(REAL.into()),
        workers: 1,
        memory_limit_mb,
        ..ConvertConfig::default()
    };
    WorkerConverter::with_output(&config, output)
}

fn convert(c: &WorkerConverter, format: &str, bytes: &[u8]) -> Result<String> {
    c.convert(&ConvertInput {
        path: Path::new("document"),
        bytes,
        format,
    })
}

/// The survey document in `format`; it converts within 2 MB.
fn survey(format: &str) -> Vec<u8> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    std::fs::read(dir.join(format!("survey.{format}"))).unwrap()
}

fn assert_refused(result: Result<String>, mb: u64, what: &str) {
    let error = result.unwrap_err();
    assert_eq!(error.kind(), "worker_memory_limit", "{what}: {error}");
    let named = format!("convert.memory_limit_mb limit of {mb} MB");
    assert!(error.to_string().contains(&named), "{what}: {error}");
}

/// Each document is larger than the limit by itself.
#[test]
fn every_format_and_output_is_refused_over_the_limit_and_the_next_converts() {
    for output in OUTPUTS {
        let c = converter(output, 2);
        for format in ["pdf", "docx", "pptx", "html", "eml"] {
            let what = format!("{output:?} {format}");
            let small = survey(format);
            let mut big = small.clone();
            big.resize(3 << 20, b' ');
            assert_refused(convert(&c, format, &big), 2, &what);
            let text = convert(&c, format, &small).unwrap();
            assert!(text.contains("forty two lights"), "{what}: {text}");
        }
    }
}

/// The limit also applies while a document converts.
#[test]
fn a_document_over_the_limit_during_conversion_is_refused() {
    let page = "<p>Lights on the north pier.</p>".repeat(100_000);
    let message = format!("Subject: t\r\nContent-Type: text/html\r\n\r\n{page}");
    for output in OUTPUTS {
        let c = converter(output, 8);
        for (format, body) in [("html", &page), ("eml", &message)] {
            let what = format!("{output:?} {format}");
            assert_refused(convert(&c, format, body.as_bytes()), 8, &what);
            convert(&c, format, &survey(format)).unwrap();
        }
    }
}

/// Runs the worker alone with `limit` in its environment and `input` on stdin.
fn alone(limit: Option<&str>, input: &str) -> Output {
    let mut command = Command::new(REAL);
    command.env_remove(MEMORY_LIMIT_ENV);
    if let Some(limit) = limit {
        command.env(MEMORY_LIMIT_ENV, limit);
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // A worker that refused its setting has closed the pipe.
    let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
    child.wait_with_output().unwrap()
}

/// What a host from before the limit starts and sees: the exit status and
/// this line in its crash message. The document is announced, never sent.
#[test]
fn a_worker_started_without_the_setting_stops_at_512_mb() {
    let out = alone(None, "{\"id\":1,\"format\":\"html\",\"len\":600000000}\n");
    assert_eq!(out.status.code(), Some(MEMORY_LIMIT_EXIT), "{out:?}");
    let lines = String::from_utf8(out.stderr).unwrap();
    assert!(lines.contains("limit of 512 MB"), "{lines}");
    let answers = String::from_utf8(out.stdout).unwrap();
    assert_eq!(answers.lines().count(), 1, "only the hello: {answers}");
}

#[test]
fn an_invalid_setting_stops_the_worker_before_its_hello() {
    for bad in ["0", "", "-1", "512MB", "99999999999999999999"] {
        let out = alone(Some(bad), "");
        assert_eq!(out.status.code(), Some(1), "{bad:?}: {out:?}");
        assert!(out.stdout.is_empty(), "{bad:?}: {out:?}");
        let error = String::from_utf8(out.stderr).unwrap();
        assert!(error.contains(MEMORY_LIMIT_ENV), "{bad:?}: {error}");
    }
}
