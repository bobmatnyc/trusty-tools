//! Native document text extraction: pdf/docx/pptx/xls/xlsx/xlsm (issue #2923,
//! `.pptx` added by #6938).
//!
//! Why: the walker previously hard-skipped `.pdf` (via `BINARY_EXTS`) and
//! silently dropped `.docx`/`.xls`/`.xlsx` (absent from `SOURCE_EXTS`), so
//! office documents in an indexed repo were invisible to search. This module
//! is the single seam both the reindex/ingest path (`service::reindex::batch`)
//! and the live watcher (`service::watch_loop`) call through so their
//! behaviour for these formats stays identical.
//!
//! What: [`extract_text`] dispatches on file extension to a per-format
//! submodule ([`pdf`], [`docx`], [`pptx`], [`xlsx`]) and returns the extracted text
//! plus an optional human-readable warning. The extracted text is handed to
//! the existing `chunk_ast` entry point exactly like any other file's raw
//! content — because none of these extensions are recognised by
//! `chunk_ast`'s tree-sitter `language_for` table or `chunk_document`'s
//! structured-format table, it naturally falls back to the sliding-window
//! `chunk_text` chunker, never tree-sitter.
//!
//! OCR for scanned/image-only PDFs is explicitly OUT OF SCOPE for v1: when a
//! PDF's extracted text is (near-)empty despite a non-trivial file size, the
//! caller gets `Extracted::warning` set so it can surface a warning instead
//! of silently indexing nothing (see [`pdf::extract`]).
//!
//! Test: dispatch coverage lives in `tests` below; per-format extraction
//! correctness lives in each submodule's own `#[cfg(test)]` block.

mod chat_table_bounds;
pub mod chat_tables;
pub mod docx;
mod ooxml;
pub mod pascal;
pub mod pdf;
pub mod pptx;
pub mod xlsx;

use std::path::Path;

use thiserror::Error;

/// File extensions this module can extract text from (issue #2923).
///
/// Why: shared by the walker (extension allowlist + size-cap selection) and
/// the ingest/watch call sites (dispatch decision) so the three never drift.
/// What: lowercase extensions, no leading dot.
/// Test: `test_is_extractable_ext`.
// #6938: `pptx` decks extracted to nothing until this list named them.
pub const EXTRACT_EXTS: &[&str] = &["pdf", "docx", "pptx", "xls", "xlsx", "xlsm"];

/// Per-file size cap (bytes) for the [`EXTRACT_EXTS`] formats — larger than
/// the walker's default 1 MiB `MAX_FILE_BYTES` source-file cap.
///
/// Why: real-world PDFs and spreadsheets routinely exceed 1 MiB from embedded
/// fonts, images, or formatting metadata even when their extractable TEXT is
/// small, so the global 1 MiB cap would silently exclude legitimate office
/// documents before extraction ever runs. 10 MiB comfortably covers realistic
/// single documents while still bounding worst-case extraction cost (a
/// pathological 10 MiB PDF/XLSX is still a bounded, one-shot parse).
/// What: a `u64` byte count; the DEFAULT of the per-index office cap
/// (`service::size_caps::FileSizeCaps::office`, #11655).
/// Test: `service::walker` tests exercise the walker-side wiring.
pub const MAX_OFFICE_FILE_BYTES: u64 = 10 * 1024 * 1024;

/// Cap on the EXTRACTED text itself (bytes), independent of the source file
/// size cap above.
///
/// Why: bounds memory/CPU for pathological inputs (e.g. a spreadsheet with
/// millions of sparsely-populated cells) that pass the file-size cap but
/// would otherwise produce an unbounded text blob before chunking ever sees
/// it. 5 MiB of extracted text is already far more than any reasonable
/// office document's meaningful content.
/// What: extracted text longer than this is truncated at a UTF-8 character
/// boundary.
/// Test: `test_extract_text_truncates_oversized_output`.
pub const MAX_EXTRACTED_TEXT_BYTES: usize = 5 * 1024 * 1024;

