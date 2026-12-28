//! `tm hook` names the subagent on each opportunity row and `tm doctor` shows
//! the savings per tool and per subagent (#10973).
//!
//! Why: the writer, the ledger and the doctor report meet only in the built
//! binary, and `tm doctor --json` is a contract scripts parse.
//! What: feeds real-shaped hook payloads to `tm hook` under a scratch home with
//! no opt-in variable set, then reads the ledger rows and both doctor forms.
//! Test: `cargo test -p trusty-mpm --test integration tm_savings_breakdown_10973::`.

use crate::common;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use serde_json::{Value, json};

/// Run `tm hook` under `home` with the default (unset) rewrite switch.
fn run_hook(home: &Path, payload: &Value) -> String {
    let mut child = common::tm_command_in(home)
        .args(["--url", "http://127.0.0.1:1", "hook"])
        .current_dir(home)
        .env_remove("TRUSTY_MPM_DISABLE_HOOKS")
        .env_remove("CLAUDE_MPM_SUB_AGENT")
        .env_remove("TRUSTY_MPM_BASH_REWRITE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn `tm hook`");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(payload.to_string().as_bytes())
        .expect("write stdin");
    let output = child.wait_with_output().expect("wait for `tm hook`");
    assert!(
        output.status.success(),
        "tm hook failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("utf8 stdout")
}

/// Every file under `dir` whose path ends with `suffix`.
fn files_ending(dir: &Path, suffix: &str) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|e| e.path())
        .flat_map(|p| match p.is_dir() {
            true => files_ending(&p, suffix),
            false => vec![p],
        })
        .filter(|p| p.to_string_lossy().ends_with(suffix))
        .collect()
}

/// The opportunity day files under `home`, oldest first: two when the hooks ran
/// across midnight UTC.
fn day_files(home: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = files_ending(home, ".jsonl")
        .into_iter()
        .filter(|p| p.parent().is_some_and(|d| d.ends_with("usage/opportunity")))
        .collect();
    assert!(!files.is_empty(), "no opportunity day file");
    files.sort();
    files
}

/// One payload per way a row gets, or does not get, a subagent name.
fn payloads() -> Vec<Value> {
    let long = "line of output\n".repeat(300);
    vec![
        // A tool call inside a subagent: Claude Code sends its type and id.
        json!({"hook_event_name": "PostToolUse", "session_id": "s", "agent_id": "a1",
            "agent_type": "rust-engineer", "tool_name": "mcp__x__y",
            "tool_response": [{"type": "text", "text": long}]}),
        // The dispatch itself, seen by the main thread.
        json!({"hook_event_name": "PostToolUse", "session_id": "s", "tool_name": "Agent",
            "tool_input": {"prompt": "p", "subagent_type": "rust-engineer"},
            "tool_response": {"content": [{"type": "text", "text": long}]}}),
        // A main-thread call carries neither key.
        json!({"hook_event_name": "PostToolUse", "session_id": "s", "tool_name": "Read",
            "tool_response": long}),
        // Inside a subagent whose type is missing: never guessed.
        json!({"hook_event_name": "PostToolUse", "session_id": "s", "agent_id": "a2",
            "tool_name": "Read", "tool_response": long}),
    ]
}

/// Run `tm doctor` with `args`; the exit code follows the verdict, so only the
/// output is returned.
fn doctor(home: &Path, args: &[&str]) -> (String, String) {
    let output = common::tm_command_in(home)
        .arg("doctor")
        .args(args)
        .current_dir(home)
        .output()
        .expect("spawn `tm doctor`");
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// #10973: the row carries the name the event carried, and only that.
#[test]
fn a_hook_row_names_the_subagent_its_event_carries() {
    let home = tempfile::tempdir().expect("scratch home");
    for payload in payloads() {
        run_hook(home.path(), &payload);
    }
    let text: String = day_files(home.path())
        .iter()
        .map(|p| std::fs::read_to_string(p).expect("day file"))
        .collect();
    let agents: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).expect("row")["agent"].clone())
        .collect();
    assert_eq!(
        agents,
        [
            json!("rust-engineer"),
            json!("rust-engineer"),
            json!("main"),
            Value::Null
        ],
        "{text}"
    );
}

/// #10973: naming and showing changes no tool output. With no opt-in set, no
/// result is compressed: the hook prints nothing and writes no savings row.
#[test]
fn nothing_is_compressed_by_default() {
    let home = tempfile::tempdir().expect("scratch home");
    let mut all = payloads();
    all.push(json!({"hook_event_name": "PreToolUse", "session_id": "s",
        "cwd": home.path(), "tool_name": "Bash",
        "tool_input": {"command": "git diff"}}));
    for payload in all {
        assert_eq!(run_hook(home.path(), &payload).trim(), "", "{payload}");
    }
    let ledgers = files_ending(home.path(), "usage/savings.jsonl");
    assert!(ledgers.is_empty(), "{ledgers:?}");
}

/// #10973 acceptance: `tm doctor --json` and the text report carry the same
/// per-tool and per-subagent figures, and a cut day says so in both.
#[test]
fn tm_doctor_shows_savings_per_tool_and_per_subagent_in_both_forms() {
    let home = tempfile::tempdir().expect("scratch home");
    for payload in payloads() {
        run_hook(home.path(), &payload);
    }
    // Four stored rows and twelve dropped: 75% of the day is missing.
    std::fs::write(
        day_files(home.path())[0].with_extension("dropped"),
        ".".repeat(12),
    )
    .expect("drop counter");

    let (stdout, stderr) = doctor(home.path(), &["--json"]);
    let report: Value = serde_json::from_str(&stdout)
        .unwrap_or_else(|e| panic!("not one JSON document: {e}\n{stdout}\n{stderr}"));
    let check = |name: &str| -> Value {
        report["checks"]
            .as_array()
            .and_then(|cs| cs.iter().find(|c| c["name"] == name))
            .cloned()
            .unwrap_or_else(|| panic!("no {name} row: {stdout}"))
    };
    let by_tool = check("savings_by_tool");
    let by_agent = check("savings_by_subagent");
    let tools = &by_tool["data"]["totals"]["groups"];
    assert_eq!(tools["mcp"]["opportunity_rows"], 1, "{by_tool}");
    assert_eq!(tools["mcp"]["tokens_saved"], 0, "{by_tool}");
    assert_eq!(
        tools["subagent (Agent result)"]["opportunity_rows"], 1,
        "{by_tool}"
    );
    let agents = &by_agent["data"]["totals"]["groups"];
    assert_eq!(agents["rust-engineer"]["opportunity_rows"], 1, "{by_agent}");
    assert_eq!(agents["unknown"]["opportunity_rows"], 1, "{by_agent}");
    for name in ["rust-engineer", "main"] {
        assert!(agents[name]["tokens_saved"].is_null(), "{by_agent}");
    }
    assert_eq!(agents["unknown"]["tokens_saved"], 0, "{by_agent}");
    let message = by_agent["message"].as_str().expect("message");
    assert!(message.contains("saved unknown"), "{message}");
    for row in [&by_tool, &by_agent] {
        assert_eq!(row["data"]["totals"]["dropped_share_pct"], 75.0, "{row}");
        let message = row["message"].as_str().expect("message");
        assert!(message.contains("PARTIAL"), "{message}");
        assert!(message.contains("75.0%"), "{message}");
        assert_eq!(row["status"], "ok", "{row}");
    }

    let (text, _) = doctor(home.path(), &[]);
    for row in [&by_tool, &by_agent] {
        let message = row["message"].as_str().expect("message");
        assert!(text.contains(message), "text and JSON differ:\n{text}");
    }
}
