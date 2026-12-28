//! The library interface: `MarkdownConverter` on every format.

mod common;

use std::path::Path;

use common::{SJIS_CSV, SJIS_TABLE, no_worker, survey, write};
use trusty_markdown::{Format, MarkdownConverter, Options};
use trusty_summarizer::worker::WORKER_FORMATS;

fn converter(worker: &Path) -> MarkdownConverter {
    let mut options = Options::default();
    options.convert.worker = Some(worker.to_path_buf());
    MarkdownConverter::new(&options)
}

#[test]
fn text_json_and_markdown_pass_through() {
    let dir = tempfile::tempdir().unwrap();
    let c = converter(&no_worker(dir.path()));
    let json = "{\"notes\": \"Late Unicode: café, 日本語, 😀\"}\n";
    let p = write(dir.path(), "a.json", format!("\u{feff}{json}").as_bytes());
    assert_eq!(c.convert_path(&p, None).unwrap(), json);
    let p = write(dir.path(), "a.txt", "plain words\n".as_bytes());
    assert_eq!(c.convert_path(&p, None).unwrap(), "plain words\n");
    let p = write(dir.path(), "a.md", b"# Title\n");
    assert_eq!(c.convert_path(&p, None).unwrap(), "# Title\n");
    let p = write(dir.path(), "bad.json", b"{\"a\": \"\xff\"}");
    assert_eq!(c.convert_path(&p, None).unwrap_err().kind(), "invalid_text");
}

#[test]
fn csv_utf8_and_shift_jis_become_tables() {
    let dir = tempfile::tempdir().unwrap();
    let c = converter(&no_worker(dir.path()));
    let p = write(dir.path(), "a.csv", b"name,age\nSato,30\n");
    assert_eq!(
        c.convert_path(&p, None).unwrap(),
        "| name | age |\n| --- | --- |\n| Sato | 30 |\n"
    );
    let p = write(dir.path(), "sjis.csv", SJIS_CSV);
    assert_eq!(c.convert_path(&p, None).unwrap(), SJIS_TABLE);
}

// #13950: 100 one-cell rows and one 201-cell row, 401 bytes, made a 62 KB
// table; the output limit now refuses it.
#[test]
fn csv_over_the_output_limit_is_refused() {
    let csv = format!("{}{}\n", "a\n".repeat(100), ",".repeat(200));
    let mut options = Options::default();
    options.convert.max_output_bytes = 4096;
    let c = MarkdownConverter::new(&options);
    match c.convert_reader(csv.as_bytes(), Some(Format::Csv)) {
        Ok(md) => panic!("{} bytes of CSV became {} bytes", csv.len(), md.len()),
        Err(err) => {
            assert_eq!(err.kind(), "output_too_large", "{err}");
            assert!(err.to_string().contains("4096-byte"), "{err}");
        }
    }
    let md = c.convert_reader(&b"a\nb,c\n"[..], Some(Format::Csv));
    assert_eq!(md.unwrap(), "| a |  |\n| --- | --- |\n| b | c |\n");
}

#[test]
fn xlsx_follows_the_worker_build() {
    let dir = tempfile::tempdir().unwrap();
    let c = converter(&no_worker(dir.path()));
    let err = c.convert_path(&survey("xlsx"), None).unwrap_err();
    if WORKER_FORMATS.contains(&"xlsx") {
        // A build whose worker converts XLSX sends it there.
        assert_eq!(err.kind(), "worker_missing", "{err}");
    } else {
        assert_eq!(err.kind(), "unsupported_format", "{err}");
        assert!(err.to_string().contains("RUSTSEC-2026-0436"), "{err}");
    }
}

#[test]
fn unknown_extension_and_size_limit_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let c = converter(&no_worker(dir.path()));
    let p = write(dir.path(), "old.doc", b"\xd0\xcf\x11\xe0");
    assert_eq!(
        c.convert_path(&p, None).unwrap_err().kind(),
        "unsupported_format"
    );
    // Named explicitly, the same bytes are read as the named format.
    let p = write(dir.path(), "notes.dat", b"a,b\n1,2\n");
    assert!(
        c.convert_path(&p, Some(Format::Csv))
            .unwrap()
            .starts_with("| a | b |")
    );
    let small = Options {
        max_input_bytes: 4,
        ..Options::default()
    };
    let p = write(dir.path(), "big.txt", b"12345");
    let err = MarkdownConverter::new(&small)
        .convert_path(&p, None)
        .unwrap_err();
    assert_eq!(err.kind(), "too_large");
}

#[test]
fn reader_input_is_sniffed_or_named() {
    let dir = tempfile::tempdir().unwrap();
    let c = converter(&no_worker(dir.path()));
    assert_eq!(
        c.convert_reader(&b"{\"a\":1}"[..], None).unwrap(),
        "{\"a\":1}"
    );
    assert_eq!(
        c.convert_reader(SJIS_CSV, Some(Format::Csv)).unwrap(),
        SJIS_TABLE
    );
    // `%PDF-` goes to the worker, which is missing here.
    let err = c.convert_reader(&b"%PDF-1.7\n"[..], None).unwrap_err();
    assert_eq!(err.kind(), "worker_missing", "{err}");
}

#[test]
fn worker_formats_need_the_worker() {
    let dir = tempfile::tempdir().unwrap();
    let c = converter(&no_worker(dir.path()));
    for ext in ["pdf", "docx", "pptx", "html"] {
        let err = c.convert_path(&survey(ext), None).unwrap_err();
        assert_eq!(err.kind(), "worker_missing", "{ext}: {err}");
    }
}

#[cfg(feature = "worker-tests")] // #13950 review: never a pass without running; see tests/common
#[test]
fn worker_formats_convert_to_markdown() {
    let w = common::worker();
    let c = converter(&w);
    for ext in ["pdf", "docx", "pptx", "html"] {
        let md = c.convert_path(&survey(ext), None).unwrap();
        for want in common::SURVEY_TEXT {
            assert!(md.contains(want), "{ext}: {want:?} missing from {md:?}");
        }
        if ext != "pdf" {
            assert!(
                md.lines().any(|l| l.ends_with("# Findings")),
                "{ext}: {md:?}"
            );
        }
    }
}

/// #14378: the library names the depth limit as its own kind.
#[cfg(unix)]
#[test]
fn html_over_the_depth_limit_is_a_named_error() {
    let c = converter(&common::stand_in());
    let err = c
        .convert_bytes(b"deep", Format::Html, Path::new("a.html"))
        .unwrap_err();
    assert_eq!(err.kind(), "depth_limit", "{err}");
    assert!(err.to_string().contains("1024 levels"), "{err}");
}

/// #14378: with the real worker, the deepest page converts and the next
/// level is refused, also when no text is left.
#[cfg(feature = "worker-tests")]
#[test]
fn the_real_worker_refuses_html_past_the_depth_limit() {
    let c = converter(&common::worker());
    let page = |n: usize| {
        format!(
            "<html><body><p>TOP</p>{}DEEP{}</body></html>",
            "<div>".repeat(n),
            "</div>".repeat(n)
        )
    };
    let convert = |html: &str| c.convert_bytes(html.as_bytes(), Format::Html, Path::new("a.html"));
    assert_eq!(convert(&page(1021)).unwrap(), "TOP\n\nDEEP\n");
    for html in [page(1022), format!("{}DEEP", "<div>".repeat(2000))] {
        match convert(&html) {
            Ok(md) => panic!("converted to {md:?}"),
            Err(err) => assert_eq!(err.kind(), "depth_limit", "{err}"),
        }
    }
}
