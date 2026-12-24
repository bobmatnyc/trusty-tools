//! A file the agent asked to read comes back byte for byte (#13817).
//!
//! Why: any tool name containing `read` or `cat` reached a filter that dropped
//! blank, `#` and `//` lines from more than 200 lines, without a notice.
//! What: drives the public async entry point with the no-rtk resolver. Public
//! names only, so this file also compiles against the code before the fix.
//! Test: this module is itself the test coverage.

use super::{CompressionPath, compress_tool_output_async_with_path_using, no_rtk};

/// Over 200 synthetic lines: headings, comments, blank lines, and the lines
/// the test, diff and log filters act on.
fn long_text() -> String {
    let mut text = String::from("# Notes\n\nSynthetic opening words\n");
    text.push_str("commit 0123456789abcdef\n+added line\ntest synthetic::case ... ok\n");
    for i in 0..300 {
        match i % 5 {
            0 => text.push('\n'),
            1 => text.push_str(&format!("## Heading {i}\n")),
            2 => text.push_str(&format!("// remark {i}\n")),
            _ => text.push_str(&format!("synthetic body line {i}\n")),
        }
    }
    text
}

/// The names in `tools` whose output did not come back unchanged.
async fn changed_names(tools: &[&'static str]) -> Vec<&'static str> {
    let input = long_text();
    let mut changed = Vec::new();
    for &tool in tools {
        let (text, path) = compress_tool_output_async_with_path_using(no_rtk, tool, &input).await;
        assert_eq!(path, CompressionPath::NativeFallback, "{tool}");
        if text != input {
            changed.push(tool);
        }
    }
    changed
}

#[tokio::test]
async fn a_plain_file_read_comes_back_byte_for_byte() {
    let changed = changed_names(&[
        "cat notes.txt",
        "cat -n notes.txt",
        "/bin/cat /tmp/gate.txt",
        "cat notes/test.log",
        "cat cargo-diff.txt",
        "head changes.diff",
        "tail build.log",
        "read_file",
        "Read",
    ])
    .await;
    assert!(changed.is_empty(), "lines lost: {changed:?}");
}

#[tokio::test]
async fn a_name_that_only_contains_cat_or_read_keeps_every_line() {
    let changed = changed_names(&["locate notes", "git cat-file", "truncate", "thread-dump"]).await;
    assert!(changed.is_empty(), "lines lost: {changed:?}");
}