/// Wall-clock budget for a single file's extraction on the blocking pool.
///
/// Why: a pathological input (e.g. a PDF that sends `pdf-extract` into a
/// quadratic parse) would otherwise pin a `spawn_blocking` pool thread
/// forever, and watch-triggered re-extraction of the same file compounds the
/// leak until the pool starves. 30s is far beyond any legitimate 10 MiB
/// office document while still bounding how long an ingest slot can stall.
/// What: enforced in [`read_content`] via `tokio::time::timeout`; on expiry
/// the file is treated exactly like an extraction failure (skip + log at the
/// call sites). NOTE: `spawn_blocking` tasks cannot be cancelled — the
/// abandoned thread runs to completion in the background; the timeout bounds
/// pipeline stalling, not the thread itself.
/// Test: `test_run_extract_with_timeout_times_out`,
/// `test_run_extract_with_timeout_passes_through_success`.
pub const EXTRACT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Return `true` when `ext` (no leading dot, any case) is a format
/// [`extract_text`] can handle.
///
/// Why: single predicate shared by the walker's extension allowlist / size
/// cap selection and any future caller that needs to know "is this an office
/// document" without duplicating the [`EXTRACT_EXTS`] membership check.
/// What: case-insensitive membership test.
/// Test: `test_is_extractable_ext`.
pub fn is_extractable_ext(ext: &str) -> bool {
    EXTRACT_EXTS.iter().any(|e| e.eq_ignore_ascii_case(ext))
}

/// Errors produced while extracting text from an office document.
#[derive(Debug, Error)]
pub enum ExtractError {
    #[error("unsupported extension: {0}")]
    UnsupportedExtension(String),
    #[error("read {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("{path} is {size} bytes, over the {cap} byte office-document cap")]
    TooLarge { path: String, size: u64, cap: u64 },
    #[error("pdf extraction failed: {0}")]
    Pdf(String),
    #[error("docx extraction failed: {0}")]
    Docx(String),
    // #6938: mirrors Docx so a failure names the format the caller handed in.
    #[error("pptx extraction failed: {0}")]
    Pptx(String),
    #[error("spreadsheet extraction failed: {0}")]
    Xlsx(String),
}

/// The result of a successful extraction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extracted {
    /// Plain text handed to the existing document/sliding-window chunker.
    pub text: String,
    /// Set when extraction technically succeeded but the format-specific
    /// extractor judged the result suspect (currently: a PDF whose extracted
    /// text is near-empty despite a non-trivial file — most likely
    /// scanned/image-only). `None` means extraction is trusted as-is.
    pub warning: Option<String>,
}

/// Extract text from `path` based on its extension.
///
/// Why: the single entry point both the reindex/ingest batch reader and the
/// watcher call instead of `read_to_string` for [`EXTRACT_EXTS`] files. The
/// [`MAX_OFFICE_FILE_BYTES`] check here is deliberately redundant with the
/// walker's `should_skip_path` size gate (issue #3367): the walker is the
/// primary defense for the ingest/watch paths, but this function is a public
/// library entry point any future caller could reach directly, and a
/// malformed/oversized document handed straight to a vulnerable parser is
/// exactly the DoS blast radius this cap exists to bound — the extraction
/// module must not depend on every caller remembering to gate it upstream.
/// What: dispatches to the per-format submodule, then enforces
/// [`MAX_EXTRACTED_TEXT_BYTES`] on the result.
/// Test: `test_dispatch_unsupported_extension_errors`,
/// `test_extract_text_truncates_oversized_output`,
/// `test_extract_text_rejects_oversized_input`, plus each submodule's own
/// tests for format-specific correctness.
pub fn extract_text(path: &Path) -> Result<Extracted, ExtractError> {
    extract_text_with_cap(path, MAX_OFFICE_FILE_BYTES)
}

