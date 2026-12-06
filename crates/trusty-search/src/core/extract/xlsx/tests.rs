//! Unit tests for spreadsheet extraction and its #4894 package-size guard.
//!
//! Why a sibling file rather than an inline `#[cfg(test)] mod tests`:
//! `scripts/check_line_cap.sh` counts an inline test module against the file's
//! 500-SLOC PRODUCTION cap, and these tests carry three sizeable fixture
//! builders. A basename of exactly `tests.rs` is classified as a test file
//! (3000-SLOC cap), so the split costs no production churn — a child module
//! still sees the parent's private items, so nothing needed widening.
//!
//! What: sheet-section rendering, the calamine 0.36+ cell-text behaviours this
//! crate deliberately locks in, the guard's refusals (declared size, forged
//! size, entry count, over-cap document) and the things it must NOT refuse (a
//! non-zip container, a package at the entry cap, a document exactly at the
//! size cap).

use super::super::ooxml::forge_uncompressed_size;
use super::super::MAX_OFFICE_FILE_BYTES;
use super::*;
use calamine::{Data, Sheets};
use std::io::Write;

/// Build a minimal valid `.xlsx` with the given sheets, each a list of
/// rows of string cells.
///
/// Why: hand-writing the SpreadsheetML XML parts (workbook.xml,
/// worksheets/sheetN.xml, relationships, content types) directly keeps
/// the fixture dependency-free rather than pulling in a spreadsheet
/// *writer* crate just for tests.
fn build_minimal_xlsx(sheets: &[(&str, Vec<Vec<&str>>)]) -> Vec<u8> {
    let content_types = {
        let overrides: String = sheets
            .iter()
            .enumerate()
            .map(|(i, _)| {
                format!(
                    r#"<Override PartName="/xl/worksheets/sheet{}.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>"#,
                    i + 1
                )
            })
            .collect();
        format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>{overrides}</Types>"#
        )
    };
    let root_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#;
    let workbook_xml = {
        let sheet_entries: String = sheets
            .iter()
            .enumerate()
            .map(|(i, (name, _))| {
                format!(
                    r#"<sheet name="{name}" sheetId="{}" r:id="rId{}"/>"#,
                    i + 1,
                    i + 1
                )
            })
            .collect();
        format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets>{sheet_entries}</sheets></workbook>"#
        )
    };
    let workbook_rels = {
        let rel_entries: String = sheets
            .iter()
            .enumerate()
            .map(|(i, _)| {
                format!(
                    r#"<Relationship Id="rId{}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet{}.xml"/>"#,
                    i + 1,
                    i + 1
                )
            })
            .collect();
        format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">{rel_entries}</Relationships>"#
        )
    };

    let mut buf = Vec::new();
    {
        let cursor = std::io::Cursor::new(&mut buf);
        let mut zip = zip::ZipWriter::new(cursor);
        let opts = zip::write::SimpleFileOptions::default();

        zip.start_file("[Content_Types].xml", opts).unwrap();
        zip.write_all(content_types.as_bytes()).unwrap();
        zip.start_file("_rels/.rels", opts).unwrap();
        zip.write_all(root_rels.as_bytes()).unwrap();
        zip.start_file("xl/workbook.xml", opts).unwrap();
        zip.write_all(workbook_xml.as_bytes()).unwrap();
        zip.start_file("xl/_rels/workbook.xml.rels", opts).unwrap();
        zip.write_all(workbook_rels.as_bytes()).unwrap();

        for (i, (_, rows)) in sheets.iter().enumerate() {
            let sheet_data: String = rows
                .iter()
                .enumerate()
                .map(|(r, row)| {
                    let cells: String = row
                        .iter()
                        .enumerate()
                        .map(|(c, val)| {
                            let cell_ref = format!("{}{}", column_letter(c), r + 1);
                            format!(r#"<c r="{cell_ref}" t="inlineStr"><is><t>{val}</t></is></c>"#)
                        })
                        .collect();
                    format!(r#"<row r="{}">{cells}</row>"#, r + 1)
                })
                .collect();
            let sheet_xml = format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>{sheet_data}</sheetData></worksheet>"#
            );
            zip.start_file(format!("xl/worksheets/sheet{}.xml", i + 1), opts)
                .unwrap();
            zip.write_all(sheet_xml.as_bytes()).unwrap();
        }

        zip.finish().unwrap();
    }
    buf
}

/// 0-indexed column number to spreadsheet column letter (A, B, ..., Z, AA, ...).
fn column_letter(mut col: usize) -> String {
    let mut s = String::new();
    loop {
        let rem = col % 26;
        s.insert(0, (b'A' + rem as u8) as char);
        if col < 26 {
            break;
        }
        col = col / 26 - 1;
    }
    s
}

