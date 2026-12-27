//! The text of one document. #14482
//!
//! Why: a document is untrusted data. A broken or hostile file must cost one
//! entry, not the run, and nothing of its content may reach a log or an error.
//! What: [`text_of`] decodes an export or a text file, and hands a PDF or an
//! Office file to the extractors of trusty-search, which bound what a file
//! may unpack to. That work runs in a thread of its own with a time limit,
//! without log output, and with a panic turned into a reason. The text is cut
//! at [`MAX_TEXT`].
//! Test: `tests/extract_tests.rs`.

use std::io::Write;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::Once;
use std::time::Duration;

use encoding_rs::Encoding;
use trusty_gworkspace::api::drive_reader::DocKind;
use trusty_search::core::extract::{ExtractError, extract_text};

/// The most bytes of text one entry holds.
pub(super) const MAX_TEXT: usize = 64 * 1024;
/// How long one file may take.
const LIMIT: Duration = Duration::from_secs(60);
/// The name of the thread whose panics stay silent.
const THREAD: &str = "drive-extract";
/// The last line of a text that was cut.
const CUT: &str =
    "(The text was cut here. The whole document stands at the address in `resource`.)";

/// A file with no text: empty, or a scan.
pub(super) const NO_TEXT: &str = "no readable text (empty or a scan)";
/// A file that needs a password.
pub(super) const PASSWORD: &str = "needs a password";
/// A file no extractor can read.
pub(super) const DAMAGED: &str = "damaged or in an unknown form";
/// A file that took longer than the limit.
pub(super) const TOO_LONG: &str = "took too long to read";
/// A file over the size limit.
pub(super) const TOO_LARGE: &str = "too large";

/// The start of an Office file in the old container; one with a password has
/// it under a new name as well.
const OLD_OFFICE: [u8; 4] = [0xd0, 0xcf, 0x11, 0xe0];

/// The text of a `kind` file with the content `bytes`, or why there is none.
pub(super) async fn text_of(kind: DocKind, bytes: Vec<u8>) -> Result<String, &'static str> {
    let ending = match kind {
        DocKind::Pdf => ".pdf",
        DocKind::Docx => ".docx",
        DocKind::Pptx => ".pptx",
        DocKind::Xlsx | DocKind::GoogleSheet => ".xlsx",
        _ => return ready(&decoded(&bytes)?),
    };
    if kind != DocKind::Pdf && bytes.starts_with(&OLD_OFFICE) {
        return Err(PASSWORD);
    }
    // Readable by its owner only, and gone when this function ends.
    let file = tempfile::Builder::new().suffix(ending).tempfile();
    let mut file = file.map_err(|_| DAMAGED)?;
    file.write_all(&bytes).map_err(|_| DAMAGED)?;
    drop(bytes);
    let text = apart(file.path().to_path_buf(), LIMIT, |path| {
        extract_text(&path).map(|e| e.text)
    });
    let text = text.await?;
    // A workbook without a cell still has the names of its sheets.
    let empty = |l: &str| l.trim().is_empty() || (l.starts_with("== ") && l.ends_with(" =="));
    if ending == ".xlsx" && text.lines().all(empty) {
        return Err(NO_TEXT);
    }
    ready(&text)
}

/// Run `read` on `path` in a thread of its own, at most for `limit`.
///
/// Why: a thread of the runtime would hold the end of the process until a
/// hanging parser is done; this one ends with the process.
async fn apart<F>(path: PathBuf, limit: Duration, read: F) -> Result<String, &'static str>
where
    F: FnOnce(PathBuf) -> Result<String, ExtractError> + Send + 'static,
{
    silence_panics();
    let (give, take) = tokio::sync::oneshot::channel();
    let work = move || {
        let quiet = tracing::Dispatch::none();
        let got = tracing::dispatcher::with_default(&quiet, || {
            catch_unwind(AssertUnwindSafe(|| read(path)))
        });
        let got = match got {
            Ok(Ok(text)) => Ok(text),
            Ok(Err(e)) => Err(reason(&e)),
            Err(_) => Err(DAMAGED),
        };
        // Nobody waits any more after the limit.
        let _ = give.send(got);
    };
    let thread = std::thread::Builder::new().name(THREAD.into());
    thread
        .stack_size(16 * 1024 * 1024)
        .spawn(work)
        .map_err(|_| DAMAGED)?;
    match tokio::time::timeout(limit, take).await {
        Ok(Ok(got)) => got,
        Ok(Err(_)) => Err(DAMAGED),
        Err(_) => Err(TOO_LONG),
    }
}

/// The fixed words for an extractor's error, whose own text can hold a path.
fn reason(e: &ExtractError) -> &'static str {
    let locked = |s: &str| s.contains("ncrypt") || s.contains("assword");
    match e {
        ExtractError::TooLarge { .. } => TOO_LARGE,
        ExtractError::Pdf(s) if locked(s) => PASSWORD,
        _ => DAMAGED,
    }
}

/// Keep the message of a panic in [`THREAD`] off the screen: it can quote the
/// document.
fn silence_panics() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let before = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if std::thread::current().name() != Some(THREAD) {
                before(info);
            }
        }));
    });
}

/// `bytes` as text: by its byte order mark, else as UTF-8.
fn decoded(bytes: &[u8]) -> Result<String, &'static str> {
    let (charset, bytes) = match Encoding::for_bom(bytes) {
        Some((charset, mark)) => (charset, &bytes[mark..]),
        None => (encoding_rs::UTF_8, bytes),
    };
    let text = charset.decode_without_bom_handling_and_without_replacement(bytes);
    match text {
        Some(text) if !text.contains('\0') => Ok(text.into_owned()),
        _ => Err(DAMAGED),
    }
}

/// `text` as an entry keeps it: clean, without runs of empty lines, cut.
fn ready(text: &str) -> Result<String, &'static str> {
    let clean = super::super::text::clean(text);
    let mut out = String::new();
    let mut gap = 0;
    for line in clean.lines().map(str::trim_end) {
        gap = if line.is_empty() { gap + 1 } else { 0 };
        if gap > 1 || (line.is_empty() && out.is_empty()) {
            continue;
        }
        if out.len() + line.len() + 1 > MAX_TEXT {
            let mut room = MAX_TEXT.saturating_sub(out.len());
            while !line.is_char_boundary(room) {
                room -= 1;
            }
            out.push_str(&line[..room]);
            return Ok(format!("{}\n\n{CUT}", out.trim_end()));
        }
        out.push_str(line);
        out.push('\n');
    }
    match out.trim() {
        "" => Err(NO_TEXT),
        text => Ok(text.to_string()),
    }
}

#[cfg(test)]
#[path = "tests/extract_tests.rs"]
mod tests;
