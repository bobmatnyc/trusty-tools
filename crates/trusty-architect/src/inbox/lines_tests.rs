//! The streamed lines are the lines of the whole text (ar-Tpx).
//!
//! Why: every MCP reader moved from [`text_lines`] to [`scan_reader`]; a row
//! split differently would change what a tool answers.
//! What: tricky inputs read through every buffer size from 1 to 9 bytes, and
//! through a file, against [`text_lines`] of the same bytes.
//! Test: `streamed_lines_split_as_text_lines_does`,
//! `a_break_stops_the_scan_with_its_value`.

use std::io::{BufReader, Cursor};
use std::ops::ControlFlow;

use super::cursor::text_lines;
use super::lines::{scan_reader, scan_text_lines};

const CASES: &[&[u8]] = &[
    b"",
    b"\n",
    b"a",
    b"a\n",
    b"a\nb",
    b"a\r\nb\r\n",
    b"a\rb\r",
    b"\r\r\n\n\r",
    b"\n\r",
    b"{\"id\": \"0123456789ab\"}\n\n  \n{\"id\": 1}",
    "caf\u{e9} \u{1f600}\r\n\u{2028}x\n".as_bytes(),
    b"bad \xff\xfe utf-8\n\xe2\x82\ncut \xe2\x82",
    b"\xe2\x82\r\n\xe2\x82\xac\r",
];

fn streamed(bytes: &[u8], cap: usize) -> Vec<String> {
    let mut got = Vec::new();
    let mut r = BufReader::with_capacity(cap, Cursor::new(bytes.to_vec()));
    let end = scan_reader(&mut r, |l| {
        got.push(l.to_owned());
        ControlFlow::<()>::Continue(())
    });
    assert!(matches!(end, Ok(None)), "{end:?}");
    got
}

/// Why: a split that differs from [`text_lines`] changes a tool's answer.
/// Test: itself.
#[test]
fn streamed_lines_split_as_text_lines_does() {
    let dir = tempfile::tempdir().unwrap();
    for (i, case) in CASES.iter().enumerate() {
        let want = text_lines(case);
        for cap in 1..=9 {
            assert_eq!(streamed(case, cap), want, "case {i}, buffer {cap}");
        }
        let path = dir.path().join(format!("case-{i}.jsonl"));
        std::fs::write(&path, case).unwrap();
        let mut got = Vec::new();
        let end = scan_text_lines(&path, |l| {
            got.push(l.to_owned());
            ControlFlow::<()>::Continue(())
        });
        assert!(matches!(end, Ok(None)), "case {i}: {end:?}");
        assert_eq!(got, want, "case {i}, file");
    }
    let missing = scan_text_lines(
        &dir.path().join("none"),
        |_| ControlFlow::<()>::Continue(()),
    );
    assert_eq!(
        missing.map_err(|e| e.kind()),
        Err(std::io::ErrorKind::NotFound)
    );
}

/// Why: a reader that has its answer must not read the rest of the record.
/// Test: itself.
#[test]
fn a_break_stops_the_scan_with_its_value() {
    let mut seen = 0;
    let mut r = BufReader::with_capacity(2, Cursor::new(b"a\nb\nc\n".to_vec()));
    let end = scan_reader(&mut r, |l| {
        seen += 1;
        if l == "b" {
            ControlFlow::Break(7)
        } else {
            ControlFlow::Continue(())
        }
    });
    assert_eq!((end.ok(), seen), (Some(Some(7)), 2));
}
