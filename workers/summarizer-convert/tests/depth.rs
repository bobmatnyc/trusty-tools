//! #14378: HTML nested deeper than the converter reads is an error that
//! names the limit, never a success with the deep text missing.
//!
//! Why: the converter skips a node at level 1,024 or deeper and its text.
//! Levels count from 0 at the page's outermost node, and the text itself is
//! one. Each shape's `deepest` was measured on the worker before the fix, as
//! the last nesting whose text came out; one more lost it.

use std::path::Path;

use trusty_summarizer::convert::{ConvertInput, Converter};
use trusty_summarizer::worker::proto::OutputKind;
use trusty_summarizer::{ConvertConfig, Result, WorkerConverter};

const REAL: &str = env!("CARGO_BIN_EXE_trusty-summarizer-convert");
const OUTPUTS: [OutputKind; 2] = [OutputKind::Plain, OutputKind::Markdown];

fn converter(output: OutputKind) -> WorkerConverter {
    let config = ConvertConfig {
        worker: Some(REAL.into()),
        workers: 1,
        ..ConvertConfig::default()
    };
    WorkerConverter::with_output(&config, output)
}

fn convert(c: &WorkerConverter, format: &str, page: &str) -> Result<String> {
    c.convert(&ConvertInput {
        path: Path::new("document"),
        bytes: page.as_bytes(),
        format,
    })
}

fn assert_refused(result: Result<String>, what: &str) {
    match result {
        Ok(text) => panic!("{what}: a success that begins {:.60?}", text),
        Err(e) => {
            assert_eq!(e.kind(), "depth_limit", "{what}: {e}");
            assert!(e.to_string().contains("1024 levels"), "{what}: {e}");
        }
    }
}

/// `TOP`, then `DEEP` inside `n` repeats of `open`.
fn nested(open: &str, close: &str, n: usize) -> String {
    format!("<p>TOP</p>{}DEEP{}", open.repeat(n), close.repeat(n))
}

fn in_body(inner: &str) -> String {
    format!("<html><body>{inner}</body></html>")
}

/// (name, opening tags, closing tags, the most repeats that keep `DEEP`).
const SHAPES: &[(&str, &str, &str, usize)] = &[
    ("div", "<div>", "</div>", 1023),
    ("unclosed div", "<div>", "", 1023),
    ("quoted >", "<div title='>'>", "</div>", 1023),
    ("unclosed font", "<font>", "", 1023),
    ("section", "<section>", "</section>", 1023),
    ("blockquote", "<blockquote>", "</blockquote>", 1023),
    ("list", "<ul><li>", "</li></ul>", 511),
    ("unclosed p in div", "<p><div>", "", 511),
    ("unclosed definition", "<dl><dd>", "", 511),
    // The parser repairs a page with a custom element in pieces and loses
    // nothing before this depth, though the tags nest past 1,024.
    ("custom element", "<x-a>", "</x-a>", 1534),
];

#[test]
fn the_deepest_page_converts_and_the_next_level_is_refused() {
    for output in OUTPUTS {
        let c = converter(output);
        for (name, open, close, deepest) in SHAPES {
            let what = format!("{output:?} {name}");
            let text = convert(&c, "html", &nested(open, close, *deepest))
                .unwrap_or_else(|e| panic!("{what} at {deepest}: {e}"));
            assert!(text.starts_with("TOP") && text.contains("DEEP"), "{what}");
            assert_refused(
                convert(&c, "html", &nested(open, close, deepest + 1)),
                &format!("{what} at {}", deepest + 1),
            );
        }
        // `html` and `body` are two of the levels.
        let page = |n| in_body(&nested("<div>", "</div>", n));
        let text = convert(&c, "htm", &page(1021)).unwrap();
        assert_eq!(text.trim_end(), "TOP\n\nDEEP", "{output:?}");
        assert_refused(convert(&c, "htm", &page(1022)), "htm in body");
    }
}