/// [`extract_text`] against an index's own office/PDF cap (#11655).
///
/// Why: a cap raised in project config must be honoured here too, or the
/// walker admits a document this refuses as `TooLarge`.
/// What: identical to [`extract_text`] with `cap` in place of
/// [`MAX_OFFICE_FILE_BYTES`].
/// Test: `raised_office_cap_is_honoured_by_extraction`.
pub fn extract_text_with_cap(path: &Path, cap: u64) -> Result<Extracted, ExtractError> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !is_extractable_ext(&ext) {
        return Err(ExtractError::UnsupportedExtension(ext));
    }

    let meta = std::fs::metadata(path).map_err(|source| ExtractError::Io {
        path: path.display().to_string(),
        source,
    })?;
    // #13137: opening a cloud-only file makes the provider download it.
    if crate::core::cloud_file::is_dataless(&meta) {
        return Err(ExtractError::Io {
            path: path.display().to_string(),
            source: std::io::Error::other("cloud-only (not downloaded); not read"),
        });
    }
    let size = meta.len();
    if size > cap {
        return Err(ExtractError::TooLarge {
            path: path.display().to_string(),
            size,
            cap,
        });
    }

    let mut extracted = match ext.as_str() {
        "pdf" => pdf::extract(path)?,
        "docx" => docx::extract(path)?,
        "pptx" => pptx::extract(path)?,
        "xls" | "xlsx" | "xlsm" => xlsx::extract(path, cap)?,
        other => return Err(ExtractError::UnsupportedExtension(other.to_string())),
    };

    if extracted.text.len() > MAX_EXTRACTED_TEXT_BYTES {
        let cut = crate::truncate_at_char_boundary(&extracted.text, MAX_EXTRACTED_TEXT_BYTES).len();
        extracted.text.truncate(cut);
    }

    Ok(extracted)
}

/// Read `path`'s content for indexing, routing [`EXTRACT_EXTS`] formats
/// through [`extract_text`] instead of treating them as UTF-8 text.
///
/// Why: the single async seam both `service::reindex::batch` (initial
/// index/reindex) and `service::watch_loop` (live file watch) call so the two
/// paths behave identically for office documents — the bug this module fixes
/// (issue #2923) was exactly that watch_loop's `read_to_string` assumption
/// diverged from what a format-aware ingest path would need.
/// What: dispatches on extension. Extraction runs on `tokio::task::spawn_blocking`
/// since `pdf-extract`/`calamine`/`zip` are synchronous parsers, bounded by
/// [`EXTRACT_TIMEOUT`] (expiry is reported as an ordinary extraction error, so
/// both call sites skip + log it); a non-fatal
/// extraction warning (e.g. a likely-scanned PDF) is logged via `tracing::warn!`
/// rather than propagated as an error — the file is still indexed with
/// whatever text (possibly none) was recovered. Plain-text extensions fall
/// through to [`read_text`].
/// What: returns the text, or a `Display`-able error string (kept as `String`
/// rather than `std::io::Error` so both read and extraction failures share one
/// error type for callers' `format!("read: {e}")`-style logging).
/// Test: `core::extract::{pdf,docx,pptx,xlsx}` cover per-format extraction
/// directly; `service::walker` covers the extension-allowlist wiring this
/// function's callers depend on.
pub async fn read_content(path: &Path) -> Result<String, String> {
    read_content_with_cap(path, MAX_OFFICE_FILE_BYTES).await
}

/// [`read_content`] against an index's own office/PDF cap (#11655).
///
/// What: office documents go through [`extract_text_with_cap`]; plain text is
/// read unchanged (its cap is enforced by the walker and watcher gates).
/// Test: `raised_office_cap_is_honoured_by_extraction`.
pub async fn read_content_with_cap(path: &Path, cap: u64) -> Result<String, String> {
    read_content_classified(path, cap)
        .await
        .map_err(|e| e.to_string())
}

/// Why a [`read_content_classified`] read failed, typed by whether a retry
/// can succeed.
///
/// Why (#13137): the watcher defers an edit to a rescan only when the failure
/// can clear; a file that will never read (bad encoding, a corrupt document,
/// no permission) must not arm a rescan on every save.
/// Test: `edit_whose_read_times_out_is_deferred_to_rescan_not_dropped`,
/// `non_utf8_save_does_not_arm_a_rescan`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadFailure {
    /// The read or extraction timed out, its slot wait was cancelled, or the
    /// filesystem answered an error that can pass (#14513: busy, network, I/O).
    Transient(String),
    /// Any other failure; retrying the same bytes fails the same way.
    Permanent(String),
    /// #14513: the file was read, but the index did not take it.
    NotIndexed(String),
}

impl ReadFailure {
    /// The error, for a log line.
    pub(crate) fn message(&self) -> &str {
        match self {
            Self::Transient(err) | Self::Permanent(err) | Self::NotIndexed(err) => err,
        }
    }