#[test]
fn test_extracts_single_sheet() {
    let xlsx =
        build_minimal_xlsx(&[("Sheet1", vec![vec!["Name", "Amount"], vec!["Widget", "42"]])]);
    let tmp = tempfile::tempdir().expect("tempdir");
    let path = tmp.path().join("book.xlsx");
    std::fs::write(&path, xlsx).unwrap();

    let extracted = extract(&path, MAX_OFFICE_FILE_BYTES).expect("extraction must succeed");
    assert!(extracted.text.contains("== Sheet1 =="));
    assert!(extracted.text.contains("Name\tAmount"));
    assert!(extracted.text.contains("Widget\t42"));
    assert!(extracted.warning.is_none());
}

#[test]
fn test_extracts_multiple_sheets_as_sections() {
    let xlsx = build_minimal_xlsx(&[
        ("Revenue", vec![vec!["Q1", "100"]]),
        ("Costs", vec![vec!["Q1", "40"]]),
    ]);
    let tmp = tempfile::tempdir().expect("tempdir");
    let path = tmp.path().join("book.xlsx");
    std::fs::write(&path, xlsx).unwrap();

    let extracted = extract(&path, MAX_OFFICE_FILE_BYTES).expect("extraction must succeed");
    assert!(extracted.text.contains("== Revenue =="));
    assert!(extracted.text.contains("== Costs =="));
    // Revenue section appears before the Costs section.
    let rev_pos = extracted.text.find("== Revenue ==").unwrap();
    let costs_pos = extracted.text.find("== Costs ==").unwrap();
    assert!(rev_pos < costs_pos);
}

/// Regression test for RUSTSEC-2026-0194/0195 (issue #3367): calamine
/// parses sheet XML with quick-xml internally. A cell element carrying a
/// pathologically large number of attributes used to be quadratic-time
/// (0194) / unbounded-allocation (0195) in the vulnerable quick-xml
/// versions. Bounded join turns a reintroduced hang into a deterministic
/// test failure instead of a stuck CI job; the result is not asserted
/// Ok/Err since either is an acceptable "handled cleanly" outcome.
#[test]
fn test_pathological_cell_attribute_count_does_not_hang() {
    let n = 20_000;
    let attrs: String = (0..n).map(|i| format!(r#" a{i}="v""#)).collect();
    let sheet_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"{attrs}><is><t>x</t></is></c></row></sheetData></worksheet>"#
    );

    let mut buf = Vec::new();
    {
        let cursor = std::io::Cursor::new(&mut buf);
        let mut zip = zip::ZipWriter::new(cursor);
        let opts = zip::write::SimpleFileOptions::default();
        let content_types = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>"#;
        let root_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#;
        let workbook_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets></workbook>"#;
        let workbook_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#;

        zip.start_file("[Content_Types].xml", opts).unwrap();
        zip.write_all(content_types.as_bytes()).unwrap();
        zip.start_file("_rels/.rels", opts).unwrap();
        zip.write_all(root_rels.as_bytes()).unwrap();
        zip.start_file("xl/workbook.xml", opts).unwrap();
        zip.write_all(workbook_xml.as_bytes()).unwrap();
        zip.start_file("xl/_rels/workbook.xml.rels", opts).unwrap();
        zip.write_all(workbook_rels.as_bytes()).unwrap();
        zip.start_file("xl/worksheets/sheet1.xml", opts).unwrap();
        zip.write_all(sheet_xml.as_bytes()).unwrap();
        zip.finish().unwrap();
    }

    let tmp = tempfile::tempdir().expect("tempdir");
    let path = tmp.path().join("pathological.xlsx");
    std::fs::write(&path, buf).unwrap();

    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let result = extract(&path, MAX_OFFICE_FILE_BYTES);
        let _ = tx.send(result.is_ok());
    });
    let completed = rx.recv_timeout(std::time::Duration::from_secs(10));
    assert!(
        completed.is_ok(),
        "a cell with many attributes must parse (Ok or Err) in bounded time, not hang"
    );
}