/// The converter reads a table twice: once for the Markdown text and once
/// for the grid that plain output is made of. A cell's content is three
/// levels below its table in the first walk and two in the second, and both
/// walks set the same report. In the 341st table bare text is at level 1,023
/// of the first walk, and text in a `b` or `p` at 1,024, where it is cut. The
/// grid still has it, so plain output would be complete, but the report does
/// not say so and the page is refused: a known limit. At 342 tables the grid
/// is cut too.
///
/// The grid of each table holds the text of all tables inside it, so `n`
/// tables give the innermost text `n` times. Plain only, where this was
/// measured.
#[test]
fn nested_tables_are_refused_past_their_own_depth() {
    let c = converter(OutputKind::Plain);
    let bare = |n| nested("<table><tr><td>", "</td></tr></table>", n);
    let marked = |n| bare(n).replace("DEEP", "<b>BOLD</b><p>PARA</p>DEEP");
    let text = convert(&c, "html", &bare(341)).unwrap();
    assert!(text.starts_with("TOP"), "{:.60?}", text);
    assert_eq!(text.matches("DEEP").count(), 341);
    let text = convert(&c, "html", &marked(340)).unwrap();
    assert!(text.starts_with("TOP"), "{:.60?}", text);
    assert_eq!(text.matches("**BOLD** PARA DEEP").count(), 340);
    assert_refused(convert(&c, "html", &marked(341)), "341 marked tables");
    assert_refused(convert(&c, "html", &bare(342)), "342 tables");
}

/// 342 tables are far from 1,024 of anything the author counts, so the
/// message says what a level is.
#[test]
fn the_refusal_says_that_each_element_is_a_level() {
    let page = nested("<table><tr><td>", "</td></tr></table>", 400);
    let error = convert(&converter(OutputKind::Plain), "html", &page).unwrap_err();
    let message = error.to_string();
    assert!(message.contains("each element is a level"), "{message}");
}

/// The converter stops 64 levels into a drawing when it writes the drawing
/// out as an image, and reports that with the same field name. It is not the
/// page's limit, and no text is lost.
#[test]
fn a_deep_drawing_in_a_shallow_page_is_not_the_page_limit() {
    let page = format!(
        "<p>TOP</p><p><svg viewBox=\"0 0 9 9\">{}<path d=\"M0 0h9\"/>{}</svg></p><p>END</p>",
        "<g>".repeat(70),
        "</g>".repeat(70)
    );
    for output in OUTPUTS {
        let text = convert(&converter(output), "html", &page)
            .unwrap_or_else(|e| panic!("{output:?}: {e}"));
        let text = text.trim_end();
        assert!(text.starts_with("TOP") && text.ends_with("END"), "{text}");
        if output == OutputKind::Plain {
            assert_eq!(text, "TOP\n\nEND");
        }
    }
}

#[test]
fn a_page_with_only_deep_text_is_the_depth_error() {
    for output in OUTPUTS {
        let page = format!("{}DEEP", "<div>".repeat(2000));
        assert_refused(convert(&converter(output), "html", &page), "all deep");
    }
}

/// Many tags are not deep nesting: elements that have no end tag or end by
/// themselves, and tags in comments, scripts, styles and attributes.
#[test]
fn tags_that_do_not_nest_are_not_counted() {
    let divs = "<div>".repeat(3000);
    for output in OUTPUTS {
        let c = converter(output);
        for page in [
            format!("<p>TOP</p>{}DEEP", "<br>".repeat(3000)),
            format!("<p>TOP</p>{}<p>DEEP</p>", "<img src=x>".repeat(3000)),
            format!("<p>TOP{}DEEP", "<p>x".repeat(3000)),
            format!("<p>TOP</p><ul>{}DEEP</ul>", "<li>x".repeat(3000)),
            format!("<p>TOP</p>{}DEEP", "<div>x</div>".repeat(3000)),
            format!("<p>TOP</p><!--{divs}--><p>DEEP</p>"),
            format!("<p>TOP</p><script>{divs}</script><p>DEEP</p>"),
            format!("<style>{divs}</style><p>TOP</p><p>DEEP</p>"),
            format!("<p>TOP</p><p title=\"{divs}\">DEEP</p>"),
            format!("<p>TOP</p>{}<p>DEEP</p>", "</div>".repeat(3000)),
        ] {
            let what = format!("{output:?} {:.40}", page);
            let text = convert(&c, "html", &page).unwrap_or_else(|e| panic!("{what}: {e}"));
            assert!(text.contains("DEEP"), "{what}");
        }
    }
}

/// 1 MB of start tags is refused, by the same worker, which then converts
/// the next page exactly as it did: the refusal leaves nothing behind.
#[test]
fn very_deep_pages_are_refused_and_the_next_page_converts() {
    for output in OUTPUTS {
        let c = converter(output);
        for open in ["<div>", "<b>", "<x-a>", "<ul><li>"] {
            let page = format!("<p>TOP</p>{}DEEP", open.repeat(200_000));
            assert_refused(convert(&c, "html", &page), open);
            let next = convert(&c, "html", "<h1>H</h1><p>b <em>c</em></p>").unwrap();
            let want = match output {
                // As the worker writes this page with no deep page before it.
                OutputKind::Plain => "  H\n  b c",
                OutputKind::Markdown => "# H\n\nb *c*",
            };
            assert_eq!(next.trim_end(), want, "{output:?} after {open}");
        }
    }
}

