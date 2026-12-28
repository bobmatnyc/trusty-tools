//! `trusty-summarizer-convert`: the converter worker.
//!
//! Why: Xberg and its parsers run in their own process (plan section 3), so a
//! parser crash or hang costs one file, and the library never links Xberg.
//!
//! What: speaks `trusty_summarizer::worker::proto` on stdin and stdout. It
//! writes a hello line, then answers one request per document until stdin
//! closes, or until its host dies (#13950, `worker::watch`). Formats: `pdf`, `docx`, `pptx`, `html`/`htm` and `eml`; the
//! `xberg14` feature (a former Xberg 1.4 build, not carried here) adds `xlsx`. Xberg runs
//! with OCR off, no cache, no image extraction and no file or URL inputs,
//! and returns plain text. A PDF's detected tables follow their page's text
//! as `[table ...]` blocks (`tables`). An empty text is returned as such; the host turns
//! it into a `no_text_extracted` record. #13950: a request with
//! `output: markdown` gets Xberg's Markdown renderer instead, answered with
//! status `markdown` and no `[table ...]` blocks (Markdown renders tables).
//! #14355: HTML to Markdown is the one exception, see `html_markdown`.
//! #14382: a document that needs more memory than the limit ends the process
//! (`worker::memory_limit`).
//! #14378: HTML nested deeper than the converter reads is a `depth_limit`
//! error, never a success with the deep text missing (`depth`).
//! Test: `workers/summarizer-convert/tests/worker.rs`, `tests/memory_limit.rs`,
//! `tests/depth.rs`

mod depth;
mod tables;

use std::io::{self, BufRead, BufWriter, Read, Write};
use std::process::ExitCode;

use trusty_summarizer::worker::memory_limit::LimitedAlloc;
use trusty_summarizer::worker::proto::{
    DEPTH_LIMIT, Hello, OutputKind, Request, Response, WORKER_BIN,
};
use trusty_summarizer::worker::watch::exit_when_host_is_gone;
use xberg::core::config::{ExtractInput, ExtractionConfig, OutputFormat};
use xberg::extraction::convert_html_to_markdown;
use xberg::{ConversionOptions, ImageExtractionConfig, XbergError};

/// #14382: every allocation of this process counts against its memory limit.
#[global_allocator]
static ALLOC: LimitedAlloc = LimitedAlloc::new();

/// Format name to MIME type, for the formats this worker converts.
const FORMATS: &[(&str, &str)] = &[
    ("pdf", "application/pdf"),
    (
        "docx",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    ),
    (
        "pptx",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation",
    ),
    ("html", "text/html"),
    ("htm", "text/html"),
    ("eml", "message/rfc822"),
    #[cfg(feature = "xberg14")]
    (
        "xlsx",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
    ),
];

fn config() -> ExtractionConfig {
    let mut cfg = ExtractionConfig {
        use_cache: false,
        disable_ocr: true,
        output_format: OutputFormat::Plain,
        images: Some(ImageExtractionConfig {
            extract_images: false,
            inject_placeholders: false,
            ..ImageExtractionConfig::default()
        }),
        ..ExtractionConfig::default()
    };
    cfg.url.allow_local_file_inputs = false;
    cfg.url.allow_file_uris = false;
    cfg
}

fn error_kind(e: &XbergError) -> &'static str {
    match e {
        XbergError::Io(_) => "io",
        XbergError::Parsing { .. } => "parse",
        XbergError::Validation { .. } => "validation",
        XbergError::Security { .. } => "security_limit",
        XbergError::Timeout { .. } => "timeout",
        XbergError::UnsupportedFormat(_) => "unsupported_format",
        _ => "extract",
    }
}

/// Why (#14355): `xberg::extract` changes a page's content after converting it.
/// Its last step reads any line above a line of only `-` or `=` as a heading,
/// in a code block too, and head metadata comes back as broken front matter.
/// What: calls the converter `xberg::extract` itself calls, with metadata off
/// and without that last step. The converter already writes `#` headings,
/// trims line ends and puts blank lines around headings. Bytes that are not
/// UTF-8 become U+FFFD, as in `xberg::extract`.
/// Test: `html_metadata_stays_out_of_markdown`,
/// `html_with_only_a_title_is_no_text_extracted`,
/// `html_code_keeps_every_line`, `html_structure_converts_to_exact_markdown`
fn html_markdown(bytes: &[u8]) -> Result<String, XbergError> {
    let mut options = ConversionOptions {
        extract_metadata: false,
        ..ConversionOptions::default()
    };
    // Xberg's own default: drop navigation and other page chrome.
    options.preprocessing.enabled = true;
    convert_html_to_markdown(
        &String::from_utf8_lossy(bytes),
        Some(options),
        Some(OutputFormat::Markdown),
    )
}