/// Regression test for the calamine 0.26 → 0.36 bump (issue #3367):
/// upstream calamine `Changelog.md` documents two behavioral side
/// effects bundled with the CVE fix, both intentional and not something
/// this crate should "fix" back to the old behavior:
/// - 0.36.0 trims leading/trailing ASCII whitespace on shared/inline
///   string cell text unless the cell carries `xml:space="preserve"`;
/// - the 0.31.0 quick-xml upgrade normalizes `\r\n` line endings to `\n`
///   within string content.
///
/// This locks in the POST-bump behavior so a future dependency bump that
/// silently reverts either change is caught here rather than surfacing
/// as a confusing re-indexing diff downstream. See the CHANGELOG.md
/// entry for this PR for the user-facing note.
#[test]
fn test_cell_whitespace_trimmed_and_eol_normalized() {
    let xlsx = build_minimal_xlsx(&[("Sheet1", vec![vec!["  padded  ", "line1\r\nline2"]])]);
    let tmp = tempfile::tempdir().expect("tempdir");
    let path = tmp.path().join("book.xlsx");
    std::fs::write(&path, xlsx).unwrap();

    let extracted = extract(&path, MAX_OFFICE_FILE_BYTES).expect("extraction must succeed");
    // Leading/trailing whitespace is trimmed from the cell text.
    assert!(
        extracted.text.contains("padded\tline1\nline2"),
        "expected trimmed + \\n-normalized cell text, got: {:?}",
        extracted.text
    );
    assert!(
        !extracted.text.contains("  padded  "),
        "whitespace should have been trimmed, got: {:?}",
        extracted.text
    );
    assert!(
        !extracted.text.contains("line1\r\nline2"),
        "\\r\\n should have been normalized to \\n, got: {:?}",
        extracted.text
    );
}

/// Uncompressed payload the zip-bomb fixture expands to: 512 MiB.
///
/// Matches the `spike/anydoc-extraction-evaluation` harness fixture that
/// produced the 529.8 MiB peak-RSS measurement, so the before/after numbers
/// on this file are directly comparable. A run of a repeating byte
/// deflates ~1000:1, keeping the container around 500 KiB — well under
/// `MAX_OFFICE_FILE_BYTES`, which is the whole point: the container cap
/// never sees this file as large.
const BOMB_PAYLOAD_BYTES: usize = 512 * 1024 * 1024;

/// Peak-RSS ceiling asserted for a zip-bomb extraction, in bytes.
///
/// The pre-fix behavior peaked at 529.8 MiB; the bounded path peaks in the
/// tens of MiB. 256 MiB sits an order of magnitude below the former and
/// an order of magnitude above the latter, so the assertion separates the
/// two regimes without being sensitive to allocator or platform noise.
const BOMB_PEAK_RSS_CEILING: u64 = 256 * 1024 * 1024;

/// Env var carrying the fixture path to the child-process worker below.
const BOMB_FIXTURE_ENV: &str = "TRUSTY_XLSX_ZIP_BOMB_FIXTURE";

/// Build an `.xlsx` package whose `xl/worksheets/sheet1.xml` decompresses
/// to `payload_bytes`, wrapped in enough real OOXML parts that calamine
/// commits to reading the sheet rather than bailing on the package.
///
/// Ported from `examples/anydoc_spike/fixtures/hostile.rs` on branch
/// `spike/anydoc-extraction-evaluation` (`547fdeaa`).
fn build_xlsx_zip_bomb(payload_bytes: usize) -> Vec<u8> {
    let siblings: [(&str, &str); 4] = [
        (
            "[Content_Types].xml",
            r#"<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>"#,
        ),
        (
            "_rels/.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
        ),
        (
            "xl/workbook.xml",
            r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="S1" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
        ),
    ];

    let mut buf = Vec::new();
    {
        let cursor = std::io::Cursor::new(&mut buf);
        let mut zipw = zip::ZipWriter::new(cursor);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, body) in siblings {
            zipw.start_file(name, opts).unwrap();
            zipw.write_all(body.as_bytes()).unwrap();
        }
        zipw.start_file("xl/worksheets/sheet1.xml", opts).unwrap();
        zipw.write_all(br#"<?xml version="1.0"?><root><t>"#)
            .unwrap();
        // Written in chunks so the generator itself never holds the payload.
        let chunk = vec![b' '; 1024 * 1024];
        let mut written = 0usize;
        while written < payload_bytes {
            let n = chunk.len().min(payload_bytes - written);
            zipw.write_all(&chunk[..n]).unwrap();
            written += n;
        }
        zipw.write_all(b"</t></root>").unwrap();
        zipw.finish().unwrap();
    }
    buf
}

/// Peak resident set size of THIS process, in bytes.
///
/// #4894: on Linux this must not come from `getrusage(RUSAGE_SELF)`. `exec_mmap()`
/// seeds the exec'ing task's `signal->maxrss` from the mm it is replacing —
/// `setmax_mm_hiwater_rss(&tsk->signal->maxrss, old_mm)` in `fs/exec.c` — and
/// `std::process::Command` reaches exec through glibc's `posix_spawn`, which
/// clones with `CLONE_VM`. The mm being replaced is therefore the PARENT's, so a
/// freshly spawned worker inherits the parent's high-water mark and reports at
/// least that. Under `cargo test --workspace` the parent is the whole
/// `trusty_search` test binary, which is how
/// `test_zip_bomb_extraction_stays_within_memory_bound` read 303.2 MiB for an
/// extraction that allocates ~12 MiB: the number was the test suite's memory,
/// not the extraction's, and it moved with unrelated scheduling.
///
/// `/proc/self/status`'s `VmHWM` is the current mm's high-water mark alone and
/// starts clean at exec, so it measures this process and nothing else. macOS and
/// BSD carry no such inheritance, so `getrusage` stays the source there.
/// Test: `test_child_peak_rss_excludes_the_parents_high_water_mark`.
fn peak_rss_bytes() -> u64 {
    #[cfg(target_os = "linux")]
    {
        if let Some(hwm) = vm_hwm_bytes() {
            return hwm;
        }
    }
    getrusage_max_rss_bytes()
}