fn mail(html: &str, attached: bool) -> String {
    if !attached {
        return format!("Subject: s\r\nContent-Type: text/html\r\n\r\n{html}\r\n");
    }
    format!(
        "Subject: s\r\nMIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=\"b\"\r\n\r\n\
         --b\r\nContent-Type: text/plain\r\n\r\nPLAIN\r\n\
         --b\r\nContent-Type: text/html; name=\"a.html\"\r\n\
         Content-Disposition: attachment; filename=\"a.html\"\r\n\r\n{html}\r\n--b--\r\n"
    )
}

/// An HTML attachment goes through the converter and is refused as a page is.
/// An HTML body is read by another parser with no such limit, so it keeps
/// its text and must not be refused.
#[test]
fn a_mail_is_refused_for_a_deep_attachment_and_not_for_a_deep_body() {
    let page = |n| in_body(&nested("<div>", "</div>", n));
    for output in OUTPUTS {
        let c = converter(output);
        let text = convert(&c, "eml", &mail(&page(1021), true)).unwrap();
        assert!(text.contains("PLAIN") && text.contains("DEEP"), "{text}");
        assert_refused(convert(&c, "eml", &mail(&page(1022), true)), "attached");
        let text = convert(&c, "eml", &mail(&page(1500), false)).unwrap();
        assert!(text.contains("DEEP"), "{output:?}: {text}");
    }
}

/// CRC-32 as ZIP uses it.
fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(!0u32, |crc, byte| {
        (0..8).fold(crc ^ u32::from(*byte), |c, _| {
            (c >> 1) ^ (0xEDB8_8320 & (c & 1).wrapping_neg())
        })
    })
}

/// A ZIP of `files` (name, content), stored without compression.
fn zip(files: &[(&str, &str)]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    let mut directory: Vec<u8> = Vec::new();
    for (name, content) in files {
        let offset = u32::try_from(out.len()).unwrap();
        let size = u32::try_from(content.len()).unwrap().to_le_bytes();
        // Version 10, no flags, stored, 1980-01-01 00:00.
        let mut fields: Vec<u8> = vec![10, 0, 0, 0, 0, 0, 0, 0, 0x21, 0];
        fields.extend(crc32(content.as_bytes()).to_le_bytes());
        fields.extend(size);
        fields.extend(size);
        fields.extend(u16::try_from(name.len()).unwrap().to_le_bytes());
        fields.extend([0, 0]);
        out.extend(b"PK\x03\x04");
        out.extend(&fields);
        out.extend(name.as_bytes());
        out.extend(content.as_bytes());
        directory.extend(b"PK\x01\x02\x0A\x00");
        directory.extend(&fields);
        directory.extend([0; 10]);
        directory.extend(offset.to_le_bytes());
        directory.extend(name.as_bytes());
    }
    let count = u16::try_from(files.len()).unwrap().to_le_bytes();
    let start = u32::try_from(out.len()).unwrap();
    out.extend(&directory);
    out.extend(b"PK\x05\x06\x00\x00\x00\x00");
    out.extend(count);
    out.extend(count);
    out.extend(u32::try_from(directory.len()).unwrap().to_le_bytes());
    out.extend(start.to_le_bytes());
    out.extend([0, 0]);
    out
}

/// Base64 in lines of 76 characters.
fn base64(data: &[u8]) -> String {
    const CODE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for (i, group) in data.chunks(3).enumerate() {
        if i > 0 && i % 19 == 0 {
            out.push_str("\r\n");
        }
        let byte = |at: usize| u32::from(group.get(at).copied().unwrap_or(0));
        let bits = (byte(0) << 16) | (byte(1) << 8) | byte(2);
        for at in 0..4 {
            if at > group.len() {
                out.push('=');
            } else {
                let index = (bits >> (18 - 6 * at)) & 63;
                out.push(char::from(CODE[index as usize]));
            }
        }
    }
    out
}

