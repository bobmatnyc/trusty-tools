//! `trusty-markdown-mcp`: the MCP stdio server.
//!
//! Why (#13950): agents convert local documents through MCP.
//! What: `trusty-markdown-mcp [--root DIR]... [--worker PATH]`. The allowed
//! roots are the `--root` directories, else the working directory; they are
//! canonicalized at start, printed to stderr, and reported in `initialize`.
//! It serves [`trusty_markdown::mcp::Server`] over stdin and stdout, running
//! each conversion on a blocking thread. It opens no socket and has no
//! fetch tool.
//! Test: `tests/mcp.rs` (`stdio_server_answers_over_a_pipe`)

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::Parser;
use trusty_markdown::mcp::Server;
use trusty_markdown::roots::Roots;
use trusty_markdown::{MarkdownConverter, Options};

#[derive(Parser)]
#[command(
    version,
    about = "MCP stdio server: local documents to Markdown, inside allowed roots only"
)]
struct Cli {
    /// A directory the server may read; repeat for more. Default: the
    /// working directory.
    #[arg(long = "root", value_name = "DIR")]
    roots: Vec<PathBuf>,
    /// The converter worker binary (default: beside this binary, then PATH).
    #[arg(long, value_name = "PATH")]
    worker: Option<PathBuf>,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let dirs = if cli.roots.is_empty() {
        match std::env::current_dir() {
            Ok(d) => vec![d],
            Err(e) => {
                eprintln!("trusty-markdown-mcp: error: working directory: {e}");
                return ExitCode::from(1);
            }
        }
    } else {
        cli.roots
    };
    let roots = match Roots::new(&dirs) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("trusty-markdown-mcp: error: {e}");
            return ExitCode::from(1);
        }
    };
    for root in roots.dirs() {
        eprintln!("trusty-markdown-mcp: allowed root {}", root.display());
    }
    let mut options = Options::default();
    options.convert.worker = cli.worker;
    let server = Arc::new(Server::new(MarkdownConverter::new(&options), roots));
    let runtime = match tokio::runtime::Builder::new_multi_thread().build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("trusty-markdown-mcp: error: runtime: {e}");
            return ExitCode::from(1);
        }
    };
    let served = runtime.block_on(trusty_mcp::run_stdio_loop(move |req| {
        let server = Arc::clone(&server);
        async move {
            let id = req.id.clone();
            tokio::task::spawn_blocking(move || server.handle(req))
                .await
                .unwrap_or_else(|e| {
                    trusty_mcp::Response::err(
                        id,
                        trusty_mcp::error_codes::INTERNAL_ERROR,
                        format!("handler failed: {e}"),
                    )
                })
        }
    }));
    match served {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("trusty-markdown-mcp: error: {e}");
            ExitCode::from(1)
        }
    }
}
