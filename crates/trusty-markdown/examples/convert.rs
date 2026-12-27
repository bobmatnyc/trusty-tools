//! Converts each file named on the command line through the library.
//!
//! Why (#13967): the standalone-install check must show that a program
//! linking `trusty-markdown` finds an installed worker with no setup.
//! What: prints the worker `locate_worker` finds (or why none) to stderr,
//! then converts every argument with default [`Options`], printing
//! `== <path>` and the Markdown to stdout. Exits 1 if any file fails.
//! Test: `scripts/check_markdown_standalone.sh`
//!
//! ```text
//! cargo run -p trusty-markdown --example convert -- report.pdf slides.pptx
//! ```

use std::path::Path;
use std::process::ExitCode;

use trusty_markdown::{MarkdownConverter, Options};

fn main() -> ExitCode {
    match trusty_summarizer::worker::locate_worker(None) {
        Ok(p) => eprintln!("convert example: worker {}", p.display()),
        Err(e) => eprintln!("convert example: no worker: {e}"),
    }
    let converter = MarkdownConverter::new(&Options::default());
    let mut failed = false;
    for arg in std::env::args_os().skip(1) {
        let path = Path::new(&arg);
        match converter.convert_path(path, None) {
            Ok(md) => println!("== {}\n{md}", path.display()),
            Err(e) => {
                eprintln!("convert example: {}: {}: {e}", path.display(), e.kind());
                failed = true;
            }
        }
    }
    if failed {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}
