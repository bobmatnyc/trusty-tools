//! The text of one document. #14482
//!
//! Why: a document is untrusted data. A broken or hostile file must cost one
//! entry, not the run, and nothing of its content may reach a log or an error.
//! What: [`text_of`] decodes an export or a text file, and hands a PDF or an
//! Office file to a [`Reader`], a process of its own that uses the extractors
//! of trusty-search. The text is cut at [`MAX_TEXT`].
//! Test: `tests/extract_tests.rs`.

use std::io::Write;

use encoding_rs::Encoding;
use trusty_gworkspace::api::drive_reader::DocKind;

use super::worker::{Bad, Reader};

/// The most bytes of text one entry holds.
pub(super) const MAX_TEXT: usize = 64 * 1024;
/// The last line of a text that was cut.
const CUT: &str =
    "(The text was cut here. The whole document stands at the address in `resource`.)";

/// A file with no text: empty, or a scan.
pub(super) const NO_TEXT: &str = "no readable text (empty or a scan)";
/// A file that needs a password.
pub(super) const PASSWORD: &str = "needs a password";
/// A file no extractor can read.
pub(super) const DAMAGED: &str = "damaged or in an unknown form";
/// A file over the size limit.
pub(super) const TOO_LARGE: &str = "too large";

/// The start of an Office file in the old container; one with a password has
/// it under a new name as well.
const OLD_OFFICE: [u8; 4] = [0xd0, 0xcf, 0x11, 0xe0];

/// The text of a `kind` file with the content `bytes`, or why there is none.
pub(super) async fn text_of(reader: &Reader, kind: DocKind, bytes: Vec<u8>) -> Result<String, Bad> {
    let ending = match kind {
        DocKind::Pdf => ".pdf",
        DocKind::Docx => ".docx",
        DocKind::Pptx => ".pptx",
        DocKind::Xlsx | DocKind::GoogleSheet => ".xlsx",
        _ => return decoded(&bytes).and_then(|t| ready(&t)).map_err(Bad::Held),
    };
    if kind != DocKind::Pdf && bytes.starts_with(&OLD_OFFICE) {
        return Err(Bad::Held(PASSWORD));
    }
    // Readable by its owner only, and gone when this function ends.
    let file = tempfile::Builder::new().suffix(ending).tempfile();
    // A full disk is no fault of the file.
    let mut file = file.map_err(|_| Bad::NoReader)?;
    file.write_all(&bytes).map_err(|_| Bad::NoReader)?;
    drop(bytes);
    let text = reader.text(file.path()).await?;
    // A workbook without a cell still has the names of its sheets.
    let empty = |l: &str| l.trim().is_empty() || (l.starts_with("== ") && l.ends_with(" =="));
    if ending == ".xlsx" && text.lines().all(empty) {
        return Err(Bad::Held(NO_TEXT));
    }
    ready(&text).map_err(Bad::Held)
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