/// `VmHWM` from `/proc/self/status`, in bytes — the current mm's high-water
/// mark, uncontaminated by whatever process exec'd into this one.
#[cfg(target_os = "linux")]
fn vm_hwm_bytes() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let kb: u64 = status
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    Some(kb * 1024)
}

/// `ru_maxrss` from `getrusage(RUSAGE_SELF)`, normalised to bytes.
///
/// Kept as the macOS/BSD source and reported alongside [`peak_rss_bytes`] by the
/// child worker, so a CI log shows both numbers and the inheritance above stays
/// visible rather than having to be re-derived.
fn getrusage_max_rss_bytes() -> u64 {
    // SAFETY: `usage` is a locally-owned, fully-zeroed `rusage`; getrusage
    // only writes into it and cannot retain the pointer.
    let usage = unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        assert_eq!(
            libc::getrusage(libc::RUSAGE_SELF, &mut usage),
            0,
            "getrusage(RUSAGE_SELF) failed"
        );
        usage
    };
    // macOS/BSD report ru_maxrss in bytes; Linux reports kilobytes.
    let raw = usage.ru_maxrss as u64;
    if cfg!(target_os = "macos") {
        raw
    } else {
        raw * 1024
    }
}

/// Child half of `test_zip_bomb_extraction_stays_within_memory_bound`.
///
/// Peak RSS is a process-lifetime high-water mark, so it can only be read
/// meaningfully from a process that did nothing else — under `cargo test`
/// the parent's mark is already polluted by every sibling test. This runs
/// as an ordinary (no-op) test in the normal suite and does the real work
/// only when the parent re-invokes the test binary with the fixture path.
///
/// An EMPTY fixture value means "report memory, extract nothing" — that is
/// the baseline `test_child_peak_rss_excludes_the_parents_high_water_mark`
/// measures.
#[test]
fn zip_bomb_extraction_child_worker() {
    let Ok(fixture) = std::env::var(BOMB_FIXTURE_ENV) else {
        return;
    };
    if !fixture.is_empty() {
        let result = extract(Path::new(&fixture), MAX_OFFICE_FILE_BYTES);
        println!("CHILD_RESULT_IS_ERR={}", result.is_err());
    }
    println!("CHILD_PEAK_RSS_BYTES={}", peak_rss_bytes());
    println!("CHILD_GETRUSAGE_MAXRSS_BYTES={}", getrusage_max_rss_bytes());
}

/// Re-invoke this test binary to run `zip_bomb_extraction_child_worker` in a
/// clean process, and return its stdout.
fn run_child_worker(fixture: &std::ffi::OsStr) -> String {
    let module = module_path!();
    let test_name = module
        .split_once("::")
        .map(|(_crate_name, rest)| rest)
        .unwrap_or(module);
    let output =
        std::process::Command::new(std::env::current_exe().expect("current test binary path"))
            .args([
                &format!("{test_name}::zip_bomb_extraction_child_worker"),
                "--exact",
                "--nocapture",
            ])
            .env(BOMB_FIXTURE_ENV, fixture)
            .output()
            .expect("spawn child worker");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.status.success(),
        "child worker failed: {stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    stdout
}

/// Pull `CHILD_PEAK_RSS_BYTES` out of a worker's stdout.
fn child_peak_rss_bytes(stdout: &str) -> u64 {
    stdout
        .lines()
        .find_map(|l| l.strip_prefix("CHILD_PEAK_RSS_BYTES="))
        .unwrap_or_else(|| panic!("child did not report peak RSS; stdout: {stdout}"))
        .trim()
        .parse()
        .expect("peak RSS is a number")
}

