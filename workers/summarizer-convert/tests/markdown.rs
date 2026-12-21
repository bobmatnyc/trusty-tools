//! #13950: the worker's opt-in Markdown output, driven through the host's
//! `WorkerConverter::with_output`, as `trusty-markdown` drives it.
//!
//! The real worker is this package's binary; the "older worker" case uses
//! `examples/stand_in_worker.rs`, which lists Markdown in its hello yet
//! answers every request `ok` (plain). A real 0.2.2 worker's hello lists no
//! Markdown and is refused at start: `crates/trusty-summarizer/tests/worker_protocol.rs`
//! (#13965).

use std::path::{Path, PathBuf};

use trusty_summarizer::convert::{ConvertInput, Converter};
use trusty_summarizer::worker::proto::{
    HOST_CONVERTER_NAME, HOST_MARKDOWN_CONVERTER_NAME, OutputKind,
};
use trusty_summarizer::{ConvertConfig, WorkerConverter};

const REAL: &str = env!("CARGO_BIN_EXE_trusty-summarizer-convert");

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn config(worker: &Path) -> ConvertConfig {
    ConvertConfig {
        worker: Some(worker.to_path_buf()),
        workers: 1,
        ..ConvertConfig::default()
    }
}

fn convert(converter: &WorkerConverter, name: &str) -> trusty_summarizer::Result<String> {
    let path = fixture(name);
    let bytes = std::fs::read(&path).unwrap();
    let format = name.rsplit('.').next().unwrap();
    converter.convert(&ConvertInput {
        path: &path,
        bytes: &bytes,
        format,
    })
}

#[test]
fn markdown_output_has_headings_and_plain_has_none() {
    let md = WorkerConverter::with_output(&config(Path::new(REAL)), OutputKind::Markdown);
    let plain = WorkerConverter::new(&config(Path::new(REAL)));
    assert_eq!(md.name(), HOST_MARKDOWN_CONVERTER_NAME);
    assert_eq!(plain.name(), HOST_CONVERTER_NAME);
    for (name, heading) in [
        ("survey.docx", "# Findings"),
        ("survey.pptx", "## Findings"),
        ("survey.html", "# Findings"),
    ] {
        let text = convert(&md, name).unwrap();
        assert!(
            text.lines().any(|l| l == heading),
            "{name}: no {heading:?} line in {text:?}"
        );
        assert!(text.contains("forty two lights"), "{name}: {text:?}");
        let text = convert(&plain, name).unwrap();
        assert!(
            !text.lines().any(|l| l.starts_with('#')),
            "{name}: plain output has a Markdown heading: {text:?}"
        );
    }
    let pdf = convert(&md, "survey.pdf").unwrap();
    assert!(pdf.contains("three were dark"), "{pdf:?}");
    assert!(
        !pdf.contains("[table"),
        "Markdown takes no table blocks: {pdf:?}"
    );
}

#[test]
fn a_worker_that_lists_markdown_but_answers_plain_is_a_protocol_error() {
    let stand_in = Path::new(REAL)
        .parent()
        .unwrap()
        .join("examples")
        .join(format!("stand_in_worker{}", std::env::consts::EXE_SUFFIX));
    assert!(
        stand_in.is_file(),
        "stand-in not built at {}",
        stand_in.display()
    );
    let md = WorkerConverter::with_output(&config(&stand_in), OutputKind::Markdown);
    let path = Path::new("a.html");
    let err = md
        .convert(&ConvertInput {
            path,
            bytes: b"hello",
            format: "html",
        })
        .unwrap_err();
    assert_eq!(err.kind(), "worker_protocol", "{err}");
    assert!(err.to_string().contains("plain text"), "{err}");
}
