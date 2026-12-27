//! trusty-markdown: local documents to Markdown.
//!
//! Why (#13950): one converter for agents and people, reusing the
//! summarizer's converter worker rather than a second copy of the parsers.
//! What: [`MarkdownConverter`] converts bytes or a file. PDF, DOCX, PPTX and
//! HTML go to the `trusty-summarizer-convert` worker process with Markdown
//! output ([`OutputKind::Markdown`]), so this crate never links Xberg and a
//! parser crash costs one file. XLSX goes there only in a build whose
//! worker converts it; the default (Xberg 1.3.10) build refuses it with
//! [`XLSX_OFF`]. CSV becomes a Markdown table; text, Markdown and JSON pass
//! through as UTF-8 ([`text`]). The CLI is `trusty-markdown`; its `mcp`
//! subcommand is the MCP stdio server ([`mcp`], [`roots`]).
//!
//! ```no_run
//! use trusty_markdown::{MarkdownConverter, Options};
//!
//! let converter = MarkdownConverter::new(&Options::default());
//! let md = converter.convert_path(std::path::Path::new("report.pdf"), None)?;
//! println!("{md}");
//! # Ok::<(), trusty_markdown::Error>(())
//! ```
//! Test: `tests/library.rs`

pub mod format;
pub mod mcp;
pub mod roots;
pub mod text;

use std::io::Read;
use std::path::Path;

pub use format::Format;
pub use trusty_summarizer::ConvertConfig;
use trusty_summarizer::WorkerConverter;
pub use trusty_summarizer::convert::XLSX_OFF;
use trusty_summarizer::convert::{ConvertInput, Converter};
use trusty_summarizer::worker::WORKER_FORMATS;
pub use trusty_summarizer::worker::proto::OutputKind;

/// Largest input read by default: 100 MiB.
pub const DEFAULT_MAX_INPUT_BYTES: u64 = 100 * 1024 * 1024;

/// A conversion failure. [`Error::kind`] is a stable short code.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The input cannot be read.
    #[error("{0}")]
    Io(String),
    /// The input is over the size limit.
    #[error("input is {size} bytes, over the {limit}-byte limit")]
    TooLarge {
        /// Input size.
        size: u64,
        /// The limit.
        limit: u64,
    },
    /// #13950: the Markdown would be over the output limit
    /// (`convert.max_output_bytes`); nothing was built.
    #[error("the Markdown would be {size} bytes, over the {limit}-byte output limit")]
    OutputTooLarge {
        /// Size of the Markdown.
        size: u64,
        /// The limit.
        limit: u64,
    },
    /// No format could be chosen, or this build does not convert it.
    #[error("{0}")]
    UnsupportedFormat(String),
    /// Text in an encoding this crate does not read.
    #[error("{0}")]
    Decode(String),
    /// A CSV record could not be parsed.
    #[error("CSV: {0}")]
    Csv(String),
    /// The converter worker failed or refused the document.
    #[error("{0}")]
    Worker(#[from] trusty_summarizer::Error),
}

impl Error {
    /// A short code: `io`, `too_large`, `output_too_large`,
    /// `unsupported_format`, `invalid_text`, `csv`, or the summarizer's code for a worker error
    /// (`worker_missing`, `worker_memory_limit`, `depth_limit`, `conversion_failed`, `no_text_extracted`, ...).
    pub fn kind(&self) -> &'static str {
        match self {
            Error::Io(_) => "io",
            Error::TooLarge { .. } => "too_large",
            Error::OutputTooLarge { .. } => "output_too_large",
            Error::UnsupportedFormat(_) => "unsupported_format",
            Error::Decode(_) => "invalid_text",
            Error::Csv(_) => "csv",
            Error::Worker(e) => e.kind(),
        }
    }
}

/// Settings for a [`MarkdownConverter`].
#[derive(Debug, Clone)]
pub struct Options {
    /// The worker's location, process count and limits (the summarizer's
    /// `[convert]` settings). `max_output_bytes` also limits a CSV table,
    /// which is built in this process (#13950).
    pub convert: ConvertConfig,
    /// Largest input, in bytes.
    pub max_input_bytes: u64,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            convert: ConvertConfig::default(),
            max_input_bytes: DEFAULT_MAX_INPUT_BYTES,
        }
    }
}

/// Converts documents to Markdown.
///
/// Thread-safe; the worker pool is shared by concurrent calls.
#[derive(Debug)]
pub struct MarkdownConverter {
    worker: WorkerConverter,
    max_input_bytes: u64,
    max_output_bytes: u64,
}

impl MarkdownConverter {
    /// A converter with `options`. A missing worker is not an error here;
    /// a worker format then fails with `worker_missing`.
    pub fn new(options: &Options) -> Self {
        MarkdownConverter {
            worker: WorkerConverter::with_output(&options.convert, OutputKind::Markdown),
            max_input_bytes: options.max_input_bytes,
            max_output_bytes: options.convert.max_output_bytes,
        }
    }

