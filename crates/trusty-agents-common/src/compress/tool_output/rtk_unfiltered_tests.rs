//! Output of a tool with no named rtk filter stays raw (#13811).
//!
//! Why: a bare `rtk pipe` guesses a filter from the content. Text with a time
//! in its first line came back as one fake match line, exit 0, and the agent
//! lost the file.
//! What: drives the public async entry point with a resolver that names a shim
//! acting like that rtk. A separate file, so it also compiles against the
//! code before the fix.
//! Test: this module is itself the test coverage.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use super::{CompressionPath, compress_tool_output, compress_tool_output_async_with_path_using};

thread_local! {
    /// The shim [`shim_rtk`] names. `RtkResolver` is a plain `fn`, so it cannot
    /// capture a path; `#[tokio::test]` runs the whole test on this thread.
    static SHIM: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

/// An `RtkResolver` naming this test's own shim.
fn shim_rtk(_name: &str) -> Option<PathBuf> {
    let shim = SHIM.with_borrow(|path| path.clone());
    assert!(shim.is_some(), "install_shim must run before the resolver");
    shim
}

/// Install a shim that records each run and, without `-f`, prints one fake
/// match line; returns the marker file a run creates.
fn install_shim(dir: &Path) -> PathBuf {
    let marker = dir.join("shim-ran.marker");
    let shim = dir.join("fake-rtk");
    let body = format!(
        "#!/bin/sh\ntouch '{}'\ncat >/dev/null\n\
         if [ \"$2\" = \"-f\" ]; then echo \"filtered=$3\"; else echo '1 matches in 1F:'; fi\n",
        marker.display()
    );
    // See #10248
    trusty_common::exec_stub::write_executable(&shim, body).expect("write the rtk shim");
    SHIM.with_borrow_mut(|path| *path = Some(shim));
    marker
}

/// Assert that `tool` returns `input` byte for byte without running rtk.
async fn assert_stays_raw(tool: &str, input: &str) {
    let dir = tempfile::tempdir().expect("tempdir");
    let marker = install_shim(dir.path());
    let (text, path) = compress_tool_output_async_with_path_using(shim_rtk, tool, input).await;
    assert_eq!(text, input, "{tool}: output must come back unchanged");
    assert!(
        !marker.exists(),
        "{tool}: rtk must not run without a filter"
    );
    assert_eq!(path, CompressionPath::NativeFallback, "{tool}");
}

/// Synthetic text whose first line holds a time, the shape rtk misreads.
fn timestamped_text() -> String {
    let mut text = String::from("Session notes 10:15:30 start\n");
    for i in 0..60 {
        text.push_str(&format!("synthetic line {i} with some words\n"));
    }
    text
}

#[tokio::test]
async fn unfiltered_tool_output_with_a_leading_timestamp_stays_raw() {
    assert_stays_raw("cat notes.txt", &timestamped_text()).await;
}

#[tokio::test]
async fn unfiltered_git_fetch_output_stays_raw() {
    assert_stays_raw("git fetch", &timestamped_text()).await;
}

#[tokio::test]
async fn unfiltered_long_listing_skips_the_native_list_filter() {
    // #13817: `ls` took over from `cat notes.txt`, which has no native filter now.
    let input = "synthetic-entry\n".repeat(250);
    // The trap: the native chain drops lines from exactly this input.
    assert_ne!(compress_tool_output("ls -la", &input), input);
    assert_stays_raw("ls -la", &input).await;
}

#[tokio::test]
async fn a_file_read_stays_raw_with_rtk_whatever_its_path() {
    let mut input = String::new();
    for i in 0..250 {
        match i % 5 {
            0 => input.push('\n'),
            1 => input.push_str(&format!("# heading {i}\n")),
            2 => input.push_str(&format!("// remark {i}\n")),
            _ => input.push_str(&format!("synthetic body line {i}\n")),
        }
    }
    for tool in [
        "cat notes.txt",
        "cat notes/test.log",
        "cat cargo-diff.txt",
        "cat /tmp/gate.txt",
    ] {
        assert_stays_raw(tool, &input).await;
    }
}

#[tokio::test]
async fn named_filter_still_runs_rtk() {
    // Also proves the marker the raw cases assert on can appear.
    let dir = tempfile::tempdir().expect("tempdir");
    let marker = install_shim(dir.path());
    let (text, path) =
        compress_tool_output_async_with_path_using(shim_rtk, "git status", &timestamped_text())
            .await;
    assert_eq!(text, "filtered=git-status\n");
    assert!(marker.exists());
    assert_eq!(path, CompressionPath::RtkBinary);
}