/// A mail with an EPUB of one chapter attached.
fn mail_with_book(chapter: &str) -> String {
    let book = zip(&[
        ("mimetype", "application/epub+zip"),
        (
            "META-INF/container.xml",
            r#"<container xmlns="urn:oasis:names:tc:opendocument:xmlns:container" version="1.0"><rootfiles><rootfile full-path="p.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
        ),
        (
            "p.opf",
            r#"<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="i"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:identifier id="i">b</dc:identifier><dc:title>Book</dc:title><dc:language>en</dc:language></metadata><manifest><item id="c" href="c.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="c"/></spine></package>"#,
        ),
        ("c.xhtml", chapter),
    ]);
    format!(
        "Subject: s\r\nMIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=\"b\"\r\n\r\n\
         --b\r\nContent-Type: text/plain\r\n\r\nPLAIN\r\n\
         --b\r\nContent-Type: application/epub+zip; name=\"a.epub\"\r\n\
         Content-Transfer-Encoding: base64\r\n\
         Content-Disposition: attachment; filename=\"a.epub\"\r\n\r\n{}\r\n--b--\r\n",
        base64(&book)
    )
}

/// An attached EPUB goes through the converter in Markdown only.
///
/// Xberg keeps the plain text of a chapter with more than 1,024 open
/// elements, but gives one with exactly 1,024 to the converter, which cuts
/// it. Its count also stops at the first XML error, here the `br`, so a
/// chapter behind one is not kept as plain text either.
#[test]
fn a_mail_is_refused_for_a_book_that_the_converter_cuts() {
    let chapter = |top: &str, n: usize| {
        format!(
            "<html xmlns=\"http://www.w3.org/1999/xhtml\"><body><p>{top}</p>{}DEEP{}</body></html>",
            "<div>".repeat(n),
            "</div>".repeat(n)
        )
    };
    let plain = converter(OutputKind::Plain);
    let markdown = converter(OutputKind::Markdown);
    // `html` and `body` are two of the open elements.
    for (c, top, n) in [
        (&plain, "TOP", 1021),
        (&plain, "TOP", 1022),
        (&plain, "TOP<br>", 1600),
        (&markdown, "TOP", 1021),
        (&markdown, "TOP", 1023),
    ] {
        let text = convert(c, "eml", &mail_with_book(&chapter(top, n)))
            .unwrap_or_else(|e| panic!("{top} {n}: {e}"));
        assert!(
            text.contains("PLAIN") && text.contains("DEEP"),
            "{top} {n}: {text}"
        );
    }
    for (top, n) in [("TOP", 1022), ("TOP<br>", 1600)] {
        assert_refused(
            convert(&markdown, "eml", &mail_with_book(&chapter(top, n))),
            &format!("{top} {n}"),
        );
    }
}

/// A PDF whose page has the text `TOP`, `n` `div` tags, and `DEEP`.
fn pdf_with_tags(n: usize) -> String {
    let tags = "<div>".repeat(25);
    let mut stream = String::from("BT /F1 12 Tf 72 720 Td 14 TL (TOP) Tj T*\n");
    for _ in 0..n / 25 {
        stream += &format!("({tags}) Tj T*\n");
    }
    stream += &format!("({}) Tj T* (DEEP) Tj T* ET", &tags[..5 * (n % 25)]);
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
         /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>"
            .to_string(),
        format!(
            "<< /Length {} >>\nstream\n{stream}\nendstream",
            stream.len()
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
    ];
    let (mut pdf, mut table) = (String::from("%PDF-1.4\n"), String::new());
    for (i, body) in objects.iter().enumerate() {
        table += &format!("{:010} 00000 n \n", pdf.len());
        pdf += &format!("{} 0 obj\n{body}\nendobj\n", i + 1);
    }
    let start = pdf.len();
    pdf + "xref\n0 6\n0000000000 65535 f \n"
        + &table
        + &format!("trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{start}\n%%EOF\n")
}

/// Xberg gives PDF text that looks like HTML to the converter.
#[test]
fn a_pdf_is_refused_when_its_html_like_text_is_cut() {
    let plain = converter(OutputKind::Plain);
    let text = convert(&plain, "pdf", &pdf_with_tags(1023)).unwrap();
    assert_eq!(text.trim_end(), "TOP\n\nDEEP");
    assert_refused(convert(&plain, "pdf", &pdf_with_tags(1024)), "plain");
    // Markdown can take its text from elsewhere: refused or complete.
    match convert(
        &converter(OutputKind::Markdown),
        "pdf",
        &pdf_with_tags(1024),
    ) {
        Ok(text) => assert!(text.contains("DEEP"), "cut: {:.60?}", text),
        refused => assert_refused(refused, "markdown"),
    }
}
