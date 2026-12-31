//! The savings sign of `tm statusline` links to the console's savings view
//! (#10973).
//!
//! Why: the sign is plain terminal text and has no tooltip, so the link is the
//! way from the figure to its breakdown. The address, the ledger and the line
//! meet only in the built binary.
//! What: pipes a `statusLine` payload to `tm statusline` under a scratch home
//! with its own ledger and console discovery file, and reads the raw line.
//! Test: `cargo test -p trusty-mpm --test integration tm_statusline_savings_link_10973::`.

use crate::common;

use std::io::Write;
use std::path::Path;
use std::process::Stdio;

const OPEN: &str = "\u{1b}]8;;";
const SESSION: &str = "sess-10973";

/// The raw line `tm statusline` prints for [`SESSION`] under `home`, with the
/// automatic Bash rewrite on or off for the child.
fn statusline(home: &Path, rewrite_on: bool) -> String {
    let mut command = common::tm_command_in(home);
    // #14766: the segment depends on the rewrite switch; set it on the child
    // so the host's own value cannot decide the result.
    if rewrite_on {
        command.env("TRUSTY_MPM_BASH_REWRITE", "1");
    } else {
        command.env_remove("TRUSTY_MPM_BASH_REWRITE");
    }
    let mut child = command
        .arg("statusline")
        .current_dir(home)
        // macOS ignores `$HOME` for the data dir that holds the console address.
        .env("TRUSTY_DATA_DIR_OVERRIDE", home.join("data"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn `tm statusline`");
    let payload = serde_json::json!({"session_id": SESSION, "cost": {"total_cost_usd": 1.23}});
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(payload.to_string().as_bytes())
        .expect("write stdin");
    let output = child.wait_with_output().expect("wait for `tm statusline`");
    assert!(
        output.status.success(),
        "tm statusline failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let line = String::from_utf8(output.stdout).expect("utf8 stdout");
    line.trim_end_matches('\n').to_string()
}

fn write_file(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("create dir");
    std::fs::write(path, text).expect("write file");
}

/// Assert that the line ends with `sign` linked to the savings view at `base`,
/// and that the version link is the only other one.
fn assert_sign_links(line: &str, sign: &str, base: &str) {
    assert_eq!(
        line.rsplit(" | ").next(),
        Some(format!("{OPEN}{base}/?view=savings\u{7}{sign}{OPEN}\u{7}").as_str()),
        "the savings segment: {line:?}"
    );
    assert!(
        line.starts_with(&format!("{OPEN}{base}\u{7}TM ")),
        "the version link keeps its target: {line:?}"
    );
    assert_eq!(
        line.matches(OPEN).count(),
        4,
        "two links, each opened and closed: {line:?}"
    );
}

/// Why (#10973): the link must name the port the console is recorded on, and
/// the visible text must stay the bare figures.
/// Test: itself.
#[test]
fn the_savings_sign_links_to_the_savings_view_of_the_recorded_console() {
    let home = tempfile::tempdir().expect("temp home");
    write_file(
        &home.path().join("data/trusty-console/http_addr"),
        "127.0.0.1:9911\n",
    );
    let row = serde_json::json!({
        "ts": "2026-12-24T12:00:00Z", "session_id": SESSION, "technique": "compress",
        "tokens_saved": 250, "tokens_before": 1000, "cost_saved_usd": 0.01,
        "basis": "fixture", "model_source": "statusline",
    });
    write_file(
        &home.path().join(".trusty-mpm/usage/savings.jsonl"), // path-literal: allow (fixture: the ledger in the scratch home)
        &format!("{row}\n"),
    );

    assert_sign_links(
        &statusline(home.path(), true),
        "\u{1f4b8}25%/25%",
        "http://127.0.0.1:9911",
    );
}

/// Why (#10973): a session without savings still shows the sign, and a console
/// without a recorded address is linked on its default port.
/// Test: itself.
#[test]
fn the_empty_savings_sign_links_to_the_default_console() {
    let home = tempfile::tempdir().expect("temp home");
    let base = format!(
        "http://{}",
        trusty_mpm::core::discovery::DEFAULT_CONSOLE_ADDR
    );
    assert_sign_links(&statusline(home.path(), true), "\u{1f4b8}\u{2014}", &base);
}

/// Why (#14766, AC1): with the rewrite off and no rows the sign says `off`,
/// read through the hook's own switch in the built binary.
/// Test: itself.
#[test]
fn the_savings_sign_reads_off_when_the_rewrite_is_off() {
    let home = tempfile::tempdir().expect("temp home");
    let base = format!(
        "http://{}",
        trusty_mpm::core::discovery::DEFAULT_CONSOLE_ADDR
    );
    assert_sign_links(&statusline(home.path(), false), "\u{1f4b8}off", &base);
}
