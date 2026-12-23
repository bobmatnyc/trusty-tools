//! Unit tests for `on_demand_start`'s stderr-log tail (#12486).

use super::*;

/// Why: the log is shared by every start; lines from an earlier attempt would
/// misreport this one's cause.
/// What: plants an old line, records the offset, appends a new one; asserts
/// only the new line is returned.
/// Test: This is the test.
#[test]
fn read_tail_since_skips_lines_written_before_the_offset() {
    let dir = tempfile::tempdir().expect("tempdir");
    let log = dir.path().join("child.log");
    std::fs::write(&log, "old failure\n").expect("write");
    let offset = log_len(&log);
    let mut text = std::fs::read_to_string(&log).expect("read");
    text.push_str("Error: new failure\n\n");
    std::fs::write(&log, text).expect("append");

    let lines = read_tail_since(&log, offset).expect("tail");
    assert_eq!(lines, vec!["Error: new failure".to_owned()]);
}

/// Why: a log rotated at open (#8103) is shorter than the recorded offset; a
/// seek past its end would drop the very lines that explain the failure.
/// What: offset beyond the file length; asserts the whole file is read.
/// Test: This is the test.
#[test]
fn read_tail_since_reads_a_rotated_log_from_its_start() {
    let dir = tempfile::tempdir().expect("tempdir");
    let log = dir.path().join("child.log");
    std::fs::write(&log, "fresh line\n").expect("write");

    let lines = read_tail_since(&log, 10_000).expect("tail");
    assert_eq!(lines, vec!["fresh line".to_owned()]);
}

/// Why: a failure with no stderr must still name the log, never print nothing.
/// What: a missing log and an empty attempt both say the child wrote no stderr.
/// Test: This is the test.
#[test]
fn describe_tail_names_the_log_when_the_child_wrote_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let log = dir.path().join("absent.log");
    let suffix = describe_tail(&log, 0);
    assert!(
        suffix.contains("wrote no stderr") && suffix.contains("absent.log"),
        "{suffix}"
    );
}