/// Why (#14378): a page nested past the converter's limit comes back as a
/// success without its deep text, so no answer for a format whose text can
/// come from HTML is given before the converter's own report is read.
/// What: [`convert_document`], with its answer, an empty one or an error
/// included, replaced by a `depth_limit` error when the limit was reached. A
/// build that cannot report it refuses these formats with `depth_unknown`.
/// A `docx` or `pptx` is never refused: Xberg converts HTML only in files
/// embedded there, and their text is not in the answer.
/// Test: `tests/depth.rs`
fn convert(
    rt: &tokio::runtime::Runtime,
    cfg: &ExtractionConfig,
    req: &Request,
    bytes: Vec<u8>,
) -> Response {
    let fail = |kind: &str, message: String| Response::Error {
        id: req.id,
        kind: kind.into(),
        message,
    };
    // #14378: Xberg also gives PDF text that contains tags to the converter.
    let holds_html = matches!(req.format.as_str(), "html" | "htm" | "eml" | "pdf");
    if holds_html && !depth::signal_works(rt, cfg) {
        return fail(
            "depth_unknown",
            "this build's converter does not report HTML it cuts at its nesting limit".into(),
        );
    }
    let response = convert_document(rt, cfg, req, bytes);
    match depth::reached() {
        Some(limit) if holds_html => fail(DEPTH_LIMIT, depth::refusal(limit)),
        _ => response,
    }
}

fn convert_document(
    rt: &tokio::runtime::Runtime,
    cfg: &ExtractionConfig,
    req: &Request,
    bytes: Vec<u8>,
) -> Response {
    let id = req.id;
    let fail = |kind: &str, message: String| Response::Error {
        id,
        kind: kind.into(),
        message,
    };
    let Some((ext, mime)) = FORMATS.iter().find(|(f, _)| *f == req.format) else {
        return fail(
            "unsupported_format",
            format!("the worker does not convert `{}`", req.format),
        );
    };
    let markdown = req.output == OutputKind::Markdown;
    // #14355: not through `xberg::extract`, which rewrites the converted text.
    if markdown && *mime == "text/html" {
        return match html_markdown(&bytes) {
            Ok(text) => Response::Markdown { id, text },
            Err(e) => fail(error_kind(&e), e.to_string()),
        };
    }
    let input = ExtractInput::from_bytes(bytes, *mime, Some(format!("input.{ext}")));
    // Spec PR #2: a PDF's page markers place its tables; see `tables`.
    // #13950: Markdown renders tables itself, so it takes neither.
    let own_cfg;
    let cfg = if markdown {
        own_cfg = ExtractionConfig {
            output_format: OutputFormat::Markdown,
            // Image references (`![alt](target)`), never image bytes.
            images: Some(ImageExtractionConfig {
                extract_images: false,
                inject_placeholders: true,
                ..ImageExtractionConfig::default()
            }),
            ..cfg.clone()
        };
        &own_cfg
    } else if *ext == "pdf" {
        own_cfg = ExtractionConfig {
            pages: Some(tables::page_markers()),
            ..cfg.clone()
        };
        &own_cfg
    } else {
        cfg
    };
    match rt.block_on(xberg::extract(input, cfg)) {
        Err(e) => fail(error_kind(&e), e.to_string()),
        Ok(result) => match result.results.into_iter().next() {
            Some(doc) if markdown => Response::Markdown {
                id,
                text: doc.content,
            },
            Some(doc) => Response::Ok {
                id,
                text: tables::assemble(ext, doc.content, &doc.tables),
            },
            None => fail("extract", "xberg returned no document".into()),
        },
    }
}

fn serve() -> io::Result<()> {
    // #13950: before anything can hang, so no killed host leaves a worker.
    exit_when_host_is_gone()?;
    depth::watch().map_err(io::Error::other)?; // #14378
    let rt = tokio::runtime::Builder::new_current_thread().build()?;
    let cfg = config();
    let mut input = io::stdin().lock();
    let mut out = BufWriter::new(io::stdout().lock());
    write_line(&mut out, &Hello::current())?;
    let mut header = String::new();
    loop {
        header.clear();
        if input.read_line(&mut header)? == 0 {
            return Ok(());
        }
        let req: Request = serde_json::from_str(header.trim_end())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("bad request: {e}")))?;
        let len = usize::try_from(req.len)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "request too long"))?;
        let mut bytes = vec![0; len];
        input.read_exact(&mut bytes)?;
        let response = convert(&rt, &cfg, &req, bytes);
        write_line(&mut out, &response)?;
    }
}

/// Writes `value` as one JSON line and flushes it.
fn write_line<T: serde::Serialize>(out: &mut impl Write, value: &T) -> io::Result<()> {
    serde_json::to_writer(&mut *out, value).map_err(io::Error::other)?;
    out.write_all(b"\n")?;
    out.flush()
}

/// Why: a health check runs `--version` with stdin open; serving it hung (#13430).
/// What: `--version` or `-V` as the first argument prints
/// `trusty-summarizer-convert <version>` and exits 0 before stdin is read. Any
/// other argv, including none (how the host starts it), serves the protocol.
/// Test: `version_flag_exits_without_reading_stdin`,
/// `no_argument_still_writes_hello_first`
fn main() -> ExitCode {
    // #13430: answer the version flag before `serve` writes hello or reads stdin.
    if let Some(arg) = std::env::args_os().nth(1)
        && (arg == "--version" || arg == "-V")
    {
        println!("{WORKER_BIN} {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    let served = ALLOC
        .limit_from_env()
        .map_err(io::Error::other)
        .and_then(|()| serve());
    match served {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("trusty-summarizer-convert: error: {e}");
            ExitCode::from(1)
        }
    }
}