    /// Classify a filesystem error; `message` is what the caller logs.
    ///
    /// Why (#14513): a permanent failure owes no rescan, so an error that can
    /// pass must not be called permanent.
    /// What: the kinds that name the file's own state are `Permanent`, and so
    /// is `Other`, which this module makes itself (cloud-only, a panic). The
    /// rest is `Transient`.
    /// Test: `an_io_error_that_can_pass_is_transient`.
    fn from_io(kind: std::io::ErrorKind, message: String) -> Self {
        use std::io::ErrorKind as Kind;
        match kind {
            Kind::NotFound
            | Kind::PermissionDenied
            | Kind::InvalidData
            | Kind::InvalidInput
            | Kind::IsADirectory
            | Kind::NotADirectory
            | Kind::Unsupported
            | Kind::Other => Self::Permanent(message),
            _ => Self::Transient(message),
        }
    }
}

impl std::fmt::Display for ReadFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

/// [`read_content_with_cap`] with a typed [`ReadFailure`] (#13137).
///
/// What: an I/O error is typed by its kind, where `TimedOut` and `Interrupted`
/// (the slot wait was cancelled) are `Transient`; an extraction also fails
/// `Transient` when it timed out or was cancelled. Everything else is
/// `Permanent`.
/// Test: `non_utf8_save_does_not_arm_a_rescan`,
/// `an_io_error_that_can_pass_is_transient`.
pub async fn read_content_classified(path: &Path, cap: u64) -> Result<String, ReadFailure> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !is_extractable_ext(&ext) {
        let read = read_text(path).await;
        return read.map_err(|e| ReadFailure::from_io(e.kind(), e.to_string()));
    }

    let owned = path.to_path_buf();
    let path_str = owned.display().to_string();
    let extracted = run_extract_in_slots(
        &crate::core::bounded_io::read_slots(),
        move || extract_text_with_cap(&owned, cap),
        crate::core::bounded_io::read_limit(EXTRACT_TIMEOUT),
    )
    .await?;
    if let Some(warning) = extracted.warning {
        tracing::warn!(path = %path_str, %warning, "office document extraction warning");
    }
    Ok(extracted.text)
}

/// Longest a plain-text read may take before it is abandoned (#13137).
pub const READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Read a plain-text file as the indexer and `grep` see it.
///
/// Why: a Delphi source is often Windows-1252, which `read_to_string` refuses,
/// so the file was dropped from the index and skipped by `grep`. Both callers
/// read through this one function so they agree on the text. #13137: a read
/// in a cloud-storage folder can stall or trigger a download, so the read is
/// bounded and a cloud-only file is never opened.
/// What: [`read_text_within`] with [`READ_TIMEOUT`].
/// Test: `pascal_sources_are_read_as_text`, `stalled_read_times_out`.
pub async fn read_text(path: &Path) -> std::io::Result<String> {
    read_text_within(path, crate::core::bounded_io::read_limit(READ_TIMEOUT)).await
}

/// [`read_text`] with an explicit deadline.
///
/// What: refuses a dataless (cloud-only) file from its metadata, then reads.
/// A [`pascal::PASCAL_EXTS`] file (any case) is read as bytes and run through
/// [`pascal::decode`]; every other file is `read_to_string` unchanged. The
/// stat and read run on one blocking thread that holds a
/// [`crate::core::bounded_io::read_slots`] permit until it returns (#13137),
/// so stalled reads cannot fill the blocking pool. Past `limit` (permit wait
/// included) the read answers `ErrorKind::TimedOut` and the thread is
/// abandoned with its permit.
/// Test: `stalled_read_times_out`, `slot_cap_holds_while_an_abandoned_read_runs`.
pub async fn read_text_within(path: &Path, limit: std::time::Duration) -> std::io::Result<String> {
    use crate::core::bounded_io::{read_slots, run_with_slot, BoundedError};
    let owned = path.to_path_buf();
    let read = move || -> std::io::Result<String> {
        // #13137: opening a cloud-only file makes the provider download it.
        if crate::core::cloud_file::is_dataless(&std::fs::metadata(&owned)?) {
            return Err(std::io::Error::other(format!(
                "{} is cloud-only (not downloaded); not read",
                owned.display()
            )));
        }
        let ext = owned.extension().and_then(|e| e.to_str()).unwrap_or("");
        if pascal::is_pascal_ext(ext) {
            return std::fs::read(&owned).map(|bytes| pascal::decode(ext, bytes));
        }
        std::fs::read_to_string(&owned)
    };
    match run_with_slot(&read_slots(), read, limit).await {
        Ok(result) => result,
        Err(BoundedError::TimedOut(_)) => Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            format!("read of {} timed out after {limit:?}", path.display()),
        )),
        Err(BoundedError::Panicked(_)) => Err(std::io::Error::other(format!(
            "read of {} panicked",
            path.display()
        ))),
        // #13137: `Interrupted` marks it retryable for the watcher.
        Err(BoundedError::Cancelled) => Err(std::io::Error::new(
            std::io::ErrorKind::Interrupted,
            format!(
                "read of {} cancelled: runtime shutting down",
                path.display()
            ),
        )),
    }
}

