//! `trusty-markdown`: converts one local file, or stdin, to Markdown; its
//! `mcp` subcommand is the MCP stdio server.
//!
//! Why (#13950): one binary for the CLI and the MCP server (Architect
//! ruling: simplest first).
//! What: `trusty-markdown [PATH|-] [--format F] [--worker PATH]
//! [--timeout-ms N] [--memory-limit-mb N] [--max-bytes N]`. With no path, or `-`, it reads stdin
//! and sniffs the format unless `--format` names it. Markdown goes to
//! stdout, ending in a newline. A failure prints
//! `trusty-markdown: error: <kind>: <message>` to stderr and exits 1; a
//! usage error exits 2. No URL input exists: a URL is read as a file name.
//! A file named `mcp` is converted as `./mcp`.
//!
//! `trusty-markdown mcp [--root DIR]... [--worker PATH]
//! [--memory-limit-mb N] [--max-bytes N]` serves MCP on stdin
//! and stdout. The allowed roots are the `--root` directories, else the
//! working directory; they are canonicalized at start, printed to stderr,
//! and reported in `initialize`. A missing root exits 1.
//! Test: `tests/cli.rs`, `tests/mcp.rs`

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use trusty_markdown::mcp::{Server, serve_stdio};
use trusty_markdown::roots::Roots;
use trusty_markdown::{DEFAULT_MAX_INPUT_BYTES, Format, MarkdownConverter, Options};
use trusty_summarizer::worker::memory_limit::DEFAULT_MEMORY_LIMIT_MB;

#[derive(Parser)]
#[command(
    version,
    about = "Convert a local document (PDF, DOCX, PPTX, HTML, CSV, JSON, text) to Markdown",
    args_conflicts_with_subcommands = true
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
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
    /// Memory the worker may use, in MB; a document that needs more is refused.
    #[arg(long, value_name = "MB", default_value_t = DEFAULT_MEMORY_LIMIT_MB, value_parser = clap::value_parser!(u64).range(1..))]
    memory_limit_mb: u64,
    /// Largest input, in bytes.
    #[arg(long, value_name = "BYTES", default_value_t = DEFAULT_MAX_INPUT_BYTES)]
    max_bytes: u64,
}

#[derive(Subcommand)]
enum Command {
    /// Serve MCP on stdin/stdout, reading only inside the allowed roots.
    Mcp {
        /// A directory the server may read; repeat for more. Default: the
        /// working directory.
        #[arg(long = "root", value_name = "DIR")]
        roots: Vec<PathBuf>,
        /// The converter worker binary (default: beside this binary, then PATH).
        #[arg(long, value_name = "PATH")]
        worker: Option<PathBuf>,
        /// Memory each worker may use, in MB; a document that needs more is refused.
        #[arg(long, value_name = "MB", default_value_t = DEFAULT_MEMORY_LIMIT_MB, value_parser = clap::value_parser!(u64).range(1..))]
        memory_limit_mb: u64,
        /// Largest file a call reads, in bytes.
        #[arg(long, value_name = "BYTES", default_value_t = DEFAULT_MAX_INPUT_BYTES)]
        max_bytes: u64,
    },
}

fn parse_format(s: &str) -> Result<Format, String> {
    Format::from_name(s).ok_or_else(|| format!("unknown format `{s}`"))
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        Some(Command::Mcp {
            roots,
            worker,
            memory_limit_mb,
            max_bytes,
        }) => mcp(roots, worker, memory_limit_mb, max_bytes),
        None => convert(cli),
    }
}

fn convert(cli: Cli) -> ExitCode {
    let mut options = Options {
        max_input_bytes: cli.max_bytes,
        ..Options::default()
    };
    options.convert.worker = cli.worker;
    options.convert.memory_limit_mb = cli.memory_limit_mb;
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

fn mcp(
    dirs: Vec<PathBuf>,
    worker: Option<PathBuf>,
    memory_limit_mb: u64,
    max_bytes: u64,
) -> ExitCode {
    let fail = |e: String| {
        eprintln!("trusty-markdown mcp: error: {e}");
        ExitCode::from(1)
    };
    let dirs = if dirs.is_empty() {
        match std::env::current_dir() {
            Ok(d) => vec![d],
            Err(e) => return fail(format!("working directory: {e}")),
        }
    } else {
        dirs
    };
    let roots = match Roots::new(&dirs) {
        Ok(r) => r,
        Err(e) => return fail(e),
    };
    for root in roots.dirs() {
        eprintln!("trusty-markdown mcp: allowed root {}", root.display());
    }
    let mut options = Options {
        max_input_bytes: max_bytes,
        ..Options::default()
    };
    options.convert.worker = worker;
    options.convert.memory_limit_mb = memory_limit_mb;
    match serve_stdio(Server::new(MarkdownConverter::new(&options), roots)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => fail(e),
    }
}