    /// Converts `bytes` of `format`; `name` is used only in messages.
    ///
    /// Why: the one conversion path every interface (CLI, MCP, library) uses.
    /// What: worker formats go to the worker with Markdown output; XLSX is
    /// refused with [`XLSX_OFF`] unless the worker build converts it; CSV is
    /// decoded and rendered by [`text::csv_table`], up to
    /// `convert.max_output_bytes`; JSON must be UTF-8 and
    /// passes through (a BOM dropped); text and Markdown are decoded by
    /// [`text::decode`] and pass through.
    /// Errors: [`Error`]; see [`Error::kind`].
    /// Test: `tests/library.rs`
    pub fn convert_bytes(
        &self,
        bytes: &[u8],
        format: Format,
        name: &Path,
    ) -> Result<String, Error> {
        if bytes.len() as u64 > self.max_input_bytes {
            return Err(Error::TooLarge {
                size: bytes.len() as u64,
                limit: self.max_input_bytes,
            });
        }
        match format {
            Format::Xlsx if !WORKER_FORMATS.contains(&"xlsx") => {
                Err(Error::UnsupportedFormat(XLSX_OFF.to_string()))
            }
            f if f.uses_worker() => {
                let input = ConvertInput {
                    path: name,
                    bytes,
                    format: f.name(),
                };
                Ok(self.worker.convert(&input)?)
            }
            Format::Csv => text::csv_table(&text::decode(bytes)?, self.max_output_bytes),
            Format::Json => {
                let body = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
                String::from_utf8(body.to_vec()).map_err(|e| {
                    Error::Decode(format!(
                        "JSON must be UTF-8 (invalid byte at {})",
                        e.utf8_error().valid_up_to()
                    ))
                })
            }
            _ => text::decode(bytes),
        }
    }

    /// Reads and converts the file at `path`. The format is `format`, else
    /// the extension's, else sniffed from the bytes ([`Format::sniff`]).
    pub fn convert_path(&self, path: &Path, format: Option<Format>) -> Result<String, Error> {
        let file =
            std::fs::File::open(path).map_err(|e| Error::Io(format!("{}: {e}", path.display())))?;
        self.convert_file(file, path, format)
    }

    /// Why (#13950 review): the MCP server reads from the handle it checked
    /// against its roots, never by name again.
    /// What: reads at most the size limit from `file` (refusing a
    /// non-regular file, and one whose size is over the limit before
    /// reading) and converts it as [`MarkdownConverter::convert_path`] does;
    /// `path` names the format and appears in messages.
    /// Test: `mcp_read_stops_at_the_size_limit`, `unknown_extension_and_size_limit_are_refused`
    pub fn convert_file(
        &self,
        file: std::fs::File,
        path: &Path,
        format: Option<Format>,
    ) -> Result<String, Error> {
        let bytes = self.read_file(file, path)?;
        let format = format
            .or_else(|| Format::from_path(path))
            .or_else(|| sniff_known(path, &bytes))
            .ok_or_else(|| unknown_extension(path))?;
        self.convert_bytes(&bytes, format, path)
    }

    /// Reads `reader` (stdin) up to the size limit and converts it. The
    /// format is `format`, else sniffed.
    pub fn convert_reader(
        &self,
        reader: impl Read,
        format: Option<Format>,
    ) -> Result<String, Error> {
        let mut bytes = Vec::new();
        reader
            .take(self.max_input_bytes.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|e| Error::Io(format!("stdin: {e}")))?;
        let format = format.unwrap_or_else(|| Format::sniff(&bytes));
        self.convert_bytes(&bytes, format, Path::new("stdin"))
    }

    /// Reads an open file: refuses one over the limit before reading, and
    /// stops one byte past the limit if it grew, so a read is bounded.
    fn read_file(&self, file: std::fs::File, path: &Path) -> Result<Vec<u8>, Error> {
        let io = |e: std::io::Error| Error::Io(format!("{}: {e}", path.display()));
        let meta = file.metadata().map_err(io)?;
        if !meta.is_file() {
            return Err(Error::Io(format!("{}: not a file", path.display())));
        }
        let too_large = |size| Error::TooLarge {
            size,
            limit: self.max_input_bytes,
        };
        if meta.len() > self.max_input_bytes {
            return Err(too_large(meta.len()));
        }
        let mut bytes = Vec::new();
        file.take(self.max_input_bytes.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(io)?;
        if bytes.len() as u64 > self.max_input_bytes {
            return Err(too_large(bytes.len() as u64));
        }
        Ok(bytes)
    }
}

/// A file with no extension is sniffed; one with an unknown extension is not
/// guessed at, so `report.doc` is refused rather than read as text.
fn sniff_known(path: &Path, bytes: &[u8]) -> Option<Format> {
    path.extension().is_none().then(|| Format::sniff(bytes))
}

fn unknown_extension(path: &Path) -> Error {
    let names: Vec<&str> = Format::ALL.iter().map(|f| f.name()).collect();
    Error::UnsupportedFormat(format!(
        "{}: unknown extension; name the format ({})",
        path.display(),
        names.join(", ")
    ))
}
