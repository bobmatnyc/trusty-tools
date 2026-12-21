//! `trusty-markdown`: converts one local file, or stdin, to Markdown.
//!
//! Why (#13950): the command-line interface to [`trusty_markdown`].
//! What: `trusty-markdown [PATH|-] [--format F] [--worker PATH]
//! [--timeout-ms N] [--max-bytes N]`. With no path, or `-`, it reads stdin
//! and sniffs the format unless `--format` names it. Markdown goes to
//! stdout, ending in a newline. A failure prints
//! `trusty-markdown: error: <kind>: <message>` to stderr and exits 1; a
//! usage error exits 2. No URL input exists: a URL is read as a file name.
//! Test: `tests/cli.rs`

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use trusty_markdown::{DEFAULT_MAX_INPUT_BYTES, Format, MarkdownConverter, Options};

#[derive(Parser)]
#[command(
    version,
    about = "Convert a local document (PDF, DOCX, PPTX, HTML, CSV, JSON, text) to Markdown"
)]
struct Cli {
    /// The file to convert; omit it or pass `-` to read stdin.
    path: Option<PathBuf>,
    /// The input format (pdf, docx, pptx, xlsx, html, csv, json, markdown, text).
    #[arg(long, value_parser = parse_format)]
    format: Option<Format>,
    /// The converter worker binary (default: beside this binary, then PATH).
    #[arg(long, value_name = "PATH")]
    worker: Option<PathBuf>,
    /// Time allowed for one document in the worker, in milliseconds.
    #[arg(long, value_name = "MS")]
    timeout_ms: Option<u64>,
    /// Largest input, in bytes.
    #[arg(long, value_name = "BYTES", default_value_t = DEFAULT_MAX_INPUT_BYTES)]
    max_bytes: u64,
}

fn parse_format(s: &str) -> Result<Format, String> {
    Format::from_name(s).ok_or_else(|| format!("unknown format `{s}`"))
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let mut options = Options {
        max_input_bytes: cli.max_bytes,
        ..Options::default()
    };
    options.convert.worker = cli.worker;
    // One document per run: one worker process is enough.
    options.convert.workers = 1;
    if let Some(ms) = cli.timeout_ms {
        options.convert.timeout_ms = ms;
    }
    let converter = MarkdownConverter::new(&options);
    let result = match cli.path.as_deref() {
        None => converter.convert_reader(std::io::stdin().lock(), cli.format),
        Some(p) if p.as_os_str() == "-" => {
            converter.convert_reader(std::io::stdin().lock(), cli.format)
        }
        Some(p) => converter.convert_path(p, cli.format),
    };
    match result {
        Ok(mut md) => {
            if !md.ends_with('\n') {
                md.push('\n');
            }
            let mut out = std::io::stdout().lock();
            if let Err(e) = out.write_all(md.as_bytes()).and_then(|()| out.flush()) {
                eprintln!("trusty-markdown: error: io: stdout: {e}");
                return ExitCode::from(1);
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("trusty-markdown: error: {}: {e}", e.kind());
            ExitCode::from(1)
        }
    }
}