/// The worker must report ITS OWN peak, not the peak of the process that
/// spawned it.
///
/// Why it earns its place: `getrusage(RUSAGE_SELF).ru_maxrss` in a
/// `posix_spawn`ed child inherits the parent's high-water mark on Linux (see
/// [`peak_rss_bytes`]), so a memory ceiling read that way measures the test
/// suite instead of the extraction. It read 303.2 MiB on CI for an extraction
/// that allocates ~12 MiB, and it had passed on the same code an hour earlier —
/// a security bound whose value moves with unrelated test scheduling proves
/// nothing in either direction. This raises the PARENT's mark past the ceiling
/// on purpose and asserts the child stays under it; the whole zip-bomb
/// assertion is only meaningful while this holds.
#[test]
fn test_child_peak_rss_excludes_the_parents_high_water_mark() {
    // Touched page by page: a freshly allocated mapping is backed by the shared
    // zero page until written, so an untouched `vec![0u8; n]` never becomes
    // resident and would not raise the parent's mark at all.
    let mut ballast = vec![0u8; BOMB_PEAK_RSS_CEILING as usize + 64 * 1024 * 1024];
    for page in ballast.chunks_mut(4096) {
        page[0] = 1;
    }
    assert!(
        peak_rss_bytes() > BOMB_PEAK_RSS_CEILING,
        "the parent must exceed the ceiling for this test to mean anything, \
         got {} bytes",
        peak_rss_bytes()
    );

    let stdout = run_child_worker(std::ffi::OsStr::new(""));
    drop(ballast);

    let peak = child_peak_rss_bytes(&stdout);
    assert!(
        peak < BOMB_PEAK_RSS_CEILING,
        "a worker that allocated nothing reported {peak} bytes peak RSS, over the \
         {BOMB_PEAK_RSS_CEILING} byte ceiling — it is reporting the parent's \
         memory, so the zip-bomb bound is not being measured; stdout: {stdout}"
    );
}

/// A zip bomb must be stopped by a SIZE bound, and the proof is memory —
/// not merely that extraction returns an error.
///
/// Why this is not covered by the existing mitigations: the walker's
/// `MAX_OFFICE_FILE_BYTES` (10 MiB) bounds the CONTAINER, and this
/// fixture's container is ~0.5 MiB; `EXTRACT_TIMEOUT` (30 s) bounds TIME,
/// and the pre-fix path completed in 143 ms. It completed *successfully*,
/// having allocated 529.8 MiB on the way — so an assertion on the return
/// value alone would have passed against the vulnerable code.
#[test]
fn test_zip_bomb_extraction_stays_within_memory_bound() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let path = tmp.path().join("zipbomb.xlsx");
    let bomb = build_xlsx_zip_bomb(BOMB_PAYLOAD_BYTES);
    assert!(
        (bomb.len() as u64) < super::super::MAX_OFFICE_FILE_BYTES,
        "fixture must slip past the container cap to exercise the gap, got {} bytes",
        bomb.len()
    );
    std::fs::write(&path, &bomb).unwrap();
    drop(bomb);

    // Re-invoke this test binary to run the extraction in a clean process
    // whose peak-RSS mark reflects the extraction and nothing else.
    let stdout = run_child_worker(path.as_os_str());

    let peak: u64 = child_peak_rss_bytes(&stdout);
    println!(
        "zip-bomb extraction peak RSS: {peak} bytes ({:.1} MiB)",
        peak as f64 / (1024.0 * 1024.0)
    );
    assert!(
        peak < BOMB_PEAK_RSS_CEILING,
        "extracting a {BOMB_PAYLOAD_BYTES}-byte zip bomb peaked at {peak} bytes RSS, \
         over the {BOMB_PEAK_RSS_CEILING} byte ceiling — decompression is unbounded"
    );
    assert!(
        stdout.contains("CHILD_RESULT_IS_ERR=true"),
        "the bomb must be refused, not silently truncated; stdout: {stdout}"
    );
}

/// The refusal must name the cap, so an operator seeing a skipped file in
/// the logs can tell a size refusal from a parse failure.
#[test]
fn test_zip_bomb_rejected_with_cap_in_message() {
    // 1 MiB payload against a 64 KiB cap: same shape as the 512 MiB
    // fixture, small enough to keep this test fast.
    let bomb = build_xlsx_zip_bomb(1024 * 1024);

    let err = preflight_package_bounds(Cursor::new(&bomb[..]), 64 * 1024)
        .expect_err("a package over the cap must be refused");
    assert!(
        err.to_string().contains("over the 65536 byte cap"),
        "expected the cap in the message, got: {err}"
    );
}

