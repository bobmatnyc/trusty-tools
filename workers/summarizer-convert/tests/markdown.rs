//! #13950: the worker's opt-in Markdown output, driven through the host's
//! `WorkerConverter::with_output`, as `trusty-markdown` drives it.
//!
//! The real worker is this package's binary; the "older worker" case uses
//! `examples/stand_in_worker.rs`, which lists Markdown in its hello yet
//! answers every request `ok` (plain). A real 0.2.2 worker's hello lists no
//! Markdown and is refused at start: `crates/trusty-summarizer/tests/worker_protocol.rs`
//! (#13965).
//!
//! #14355: HTML converts to exactly the Markdown expected here, so nothing
//! rewrites the converted text.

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

/// What the host makes of the real worker's Markdown for `html`.
fn try_html(html: &str) -> trusty_summarizer::Result<String> {
    WorkerConverter::with_output(&config(Path::new(REAL)), OutputKind::Markdown).convert(
        &ConvertInput {
            path: Path::new("page.html"),
            bytes: html.as_bytes(),
            format: "html",
        },
    )
}

/// The Markdown the real worker gives for `html`.
fn html(html: &str) -> String {
    try_html(html).unwrap_or_else(|e| panic!("{html:?}: {e}"))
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

#[test]
fn html_metadata_stays_out_of_markdown() {
    let body = "<body><h1>H</h1><p><a href=\"r\">l</a></p></body>";
    for head in [
        "<title>Slot check</title>",
        "<meta name=\"author\" content=\"Ann\">",
        "<link rel=\"canonical\" href=\"https://example.com/c\">",
        "<base href=\"https://example.com/\">",
        "<title>T</title><meta name=\"description\" content=\"About: things\">\
         <meta property=\"og:title\" content=\"OG\">\
         <link rel=\"canonical\" href=\"https://example.com/c\">\
         <base href=\"https://example.com/\">",
    ] {
        let page = format!("<html lang=\"en\"><head>{head}</head>{body}</html>");
        assert_eq!(html(&page), "# H\n\n[l](r)\n", "{head}");
    }
}

#[test]
fn html_with_only_a_title_is_no_text_extracted() {
    for page in [
        "<html><head><title>Slot check</title></head><body></body></html>",
        "<title>Slot check</title>",
    ] {
        match try_html(page) {
            Ok(text) => panic!("{page}: converted to {text:?}"),
            Err(e) => assert_eq!(e.kind(), "no_text_extracted", "{page}: {e}"),
        }
    }
}

#[test]
fn html_code_keeps_every_line() {
    let code = "name: x\n---\nkind: y  \n# note\ntitle\n===\n\n\n-\n=\nend";
    assert_eq!(
        html(&format!(
            "<p>a</p><pre><code>{code}</code></pre><p>b</p><pre>{code}</pre>"
        )),
        format!("a\n\n```\n{code}\n```\n\nb\n\n```\n{code}\n```\n")
    );
    // A block in a list item or a quote: every line, behind its prefix.
    for (open, close, prefix) in [
        ("<ul><li>i", "</li></ul>", "  "),
        ("<blockquote><p>i</p>", "</blockquote>", "> "),
    ] {
        let text = html(&format!("{open}<pre>a: b\n---\n# c\nt\n===</pre>{close}"));
        let want: String = ["```", "a: b", "---", "# c", "t", "===", "```"]
            .iter()
            .map(|l| format!("{prefix}{l}\n"))
            .collect();
        assert!(text.ends_with(&want), "{open}: {text:?}");
    }
    assert_eq!(
        html("<p>x <code>---</code> y <code>===</code></p>"),
        "x `---` y `===`\n"
    );
}

#[test]
fn html_structure_converts_to_exact_markdown() {
    for (page, want) in [
        (
            "<h1>A</h1><h2>B <em>c</em></h2>t<h3>C</h3><h6>F</h6><p>u</p>",
            "# A\n\n## B *c*\n\nt\n\n### C\n\n###### F\n\nu\n",
        ),
        ("<p>para</p><hr><p>x</p>", "para\n\n---\n\nx\n"),
        ("text<hr>more", "text\n\n---\n\nmore\n"),
        (
            "<table><tr><th>a</th><th>b</th></tr><tr><td>---</td><td>===</td></tr></table>",
            "| a   | b   |\n| --- | --- |\n| --- | === |\n",
        ),
        (
            "<ul><li>a</li><li>---</li></ul><ol><li>x</li><li>y</li></ol>",
            "- a\n- \\---\n\n1. x\n2. y\n",
        ),
        // Text of dashes is escaped, so it is no rule and no heading; a line
        // of `=` and the text above it both stay.
        (
            "<p>a</p><p>---</p><p>===</p><p>b</p>",
            "a\n\n\\---\n\n===\n\nb\n",
        ),
        // `<br>` is a Markdown hard line break: two spaces.
        ("<p>a<br>---<br>b</p>", "a  \n\\---  \nb\n"),
        (
            "<p>&lt;a&gt; &amp; &eacute; \u{65e5}\u{672c} &#x1F600; <a href=\"/x?a=1&amp;b=2\">l</a></p>",
            "<a> & \u{e9} \u{65e5}\u{672c} \u{1f600} [l](/x?a=1&b=2)\n",
        ),
        (
            "<nav><a href=\"#\">n</a></nav><p>b</p><script>s</script>",
            "b\n",
        ),
    ] {
        assert_eq!(html(page), want, "{page}");
    }
}
