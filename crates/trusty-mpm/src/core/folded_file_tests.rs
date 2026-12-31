//! Tests for the incremental fold of an append-only file (#11038).

use super::*;
use std::io::Write;

/// Every line folded so far, in order.
#[derive(Debug, Default, Clone, PartialEq)]
struct Lines(Vec<String>);

impl LineFold for Lines {
    fn line(&mut self, line: &str) {
        self.0.push(line.trim_end().to_string());
    }
}

fn append(path: &Path, text: &str) {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .expect("open");
    file.write_all(text.as_bytes()).expect("append");
}

/// Refresh and return what was read, whether it rebuilt, and the lines.
fn read(folded: &mut FoldedFile<Lines>, path: &Path) -> (u64, bool, Vec<String>) {
    let refresh = folded.refresh(path).expect("refresh");
    (refresh.bytes_read, refresh.rebuilt, folded.view().0.clone())
}

/// AC2: the second read takes the new bytes and a bounded check, and an
/// unchanged file costs nothing.
#[test]
fn a_refresh_reads_only_what_was_appended() {
    let dir = tempfile::tempdir().expect("tmp");
    let path = dir.path().join("f");
    append(&path, &"old line of text\n".repeat(20_000));
    let mut folded = FoldedFile::default();
    assert_eq!(read(&mut folded, &path).0, 340_000);

    let (bytes, rebuilt, lines) = read(&mut folded, &path);
    assert_eq!((bytes, rebuilt, lines.len()), (0, false, 20_000));

    append(&path, "new\n");
    let (bytes, rebuilt, lines) = read(&mut folded, &path);
    assert!(!rebuilt);
    assert!(bytes <= 2 * CHECK_BYTES as u64 + 4, "read {bytes} bytes");
    assert_eq!(lines.len(), 20_001);
    assert_eq!(lines[20_000], "new");
}

/// A writer caught mid-line: the piece shows now and the whole line counts once.
#[test]
fn a_line_without_its_newline_counts_once() {
    let dir = tempfile::tempdir().expect("tmp");
    let path = dir.path().join("f");
    append(&path, "a\nb");
    let mut folded = FoldedFile::default();
    assert_eq!(read(&mut folded, &path).2, ["a", "b"]);
    assert_eq!(read(&mut folded, &path).2, ["a", "b"], "unchanged file");
    append(&path, "c\nd\n");
    assert_eq!(read(&mut folded, &path).2, ["a", "bc", "d"]);
}

/// A shrunk, replaced or rewritten file is folded again from its first byte.
#[test]
fn a_file_that_is_not_the_same_prefix_is_rebuilt() {
    let dir = tempfile::tempdir().expect("tmp");
    let path = dir.path().join("f");
    let mut folded = FoldedFile::default();
    // A coarse file clock must see two writes as two times.
    let settle = || std::thread::sleep(std::time::Duration::from_millis(25));

    append(&path, "a\nb\nc\n");
    read(&mut folded, &path);

    std::fs::write(&path, "a\nb\n").expect("shrink");
    let (_, rebuilt, lines) = read(&mut folded, &path);
    assert_eq!((rebuilt, lines), (true, vec!["a".into(), "b".into()]));

    settle();
    std::fs::write(&path, "x\ny\n").expect("same size");
    let (_, rebuilt, lines) = read(&mut folded, &path);
    assert_eq!((rebuilt, lines), (true, vec!["x".into(), "y".into()]));

    std::fs::write(&path, "p\nq\nr\n").expect("truncate, then longer");
    let (_, rebuilt, lines) = read(&mut folded, &path);
    assert!(rebuilt);
    assert_eq!(lines, ["p", "q", "r"]);

    let other = dir.path().join("other");
    append(&other, "1\n2\n3\n4\n");
    std::fs::rename(&other, &path).expect("replace");
    let (_, rebuilt, lines) = read(&mut folded, &path);
    assert!(rebuilt);
    assert_eq!(lines, ["1", "2", "3", "4"]);

    std::fs::remove_file(&path).expect("remove");
    let (_, rebuilt, lines) = read(&mut folded, &path);
    assert!(rebuilt);
    assert!(
        lines.is_empty(),
        "a missing file is an empty one: {lines:?}"
    );
}

/// An unreadable file is an error, and keeps no old figures.
#[test]
fn an_unreadable_file_is_an_error_and_forgets_the_old_lines() {
    let dir = tempfile::tempdir().expect("tmp");
    let path = dir.path().join("f");
    append(&path, "a\n");
    let mut folded = FoldedFile::default();
    read(&mut folded, &path);

    std::fs::remove_file(&path).expect("remove");
    std::fs::create_dir(&path).expect("a directory in its place");
    folded.refresh(&path).expect_err("a directory is no ledger");
    assert!(folded.view().0.is_empty());

    std::fs::remove_dir(&path).expect("remove dir");
    append(&path, "b\n");
    assert_eq!(read(&mut folded, &path).2, ["b"]);
}