/// Pass 2 must reject a REAL zip whose size fields lie, not just a
/// `Cursor` whose length exceeds a budget.
///
/// Why this test and not just `test_drain_entry_bounded_*`: those exercise
/// `Read::take` arithmetic over a `Cursor`. Over a real archive the zip
/// reader sits between the bytes and the drain, so what the drain sees
/// depends on how that reader treats a forged uncompressed size. zip 2
/// bounded the reader by COMPRESSED length and the drain's own `take`
/// caught the overrun. zip 9 (#10019) also bounds it by the DECLARED size,
/// and fails the read one byte past it
/// (`zip-9.0.4/src/crc32.rs`, `Crc32Reader::count`), so the refusal now
/// comes from zip's error, before the drain's `take` is reached. Either
/// way pass 2 refuses. Were a future `zip` to stop at the declared size
/// WITHOUT an error and without the CRC check, the drain would return
/// exactly `declared`, the guard would pass, the whole defence would become
/// a no-op — and every other test here would stay green. This one goes red.
///
/// It also fails if pass 2 is removed outright: pass 1 is deliberately
/// blinded first, and asserted blind.
#[test]
fn test_forged_central_directory_size_still_rejected() {
    const CAP: u64 = 64 * 1024;
    let mut bomb = build_xlsx_zip_bomb(1024 * 1024);
    let patched = forge_uncompressed_size(&mut bomb, "xl/worksheets/sheet1.xml", 1024);
    assert!(
        patched >= 2,
        "expected both the central-directory and local-header size fields to be forged, \
         patched {patched}"
    );

    // Pass 1 must now be blind — otherwise this would not isolate pass 2.
    let declared_total: u64 = {
        let mut archive = zip::ZipArchive::new(Cursor::new(&bomb[..])).unwrap();
        (0..archive.len())
            .map(|i| archive.by_index_raw(i).unwrap().size())
            .sum()
    };
    assert!(
        declared_total <= CAP,
        "the forged package must slip past the declared-size pass to exercise the drain, \
         declares {declared_total} against a {CAP} byte cap"
    );

    let err = preflight_package_bounds(Cursor::new(&bomb[..]), CAP)
        .expect_err("a package whose size fields lie must still be refused");
    // #10019: under zip 9 the read error is zip's own declared-size refusal
    // rather than the drain's "decompressed past"; both come from pass 2's
    // read of the forged entry, which is what this asserts.
    let msg = err.to_string();
    assert!(
        msg.contains("xl/worksheets/sheet1.xml") && !msg.contains("declares at least"),
        "expected pass 2's read of the forged entry to refuse it, got: {err}"
    );
}

/// A package of many empty entries declares zero uncompressed bytes and
/// decompresses to zero, so both byte passes wave it through — but
/// `ZipArchive::new` has already built a metadata record per entry, and
/// calamine then builds a second archive over the same bytes. Only an
/// entry-count cap bounds that.
#[test]
fn test_entry_count_cap_rejects_many_empty_entries() {
    let mut buf = Vec::new();
    {
        let mut zipw = zip::ZipWriter::new(Cursor::new(&mut buf));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for i in 0..(MAX_WORKBOOK_ENTRIES + 1) {
            zipw.start_file(format!("xl/media/e{i}"), opts).unwrap();
        }
        zipw.finish().unwrap();
    }

    // The byte caps genuinely do not see this: nothing is declared and
    // nothing decompresses.
    let declared_total: u64 = {
        let mut archive = zip::ZipArchive::new(Cursor::new(&buf[..])).unwrap();
        (0..archive.len())
            .map(|i| archive.by_index_raw(i).unwrap().size())
            .sum()
    };
    assert_eq!(declared_total, 0, "fixture must declare no content at all");

    let err = preflight_package_bounds(Cursor::new(&buf[..]), MAX_WORKBOOK_UNCOMPRESSED_BYTES)
        .expect_err("a package over the entry cap must be refused");
    assert!(
        err.to_string()
            .contains(&format!("over the {MAX_WORKBOOK_ENTRIES} entry cap")),
        "expected the entry cap in the message, got: {err}"
    );
}

/// A package at the entry cap is still accepted — the cap must refuse the
/// pathological case without clipping a legitimately part-heavy workbook.
#[test]
fn test_entry_count_cap_accepts_package_at_the_limit() {
    let mut buf = Vec::new();
    {
        let mut zipw = zip::ZipWriter::new(Cursor::new(&mut buf));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for i in 0..MAX_WORKBOOK_ENTRIES {
            zipw.start_file(format!("xl/media/e{i}"), opts).unwrap();
        }
        zipw.finish().unwrap();
    }

    preflight_package_bounds(Cursor::new(&buf[..]), MAX_WORKBOOK_UNCOMPRESSED_BYTES)
        .expect("a package exactly at the entry cap must pass");
}

/// A document over `MAX_OFFICE_FILE_BYTES` is refused by name and size
/// rather than truncated into a confusing parse error. `extract` is a
/// module entry point reachable without going through `extract_text`'s
/// gate, so it re-checks on the bytes it actually read.
#[test]
fn test_oversized_package_reports_too_large() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let path = tmp.path().join("huge.xlsx");
    std::fs::write(&path, vec![0u8; (MAX_OFFICE_FILE_BYTES + 1) as usize]).unwrap();

    let err =
        extract(&path, MAX_OFFICE_FILE_BYTES).expect_err("an over-cap document must be refused");
    assert!(
        matches!(err, ExtractError::TooLarge { cap, .. } if cap == MAX_OFFICE_FILE_BYTES),
        "expected TooLarge naming the office-document cap, got: {err}"
    );
}

