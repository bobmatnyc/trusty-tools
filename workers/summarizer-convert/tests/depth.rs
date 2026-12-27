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

/// Plain only, where the deepest table was measured: what Markdown makes of
/// 342 nested tables is not this test's subject.
#[test]
fn nested_tables_are_refused_past_their_own_depth() {
    let c = converter(OutputKind::Plain);
    let page = |n| nested("<table><tr><td>", "</td></tr></table>", n);
    assert!(convert(&c, "html", &page(342)).unwrap().contains("DEEP"));
    assert_refused(convert(&c, "html", &page(343)), "343 tables");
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
                OutputKind::Plain => "H\n\nb c",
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