/// Run a synchronous extraction closure on the blocking pool with a wall-clock
/// timeout, holding a read slot of `slots`.
///
/// Why: isolates the timeout/panic-containment plumbing from [`read_content`]
/// so the timeout path is unit-testable with a deliberately slow closure
/// instead of needing a real pathological document. A panicking parser
/// (pdf-extract has known panic paths on malformed input) is contained as an
/// error, never propagated. #13137: the slot is held until the blocking
/// thread returns, like a plain-text read, so stalled extractions count
/// against the same cap.
/// What: [`crate::core::bounded_io::run_with_slot`] around `f`. A timeout or
/// a cancelled slot wait is [`ReadFailure::Transient`]; a panic or an
/// extraction error is [`ReadFailure::Permanent`]. #14513: an I/O error is
/// typed by its kind. See [`EXTRACT_TIMEOUT`]'s
/// docs for the cannot-cancel-blocking-thread caveat.
/// Test: `test_run_extract_with_timeout_times_out`,
/// `test_run_extract_with_timeout_passes_through_success`,
/// `stalled_extraction_holds_its_slot_and_a_cloud_only_pdf_is_not_opened`.
async fn run_extract_in_slots<F>(
    slots: &std::sync::Arc<tokio::sync::Semaphore>,
    f: F,
    limit: std::time::Duration,
) -> Result<Extracted, ReadFailure>
where
    F: FnOnce() -> Result<Extracted, ExtractError> + Send + 'static,
{
    use crate::core::bounded_io::{run_with_slot, BoundedError};
    match run_with_slot(slots, f, limit).await {
        Ok(result) => result.map_err(|e| match &e {
            ExtractError::Io { source, .. } => ReadFailure::from_io(source.kind(), e.to_string()),
            _ => ReadFailure::Permanent(e.to_string()),
        }),
        Err(BoundedError::TimedOut(_)) => Err(ReadFailure::Transient(format!(
            "extraction timed out after {limit:?}"
        ))),
        Err(BoundedError::Panicked(_)) => {
            Err(ReadFailure::Permanent("extract task panicked".to_string()))
        }
        Err(BoundedError::Cancelled) => {
            Err(ReadFailure::Transient("extract task cancelled".to_string()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #13137: a read that never answers ends at its deadline. A FIFO with no
    /// writer blocks `open` the way a stalled cloud read does.
    #[cfg(unix)]
    #[tokio::test]
    async fn stalled_read_times_out() {
        use std::os::unix::ffi::OsStrExt;
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("stall.txt");
        let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).expect("no NUL");
        // SAFETY: NUL-terminated path in a private temp dir; creates the node.
        let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
        assert_eq!(rc, 0, "mkfifo: {}", std::io::Error::last_os_error());

        let outcome = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            read_text_within(&path, std::time::Duration::from_millis(200)),
        )
        .await;
        // Release the abandoned reader so the runtime can shut down.
        drop(std::fs::OpenOptions::new().write(true).open(&path));
        let err = outcome
            .expect("the read must end at its deadline")
            .expect_err("a stalled read is an error");
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut, "{err}");
    }

    /// #14513: a busy file or a network fault can pass; a missing permission or
    /// bytes that are not text cannot.
    #[cfg(unix)]
    #[test]
    fn an_io_error_that_can_pass_is_transient() {
        let transient = |e: std::io::Error| {
            matches!(
                ReadFailure::from_io(e.kind(), e.to_string()),
                ReadFailure::Transient(_)
            )
        };
        for code in [libc::EIO, libc::EBUSY, libc::ESTALE, libc::ETIMEDOUT] {
            let err = std::io::Error::from_raw_os_error(code);
            assert!(transient(err), "errno {code}");
        }
        for code in [libc::EACCES, libc::EPERM, libc::ENOENT] {
            let err = std::io::Error::from_raw_os_error(code);
            assert!(!transient(err), "errno {code}");
        }
        assert!(!transient(std::io::ErrorKind::InvalidData.into()));
        assert!(!transient(std::io::Error::other("cloud-only")));
    }

    #[test]
    fn test_is_extractable_ext() {
        assert!(is_extractable_ext("pdf"));
        assert!(is_extractable_ext("PDF"));
        assert!(is_extractable_ext("docx"));
        assert!(is_extractable_ext("pptx")); // #6938
        assert!(is_extractable_ext("PPTX"));
        assert!(is_extractable_ext("xlsx"));
        assert!(is_extractable_ext("xls"));
        assert!(is_extractable_ext("xlsm"));
        assert!(!is_extractable_ext("txt"));
        assert!(!is_extractable_ext("doc")); // legacy binary .doc: out of scope
    }

    /// #6938: `.pptx` was absent from [`EXTRACT_EXTS`], so every PowerPoint
    /// deck in an indexed tree extracted to nothing. Drives a real two-slide
    /// deck end-to-end through the public entry point, because that dispatch
    /// is what the walker, the watcher, and M005's re-chunk all reach.
    #[test]
    fn test_extract_text_reads_pptx_slides_in_order_with_notes() {
        use std::io::Write;
        const NS: &str = r#"xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main""#;
        let slide = |paras: &str| {
            format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><p:sld {NS}><p:cSld><p:spTree><p:sp><p:txBody>{paras}</p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#
            )
        };
        let para = |t: &str| format!("<a:p><a:r><a:t>{t}</a:t></a:r></a:p>");

        let mut buf = Vec::new();
        {
            let cursor = std::io::Cursor::new(&mut buf);
            let mut zip = zip::ZipWriter::new(cursor);
            let opts = zip::write::SimpleFileOptions::default();
            zip.start_file("ppt/slides/slide1.xml", opts).unwrap();
            let one = slide(&format!("{}{}", para("Title one"), para("Bullet A")));
            zip.write_all(one.as_bytes()).unwrap();
            zip.start_file("ppt/slides/slide2.xml", opts).unwrap();
            zip.write_all(slide(&para("Second slide")).as_bytes())
                .unwrap();
            zip.start_file("ppt/notesSlides/notesSlide1.xml", opts)
                .unwrap();
            zip.write_all(slide(&para("Speaker note for one")).as_bytes())
                .unwrap();
            zip.finish().unwrap();
        }
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("deck.pptx");
        std::fs::write(&path, buf).unwrap();

        let text = extract_text(&path)
            .expect("pptx extraction must succeed")
            .text;
        let at = |needle: &str| {
            text.find(needle)
                .unwrap_or_else(|| panic!("{needle:?} missing from: {text}"))
        };
        // One paragraph per <a:p>, matching the docx paragraph-break convention.
        assert!(text.contains("Title one\n\nBullet A"), "{text}");
        // Slide order, and each slide's notes appended after that slide's text.
        assert!(at("Title one") < at("Speaker note for one"), "{text}");
        assert!(at("Speaker note for one") < at("Second slide"), "{text}");
    }

    #[test]
    fn test_dispatch_unsupported_extension_errors() {
        let err = extract_text(Path::new("notes.txt")).unwrap_err();
        assert!(matches!(err, ExtractError::UnsupportedExtension(ref e) if e == "txt"));
    }

    #[test]
    fn test_extract_text_truncates_oversized_output() {
        // Drive a REAL oversized extraction end-to-end through extract_text
        // (not a re-implementation of the truncation loop): a docx whose
        // single run exceeds MAX_EXTRACTED_TEXT_BYTES of text. DEFLATE keeps
        // the on-disk container tiny (well under MAX_OFFICE_FILE_BYTES) and
        // the document.xml stays under docx's 50 MiB decompression cap, so
        // only the extracted-text cap can be the limiting factor here.
        use std::io::Write;
        let big_run = "x".repeat(MAX_EXTRACTED_TEXT_BYTES + 4096);
        let document_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>{big_run}</w:t></w:r></w:p></w:body></w:document>"#
        );
        let mut buf = Vec::new();
        {
            let cursor = std::io::Cursor::new(&mut buf);
            let mut zip = zip::ZipWriter::new(cursor);
            let opts = zip::write::SimpleFileOptions::default();
            zip.start_file("word/document.xml", opts).unwrap();
            zip.write_all(document_xml.as_bytes()).unwrap();
            zip.finish().unwrap();
        }
        assert!(
            (buf.len() as u64) < MAX_OFFICE_FILE_BYTES,
            "fixture container must stay under the office file cap"
        );
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("huge.docx");
        std::fs::write(&path, buf).unwrap();

        let extracted = extract_text(&path).expect("extraction must succeed");
        assert!(
            extracted.text.len() <= MAX_EXTRACTED_TEXT_BYTES,
            "extracted text must be truncated to the cap (got {})",
            extracted.text.len()
        );
        assert!(
            extracted.text.starts_with("xxx"),
            "truncation must keep the leading content"
        );
    }

    #[test]
    fn test_extract_text_rejects_oversized_input() {
        // Defense in depth (issue #3367): extract_text must reject an
        // over-cap file itself, not merely rely on the walker's
        // should_skip_path gate — a future caller could reach this function
        // without going through the walker at all.
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("huge.pdf");
        let oversized = vec![0u8; (MAX_OFFICE_FILE_BYTES + 1) as usize];
        std::fs::write(&path, &oversized).unwrap();

        let err = extract_text(&path).expect_err("oversized input must be rejected");
        assert!(
            matches!(err, ExtractError::TooLarge { cap, .. } if cap == MAX_OFFICE_FILE_BYTES),
            "expected TooLarge error, got: {err}"
        );
    }

    /// Delphi sources in Windows-1252 were refused by `read_to_string` and so
    /// never indexed. Drives the shared read path and the chunker: Pascal text
    /// of either encoding and any extension case yields chunks, a binary form
    /// yields none and no error, and a non-UTF-8 file of another type is
    /// still refused as before.
    #[tokio::test]
    async fn pascal_sources_are_read_as_text() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let write = |name: &str, bytes: &[u8]| {
            let p = tmp.path().join(name);
            std::fs::write(&p, bytes).unwrap();
            p
        };
        let ansi = write(
            "PROJECT.DPR",
            b"program Project;\n// caf\xE9 \x80\nbegin\nend.\n",
        );
        let utf8 = write("Unit1.pas", "unit Unit1;\n// café\nend.\n".as_bytes());
        let text_form = write(
            "Main.dfm",
            b"object Form1: TForm1\r\n  Caption = 'Gr\xFC\xDFe'\r\nend\r\n",
        );
        let binary_form = write(
            "Old.DFM",
            b"\xFF\x0A\x00TFORM1\x00\x30\x10\x00\x00TPF0\x06TForm1",
        );
        let other = write("notes.rs", b"// caf\xE9\n");

        let text = read_content(&ansi).await.expect("cp1252 .DPR must read");
        assert!(text.contains("caf\u{E9} \u{20AC}"), "{text}");
        let (chunks, _) = crate::core::chunker::chunk_ast("PROJECT.DPR", &text);
        assert!(chunks.iter().any(|c| c.content.contains("program Project")));

        let text = read_content(&utf8).await.expect("utf-8 .pas must read");
        assert!(text.contains("caf\u{E9}"), "{text}");

        let text = read_content(&text_form).await.expect("text .dfm must read");
        assert!(text.contains("Gr\u{FC}\u{DF}e"), "{text}");
        let (chunks, _) = crate::core::chunker::chunk_ast("Main.dfm", &text);
        assert!(chunks.iter().any(|c| c.content.contains("TForm1")));

        let text = read_content(&binary_form)
            .await
            .expect("binary .dfm is not an error");
        assert_eq!(text, "");
        let (chunks, _) = crate::core::chunker::chunk_ast("Old.DFM", &text);
        assert!(chunks.is_empty(), "binary form must add no chunks");

        assert!(
            read_content(&other).await.is_err(),
            "non-Pascal reads are unchanged"
        );
    }

    #[tokio::test]
    async fn test_run_extract_with_timeout_times_out() {
        let result = run_extract_in_slots(
            &crate::core::bounded_io::read_slots(),
            || {
                std::thread::sleep(std::time::Duration::from_secs(5));
                Ok(Extracted {
                    text: "too late".to_string(),
                    warning: None,
                })
            },
            std::time::Duration::from_millis(20),
        )
        .await;
        let err = result
            .expect_err("a stalled extraction must time out")
            .to_string();
        assert!(err.contains("timed out"), "{err}");
    }

    /// #14513: a file whose extraction panics is one that can never be read,
    /// which owes no rescan, and the panic gives the read slot back.
    #[tokio::test]
    async fn an_extraction_that_panics_is_permanent_and_frees_its_slot() {
        let slots = std::sync::Arc::new(tokio::sync::Semaphore::new(1));
        let panics = || -> Result<Extracted, ExtractError> { panic!("bad font table") };
        let limit = std::time::Duration::from_secs(5);
        let result = run_extract_in_slots(&slots, panics, limit).await;
        assert!(matches!(result, Err(ReadFailure::Permanent(_))));
        assert_eq!(slots.available_permits(), 1);
    }

    #[tokio::test]
    async fn test_run_extract_with_timeout_passes_through_success() {
        let result = run_extract_in_slots(
            &crate::core::bounded_io::read_slots(),
            || {
                Ok(Extracted {
                    text: "ok".to_string(),
                    warning: None,
                })
            },
            std::time::Duration::from_secs(5),
        )
        .await;
        assert_eq!(result.expect("fast extraction must succeed").text, "ok");
    }

    /// #13137: a stalled extraction keeps its read slot after its caller gave
    /// up, so the next extraction times out without starting; and a cloud-only
    /// PDF is refused from its metadata, never opened (a FIFO would hang).
    #[cfg(unix)]
    #[tokio::test]
    async fn stalled_extraction_holds_its_slot_and_a_cloud_only_pdf_is_not_opened() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        let short = std::time::Duration::from_millis(100);
        let slots = Arc::new(tokio::sync::Semaphore::new(1));
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let stalled = run_extract_in_slots(
            &slots,
            move || {
                let _ = release_rx.recv();
                Err(ExtractError::Pdf("released".into()))
            },
            short,
        )
        .await;
        assert!(stalled
            .expect_err("timed out")
            .to_string()
            .contains("timed out"));
        let started = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&started);
        let second = run_extract_in_slots(
            &slots,
            move || {
                flag.store(true, Ordering::SeqCst);
                Err(ExtractError::Pdf("ran".into()))
            },
            short,
        )
        .await;
        assert!(second
            .expect_err("no slot")
            .to_string()
            .contains("timed out"));
        assert!(
            !started.load(Ordering::SeqCst),
            "started while the slot was held"
        );
        let _ = release_tx.send(());

        use std::os::unix::ffi::OsStrExt;
        let tmp = tempfile::tempdir().expect("tempdir");
        let pdf = tmp.path().join("cloud.pdf");
        let c_path = std::ffi::CString::new(pdf.as_os_str().as_bytes()).expect("no NUL");
        // SAFETY: NUL-terminated path in a private temp dir; creates the node.
        let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
        assert_eq!(rc, 0, "mkfifo: {}", std::io::Error::last_os_error());
        let _mark = crate::core::cloud_file::mark_dataless_for_test(&pdf);
        let probe = pdf.clone();
        let refused = run_extract_in_slots(
            &slots,
            move || extract_text_with_cap(&probe, MAX_OFFICE_FILE_BYTES),
            std::time::Duration::from_secs(2),
        )
        .await;
        // Release a reader blocked opening the FIFO, if the guard was missing.
        {
            use std::os::unix::fs::OpenOptionsExt;
            let _ = std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&pdf);
        }
        let err = refused.expect_err("refused").to_string();
        assert!(err.contains("cloud-only"), "{err}");
    }
}