/// A document of EXACTLY `MAX_OFFICE_FILE_BYTES` is legal and must be read,
/// not refused.
///
/// Why it earns its place: both size checks in `read_package_bytes` compare
/// with `>`, and nothing else in this suite distinguishes `>` from `>=`.
/// Flipping either one would wrongly reject a legitimate workbook sitting
/// exactly on the cap while leaving every other test green.
#[test]
fn test_document_exactly_at_size_cap_is_accepted() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let path = tmp.path().join("exact.xlsx");
    std::fs::write(&path, vec![0u8; MAX_OFFICE_FILE_BYTES as usize]).unwrap();

    let bytes = read_package_bytes(&path, MAX_OFFICE_FILE_BYTES)
        .expect("a document exactly at the cap is within it");
    assert_eq!(bytes.len() as u64, MAX_OFFICE_FILE_BYTES);
}

/// The cap must hold against the bytes ACTUALLY READ, not against what
/// `metadata` claimed they would be.
///
/// Why a FIFO: `metadata().len()` reports 0 for one, so the pre-read check
/// waves it through, and the content then arrives from the writer — the
/// "grew after we stat'd it" shape, made deterministic rather than raced. That
/// is the only path that reaches the post-read check, so without this test
/// deleting that check outright leaves the whole suite green.
#[cfg(unix)]
#[test]
fn test_stream_longer_than_its_stat_is_still_refused() {
    use std::os::unix::ffi::OsStrExt;

    let tmp = tempfile::tempdir().expect("tempdir");
    let path = tmp.path().join("grows.xlsx");
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).expect("path has no NUL");
    // SAFETY: `c_path` is a NUL-terminated path inside a private temp dir;
    // mkfifo only reads it and creates the node.
    let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
    assert_eq!(rc, 0, "mkfifo failed: {}", std::io::Error::last_os_error());

    let writer_path = path.clone();
    let writer = std::thread::spawn(move || {
        // Blocks until the reader opens, then delivers one byte more than the
        // cap — a length `metadata` never reported.
        std::fs::write(
            &writer_path,
            vec![0u8; (MAX_OFFICE_FILE_BYTES + 1) as usize],
        )
    });

    let err = read_package_bytes(&path, MAX_OFFICE_FILE_BYTES)
        .expect_err("a stream past the cap must be refused");
    assert!(
        matches!(err, ExtractError::TooLarge { cap, .. } if cap == MAX_OFFICE_FILE_BYTES),
        "expected TooLarge from the post-read check, got: {err}"
    );
    writer
        .join()
        .expect("writer thread panicked")
        .expect("write to fifo");
}

/// A lying central directory (declares under the cap, actually
/// decompresses past it) must still be stopped by the `Read::take` bound.
#[test]
fn test_drain_entry_bounded_rejects_underdeclared_stream() {
    let data = vec![b'x'; 200];
    let err = drain_entry_bounded(std::io::Cursor::new(data), "xl/worksheets/sheet1.xml", 100)
        .expect_err("stream past the budget must error");
    assert!(err.to_string().contains("decompressed past"), "{err}");
}

#[test]
fn test_drain_entry_bounded_accepts_within_budget() {
    let data = b"hello world";
    let drained =
        drain_entry_bounded(std::io::Cursor::new(&data[..]), "xl/workbook.xml", 100).unwrap();
    assert_eq!(drained, data.len() as u64);
}

/// `.xls` is CFB, not a zip. The preflight must wave it through rather
/// than turning "not a zip" into a size error and masking calamine's own
/// diagnostics — the case `test_not_a_workbook_errors` depends on.
#[test]
fn test_non_zip_container_passes_preflight() {
    let cfb = b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1 not really a workbook";

    preflight_package_bounds(Cursor::new(&cfb[..]), MAX_WORKBOOK_UNCOMPRESSED_BYTES)
        .expect("a non-zip container has no decompression to bound");
}

/// A container that IS a zip but that this crate's zip cannot open must be
/// REFUSED, not waved through to calamine.
///
/// Why it earns its place: the guard reads with `zip` 9.x and calamine parses
/// the same bytes with its own `zip` copy (shared today, free to diverge on a
/// future calamine), so an open failure here says nothing
/// about whether calamine will open it. Passing that case through was a
/// fail-open — every byte cap in this module is skipped and the package reaches
/// calamine unbounded, which is the vector the module exists to close. No other
/// test distinguishes "not a zip" from "a zip we could not read": both took the
/// same `return Ok(())`.
#[test]
fn test_unparseable_zip_is_refused_rather_than_handed_to_calamine() {
    // A local-file-header signature with no central directory behind it: the
    // shape of a package crafted so one zip reader gives up and another does
    // not.
    let mut bytes = b"PK\x03\x04".to_vec();
    bytes.extend_from_slice(&[0u8; 64]);
    assert!(
        zip::ZipArchive::new(Cursor::new(&bytes[..])).is_err(),
        "fixture must be a zip this crate's reader refuses, to exercise the branch"
    );

    let err = preflight_package_bounds(Cursor::new(&bytes[..]), MAX_WORKBOOK_UNCOMPRESSED_BYTES)
        .expect_err("a zip the guard cannot read must not reach calamine unbounded");
    assert!(
        err.to_string().contains("refusing to parse it unbounded"),
        "expected the fail-closed refusal, got: {err}"
    );
}

