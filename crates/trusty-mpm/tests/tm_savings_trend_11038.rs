//! The `savings_trend` tool against `tm savings status` (#11038).
//!
//! Why: AC1 says the trend equals `tm savings status --days 14`. The daemon
//! keeps its own aggregate, so only the built binary can show that both agree,
//! also after `tm repair savings-ledger` has rewritten the file.
//! What: a daemon under a scratch home answers `savings_trend` over its socket
//! while the CLI reads the same ledger, across an append and a repair. The
//! Savings view of `tm tui` asks the same daemon and must show those figures.
//! Test: `cargo test -p trusty-mpm --test integration tm_savings_trend_11038::`.

use std::io::Write;
use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

use crate::common;
use crate::disk_survey_mcp_smoke::{socket_call, spawn_daemon};
use trusty_mpm::tui::architect::Fetch;
use trusty_mpm::tui::home::savings::{fetch_trend, savings_lines};

/// `tools/call savings_trend`: the whole MCP result object.
fn call_trend(socket: &Path, arguments: Value) -> Value {
    let envelope = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": { "name": "savings_trend", "arguments": arguments },
    });
    let frame = socket_call(socket, "mpm.mcp.dispatch", envelope).expect("mpm.mcp.dispatch");
    frame["result"]["result"].clone()
}

/// The tool's rows, tokens in and tokens saved over 14 days.
fn trend_totals(socket: &Path) -> [u64; 3] {
    let result = call_trend(socket, json!({ "days": 14 }));
    assert_eq!(result["isError"], false, "{result}");
    let text = result["content"][0]["text"].as_str().expect("text");
    let trend: Value = serde_json::from_str(text).expect("JSON");
    assert_eq!(trend["days"].as_array().map(Vec::len), Some(14), "{trend}");
    let tm = &trend["totals"]["tm"];
    ["compress_rows", "tokens_compressed", "tokens_saved"]
        .map(|key| tm[key].as_u64().unwrap_or_else(|| panic!("{key}: {trend}")))
}

/// Assert that the Savings view of `tm tui` shows `rows`, `tokens` and `saved`.
fn assert_tui_shows(socket: &Path, [rows, tokens, saved]: [&str; 3]) {
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    let trend = runtime
        .block_on(fetch_trend(Some(socket), Duration::from_secs(30)))
        .expect("the daemon answers");
    let lines: Vec<String> = savings_lines(&Fetch::Ready(trend), 78, 40)
        .iter()
        .map(|line| line.to_string())
        .collect();
    for want in [
        format!("Tokens saved       {saved}"),
        format!("Tokens compressed  {tokens}"),
        format!("Compressed results {rows}"),
    ] {
        assert!(lines.contains(&want), "no {want:?} in {lines:#?}");
    }
}

/// Run `tm` under `home` and return its stdout.
fn tm(home: &Path, args: &[&str]) -> String {
    let output = common::tm_command_in(home)
        .args(args)
        .current_dir(home)
        .output()
        .expect("spawn tm");
    assert!(
        output.status.success(),
        "tm {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("utf8")
}

/// The CLI's figures, summed over its days and groups.
fn cli_totals(home: &Path) -> [u64; 3] {
    let text = tm(home, &["savings", "status", "--days", "14", "--json"]);
    let report: Value = serde_json::from_str(&text).expect("JSON");
    let mut totals = [0; 3];
    for day in report["days"].as_array().expect("days") {
        for group in day["groups"].as_object().expect("groups").values() {
            for (sum, key) in
                totals
                    .iter_mut()
                    .zip(["compress_rows", "tokens_compressed", "tokens_saved"])
            {
                *sum += group[key].as_u64().unwrap_or(0);
            }
        }
    }
    totals
}

fn append(ledger: &Path, text: &str) {
    std::fs::create_dir_all(ledger.parent().expect("parent")).expect("mkdir");
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(ledger)
        .expect("open");
    file.write_all(text.as_bytes()).expect("append");
}

/// AC1: the tool and the CLI agree at the start, after a new row, and after a
/// repair; a `days` outside 1 to 14 is refused in words.
#[test]
fn the_tool_and_the_cli_agree_also_after_a_repair() {
    let dir = tempfile::Builder::new()
        .prefix("tm-test-trend-")
        .tempdir_in("/tmp")
        .expect("scratch home");
    let home = std::fs::canonicalize(dir.path()).expect("canonical home");
    let ledger = home.join(".trusty-mpm/usage/savings.jsonl"); // path-literal: allow (fixture: the ledger in the scratch home)
    // Yesterday, so a run across midnight UTC keeps the row in the window.
    let day = (chrono::Utc::now() - chrono::Duration::days(1)).format("%Y-%m-%d");
    let row = |before: u64, saved: u64| {
        format!(
            r#"{{"ts":"{day}T01:00:00Z","session_id":"s1","technique":"compress","tokens_saved":{saved},"tokens_before":{before},"cost_saved_usd":0.0,"basis":"b","tool_type":"bash"}}"#
        )
    };
    append(&ledger, &format!("{}\n", row(1000, 700)));
    // Two rows on one line: neither counts until the repair splits them.
    append(&ledger, &format!("{}{}\n", row(10, 1), row(20, 2)));

    let repos = home.join("repos");
    std::fs::create_dir_all(&repos).expect("mkdir");
    let (_daemon, socket) = spawn_daemon(&home, &repos);
    assert_eq!(trend_totals(&socket), [1, 1000, 700]);
    assert_eq!(cli_totals(&home), [1, 1000, 700]);
    assert_tui_shows(&socket, ["1", "1,000", "700"]);

    append(&ledger, &format!("{}\n", row(100, 50)));
    assert_eq!(trend_totals(&socket), [2, 1100, 750]);
    assert_eq!(cli_totals(&home), [2, 1100, 750]);

    let root = home.join(".trusty-mpm"); // path-literal: allow (fixture: the root in the scratch home)
    let root = root.to_str().expect("utf8 root");
    tm(
        &home,
        &["repair", "savings-ledger", "--root", root, "--apply"],
    );
    assert_eq!(cli_totals(&home), [4, 1130, 753]);
    assert_eq!(trend_totals(&socket), [4, 1130, 753]);
    assert_tui_shows(&socket, ["4", "1,130", "753"]);

    let refused = call_trend(&socket, json!({ "days": 15 }));
    assert_eq!(refused["isError"], true, "{refused}");
    assert!(refused.to_string().contains("1 to 14"), "{refused}");
}