/// The bound must not break real files. A workbook that decompresses to
/// ~25 MiB — past the whole 10 MiB container cap, and five times the
/// 5 MiB extracted-text cap — still extracts under the real production
/// constant, not a test-only relaxed one.
#[test]
fn test_large_legitimate_workbook_still_extracts() {
    let cells: Vec<Vec<String>> = (0..2000)
        .map(|r| (0..200).map(|c| format!("cell-{r}-{c}-value")).collect())
        .collect();
    let rows: Vec<Vec<&str>> = cells
        .iter()
        .map(|row| row.iter().map(|s| s.as_str()).collect())
        .collect();
    let xlsx = build_minimal_xlsx(&[("Sheet1", rows)]);

    let uncompressed: u64 = {
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(xlsx.clone())).unwrap();
        (0..archive.len())
            .map(|i| archive.by_index(i).unwrap().size())
            .sum()
    };
    assert!(
        uncompressed > 24 * 1024 * 1024,
        "fixture must be genuinely large to be worth asserting on, got {uncompressed} bytes"
    );

    let tmp = tempfile::tempdir().expect("tempdir");
    let path = tmp.path().join("big.xlsx");
    std::fs::write(&path, xlsx).unwrap();

    let extracted = extract(&path, MAX_OFFICE_FILE_BYTES)
        .expect("a large but well-formed workbook must extract");
    assert!(extracted.text.contains("cell-0-0-value"));
    assert!(extracted.text.contains("cell-1999-199-value"));
}

/// Non-workbook input must still fail, and fail as a FORMAT problem rather
/// than a size refusal — the preflight waves a non-zip container through
/// precisely so calamine keeps owning that diagnosis.
///
/// The message changed with the move to `open_workbook_auto_from_rs`
/// (#4894 review): the path-based call picked a reader from the `.xlsx`
/// extension and surfaced that reader's failure —
/// `Xlsx error: Zip error: invalid Zip archive: Could not find EOCD` —
/// while the byte-based call sniffs content across all four formats and
/// reports that none matched. The new text is the more accurate of the
/// two for input that is not a workbook in any format, so it is asserted
/// as-is rather than the assertion being relaxed to accommodate it.
#[test]
fn test_not_a_workbook_errors() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let path = tmp.path().join("not-a-workbook.xlsx");
    std::fs::write(&path, b"this is not a spreadsheet").unwrap();

    let err = extract(&path, MAX_OFFICE_FILE_BYTES).expect_err("non-workbook input must error");
    assert_eq!(
        err.to_string(),
        "spreadsheet extraction failed: Cannot detect file format"
    );
}

/// A real BIFF8 `.xls` reads cell values through the dispatcher (#12764).
///
/// Why: calamine 0.39 (RUSTSEC-2026-0628) rewrote its xls path, and no other
/// test parses a real `.xls`; the CFB cases above only reach the preflight.
/// What: `testdata/synthetic-minimal.xls` is a hand-built CFB v3 file with one
/// `Workbook` stream: sheet `Sheet1`, A1 = Label "synthetic-label", B1 =
/// Number 42.5, A2 = Label "second-row". Synthetic, no personal data.
#[test]
fn test_reads_cells_from_a_synthetic_xls_through_the_dispatcher() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/core/extract/testdata/synthetic-minimal.xls");

    let extracted = super::super::extract_text(&path).expect("xls extraction must succeed");
    assert!(
        extracted.text.contains("== Sheet1 =="),
        "{}",
        extracted.text
    );
    assert!(
        extracted.text.contains("synthetic-label\t42.5"),
        "{}",
        extracted.text
    );
    assert!(extracted.text.contains("second-row"), "{}", extracted.text);
    assert!(extracted.warning.is_none());
}

/// Sanity check on the `Sheets` re-export path used by
/// `open_workbook_auto_from_rs` stays importable — guards against an
/// upstream API rename silently breaking this module without a compile
/// error surfaced elsewhere.
#[test]
fn test_sheets_type_is_importable() {
    fn _assert_type<T>() {}
    _assert_type::<Sheets<Cursor<Arc<[u8]>>>>();
    let _ = Data::Empty;
}
