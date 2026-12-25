//! `tm hook` compression-opportunity observer (#10973 steps 1–2).
//!
//! Why: the savings ledger recorded only the Bash calls `tm hook` rewrote, so
//! subagent results, MCP output, Read/Grep/WebFetch and every unwrapped Bash
//! call were invisible — and so was the October drop in rewrites. The owner's
//! ask: every tool call and every subagent response is looked at for
//! compression opportunities, and tracked. This observer measures; it changes
//! no tool output.
//! What: on `PostToolUse` and `SubagentStop`, [`opportunity_row`] reads the
//! result text out of the payload, dry-runs the existing compressor over at
//! most [`OBSERVER_SCAN_CAP`] bytes of it, and [`observe`] appends one
//! [`OpportunityRow`] to the bounded opportunity ledger under
//! `usage/opportunity/` — never to `savings.jsonl`, which the statusline reads
//! whole on every refresh, so the `💸` figure and its cost are unchanged
//! (#7867, #10981 review). Each row carries a `skip_reason`: for Bash the
//! `PreToolUse` decision replayed on the logged call (`hook_bash_decision`),
//! otherwise `non_bash` or `no_gain`.
//! Test: `a_subagent_result_and_an_mcp_result_each_append_an_opportunity_row`,
//! `a_bash_opportunity_row_records_why_no_rewrite_applied`,
//! `a_non_bash_row_is_non_bash_or_no_gain`
//! (end to end), `a_bash_result_is_measured_under_its_derived_tool_name`,
//! `a_huge_result_is_scanned_only_up_to_the_cap`,
//! `a_subagent_stop_without_a_message_writes_no_row`,
//! `a_large_opportunity_volume_leaves_the_savings_ledger_untouched`,
//! `an_unwritable_ledger_does_not_fail_the_hook`.

use std::path::Path;

use serde_json::Value;
use trusty_agents_common::compress::compress_tool_output;
use trusty_mpm::core::savings_opportunity::{
    MAIN_AGENT, OpportunityAppend, OpportunityRow, SkipReason, append_opportunity,
    opportunity_dir_in, tool_type_of,
};

use trusty_mpm::core::savings_compress_outcome::take_outcome;

use super::hook_bash_decision::{bash_rewrite_enabled, bash_skip_reason, compress_tool_arg};
use super::hook_chain_shape::{command_shape, dominant_step};
use super::hook_rewrite::{effective_tool_name, hook_cwd};

/// The most result bytes one hook invocation hands the compressor's dry run.
///
/// Why: `SubagentStop` runs synchronously inside a 5 s hook budget and a tool
/// result can be many megabytes; the dry run is the only super-linear-risk
/// step. 256 KiB is far above the compressor's size gate yet keeps the dry run
/// to milliseconds. Bytes past the cap are counted, not scanned, and count as
/// uncompressed, so the cap can only understate an opportunity.
/// Test: `a_huge_result_is_scanned_only_up_to_the_cap`.
pub(crate) const OBSERVER_SCAN_CAP: usize = 256 * 1024;

/// Append this event's opportunity row to the operator's ledger, if it has one.
///
/// Why: see the module doc.
/// What: resolves the framework root the statusline reads from (the same
/// `--root`/`TRUSTY_MPM_ROOT`/config chain `tm compress` uses), then
/// [`observe_in`].
/// Test: `a_subagent_result_and_an_mcp_result_each_append_an_opportunity_row`.
pub(crate) fn observe(event: &str, payload: Option<&Value>, session_id: &str) {
    match super::managed_root::resolve_managed_paths(None) {
        Ok(paths) => observe_in(&paths.root, event, payload, session_id),
        Err(e) => {
            eprintln!("trusty-mpm: #10973 opportunity row not written: no framework root: {e}")
        }
    }
}

/// [`observe`] against an explicit framework root.
///
/// FAIL-OPEN, deliberately: a ledger write failure is printed to stderr and
/// the hook continues. The row is telemetry about a tool result that has
/// already reached the model; failing the hook would turn a full disk into a
/// blocked `SubagentStop` delivery (#6556) while recovering nothing.
/// Test: `an_unwritable_ledger_does_not_fail_the_hook`.
pub(crate) fn observe_in(root: &Path, event: &str, payload: Option<&Value>, session_id: &str) {
    let Some(mut row) = payload.and_then(|p| opportunity_row(event, p, session_id)) else {
        return;
    };
    // #11560: the replayed decision says the call was rewritten; the filter's
    // own outcome says whether it saved anything.
    if row.skip_reason == SkipReason::Compressed
        && let Some(p) = payload
    {
        row.skip_reason = compressed_outcome(root, p, session_id);
    }
    // #10981 review: its own bounded ledger, never the statusline's file.
    match append_opportunity(root, &row) {
        Ok(OpportunityAppend::Written | OpportunityAppend::DayFull) => {}
        // #10981 round 2: said once a day; later drops are only counted.
        Ok(OpportunityAppend::DayFullMarked) => eprintln!(
            "trusty-mpm: #10973 today's opportunity ledger under {} is full; \
             further rows are counted, not stored",
            opportunity_dir_in(root).display()
        ),
        Err(e) => eprintln!(
            "trusty-mpm: #10973 opportunity row not written under {}: {e}",
            opportunity_dir_in(root).display()
        ),
    }
}

/// `Compressed`, or `CompressedNoGain` when `tm compress` saved nothing (#11560).
///
/// Why: the opportunity row is written here, after the call, but the replayed
/// `PreToolUse` decision only knows the call was rewritten. The filter leaves
/// its outcome in `savings_compress_outcome`, keyed by session and `--tool`.
/// What: joins and consumes that outcome; no outcome (no session id in the
/// filter, an older `tm`, a lost race) keeps `Compressed`.
/// Test: `a_zero_saving_compress_row_reads_compressed_no_gain`.
fn compressed_outcome(root: &Path, payload: &Value, session_id: &str) -> SkipReason {
    let cwd = hook_cwd(Some(payload));
    let on = bash_rewrite_enabled();
    let Some(tool) = compress_tool_arg(payload.get("tool_input"), cwd.as_deref(), on) else {
        return SkipReason::Compressed;
    };
    match take_outcome(root, session_id, &tool) {
        Some(false) => SkipReason::CompressedNoGain,
        _ => SkipReason::Compressed,
    }
}

/// The opportunity row an event's payload describes, or `None`.
///
/// What: `PostToolUse` → the `tool_response`, under [`tool_type_of`] the
/// `tool_name`; a Bash result is dry-run under its [`effective_tool_name`], the
/// name `tm compress` itself would use. `SubagentStop` → its
/// `last_assistant_message`, as a `subagent`; `None` when the payload carries
/// none. Any other event, or a result with no text at all, → `None`.
/// Test: `a_bash_result_is_measured_under_its_derived_tool_name`,
/// `a_subagent_stop_without_a_message_writes_no_row`.
pub(crate) fn opportunity_row(
    event: &str,
    payload: &Value,
    session_id: &str,
) -> Option<OpportunityRow> {
    // #10973: `bash` is `Some(reason)` for a Bash call — the hook's own decision.
    let mut shape = None;
    let (tool_type, dispatch, result, bash) = match event {
        "PostToolUse" => {
            let tool = payload.get("tool_name")?.as_str()?;
            let dispatch = match payload["tool_input"]["command"].as_str() {
                // #11507: a chain is named by its dominant step, never `cd`.
                Some(cmd) if tool == "Bash" => {
                    shape = command_shape(cmd.trim());
                    dominant_step(cmd.trim()).unwrap_or_else(|| effective_tool_name(cmd.trim()))
                }
                _ => tool.to_string(),
            };
            let bash = (tool == "Bash").then(|| {
                let cwd = hook_cwd(Some(payload));
                bash_skip_reason(
                    payload.get("tool_input"),
                    cwd.as_deref(),
                    bash_rewrite_enabled(),
                )
            });
            let result = payload.get("tool_response")?;
            (tool_type_of(tool), dispatch, result, bash)
        }
        "SubagentStop" => {
            let message = payload.get("last_assistant_message")?;
            (
                tool_type_of("SubagentStop"),
                "SubagentStop".to_string(),
                message,
                None,
            )
        }
        _ => return None,
    };
    let mut text = String::new();
    let returned = collect_text(result, &mut text, OBSERVER_SCAN_CAP);
    if returned == 0 {
        return None;
    }
    let scanned = text.len() as u64;
    let compressed = compress_tool_output(&dispatch, &text).len() as u64;
    let would_compress = compressed + (returned - scanned);
    Some(
        OpportunityRow::new(
            event,
            session_id,
            &tool_type,
            &dispatch,
            returned,
            scanned,
            would_compress,
        )
        .with_agent(agent_name(event, payload)) // #10973
        .with_skip_reason(skip_reason(bash, would_compress < returned))
        .with_command_shape(shape),
    )
}

/// The row's [`SkipReason`] from the Bash decision, if any, and the measured gain.
///
/// Why (#10973): a Bash call had a decision, and that decision is the reason
/// whatever the gain — a `git diff | head` row is `Chained` even when its dry
/// run finds nothing. Nothing compresses a
/// non-Bash result, so there the informative split is by gain.
/// What: `Some(reason)` → `reason`; `None` → `NonBash` with a gain, else `NoGain`.
/// Test: `a_non_bash_row_is_non_bash_or_no_gain`,
/// `a_bash_opportunity_row_records_why_no_rewrite_applied`.
fn skip_reason(bash: Option<SkipReason>, gains: bool) -> SkipReason {
    match bash {
        Some(reason) => reason,
        None if gains => SkipReason::NonBash,
        None => SkipReason::NoGain,
    }
}

/// Total bytes of every string leaf in `value`; the first `cap` of them into `out`.
///
/// Why: Bash returns `{stdout, stderr}`, an MCP tool an array of content blocks,
/// `Agent` a `{content: […]}` object. Counting string leaves measures the text
/// the model reads under every one of those shapes without a per-tool parser.
/// What: depth-first over arrays and object values; `out` grows to at most
/// `cap` bytes, cut on a char boundary. Numbers, booleans and keys are ignored.
/// Test: `a_huge_result_is_scanned_only_up_to_the_cap`.
fn collect_text(value: &Value, out: &mut String, cap: usize) -> u64 {
    match value {
        Value::String(s) => {
            let room = cap.saturating_sub(out.len());
            if room > 0 {
                let mut end = room.min(s.len());
                while !s.is_char_boundary(end) {
                    end -= 1;
                }
                out.push_str(&s[..end]);
            }
            s.len() as u64
        }
        Value::Array(items) => items.iter().map(|v| collect_text(v, out, cap)).sum(),
        Value::Object(map) => map.values().map(|v| collect_text(v, out, cap)).sum(),
        _ => 0,
    }
}

/// Longest subagent name a row stores, in characters.
const AGENT_NAME_MAX: usize = 64;

/// The subagent this event names, for the row's `agent` (#10973).
///
/// Why: per-subagent savings need a name, and a guessed one is worse than none.
/// What: an `Agent`/`Task` call → its `subagent_type`, the agent whose result
/// it returned. Any other event → its `agent_type`, which Claude Code sends
/// inside a subagent and on `SubagentStop`. A `PostToolUse` with neither
/// `agent_type` nor `agent_id` ran on the main thread → [`MAIN_AGENT`].
/// Otherwise `None`, which readers show as `unknown`.
/// Test: `a_hook_row_names_the_subagent_its_event_carries`.
fn agent_name(event: &str, payload: &Value) -> Option<String> {
    let tool = payload["tool_name"].as_str();
    let field = match tool {
        Some("Agent" | "Task") => return clean_name(&payload["tool_input"]["subagent_type"]),
        _ => &payload["agent_type"],
    };
    let main_thread = event == "PostToolUse" && payload.get("agent_id").is_none();
    clean_name(field).or_else(|| main_thread.then(|| MAIN_AGENT.to_string()))
}

/// `value` as a non-empty name of at most [`AGENT_NAME_MAX`] printable characters.
fn clean_name(value: &Value) -> Option<String> {
    let name: String = value
        .as_str()?
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(AGENT_NAME_MAX)
        .collect();
    (!name.is_empty()).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn cargo_output() -> String {
        let mut s = String::new();
        for i in 0..400 {
            s.push_str(&format!("test mod::t{i} ... ok\n"));
        }
        s.push_str("test result: ok. 400 passed; 0 failed\n");
        s
    }

    #[test]
    fn a_bash_result_is_measured_under_its_derived_tool_name() {
        let out = cargo_output();
        let payload = json!({
            "tool_name": "Bash",
            "tool_input": {"command": "cargo test -p x"},
            "tool_response": {"stdout": out, "stderr": "", "interrupted": false},
        });
        let row = opportunity_row("PostToolUse", &payload, "s1").expect("a row");
        assert_eq!(row.tool_type, "bash");
        assert_eq!(row.tool_name, "cargo test");
        assert_eq!(row.session_id, "s1");
        assert_eq!(row.bytes_returned, out.len() as u64);
        assert!(row.would_compress_bytes < row.bytes_returned, "{row:?}");
    }

    /// #11507: on the pre-fix commit this row was named `cd` with no shape.
    #[test]
    fn a_chained_bash_row_names_the_dominant_step_and_its_shape() {
        let payload = json!({
            "tool_name": "Bash",
            "tool_input": {"command": "cd /private/dir && cargo build && cargo test -p x"},
            "tool_response": {"stdout": cargo_output(), "stderr": ""},
        });
        let row = opportunity_row("PostToolUse", &payload, "s1").expect("a row");
        assert_eq!(row.tool_name, "cargo test");
        assert_eq!(row.command_shape.as_deref(), Some("cd && cargo && cargo"));
    }

    /// #11034: the opportunity row and the `compress` row name a caller by one
    /// rule. A main session started with an agent name is `main` in both, and a
    /// caller or a dispatched agent nobody can name has no name, never `main`.
    #[test]
    fn an_opportunity_row_names_its_caller_as_a_compress_row_does() {
        use trusty_mpm::core::savings_compress::caller_agent;
        let row_agent_of = |event: &str, keys: &Value| {
            let mut payload = json!({"tool_name": "Read", "tool_response": "text",
                "last_assistant_message": "text"});
            for (key, value) in keys.as_object().expect("an object") {
                payload[key] = value.clone();
            }
            let row = opportunity_row(event, &payload, "s1").expect("a row");
            (row.agent, payload)
        };
        for (keys, expected) in [
            (json!({}), Some("main")),
            (json!({"agent_type": "pm"}), Some("main")),
            (json!({"agent_id": "a", "agent_type": "qa"}), Some("qa")),
            (json!({"agent_id": "a"}), None),
            (json!({"agent_id": "a", "agent_type": "main"}), None),
            (json!({"agent_id": "a", "agent_type": "$(x)"}), None),
        ] {
            let (agent, payload) = row_agent_of("PostToolUse", &keys);
            assert_eq!(agent.as_deref(), expected, "{keys}");
            assert_eq!(agent, caller_agent(&payload, true), "{keys}");
        }
        // A `SubagentStop` is never the main session's; a dispatch names the
        // agent it started.
        for (event, keys, expected) in [
            ("SubagentStop", json!({}), None),
            ("SubagentStop", json!({"agent_type": "qa"}), Some("qa")),
            (
                "PostToolUse",
                json!({"tool_name": "Agent", "tool_input": {"subagent_type": "qa"}}),
                Some("qa"),
            ),
            (
                "PostToolUse",
                json!({"tool_name": "Agent", "tool_input": {"subagent_type": "main"}}),
                None,
            ),
        ] {
            let (agent, _) = row_agent_of(event, &keys);
            assert_eq!(agent.as_deref(), expected, "{event} {keys}");
        }
    }

    #[test]
    fn a_huge_result_is_scanned_only_up_to_the_cap() {
        let huge = "é".repeat(10 * 1024 * 1024); // 20 MiB, two bytes a char
        let payload = json!({"tool_name": "Read", "tool_response": huge});
        let started = std::time::Instant::now();
        let row = opportunity_row("PostToolUse", &payload, "s1").expect("a row");
        let elapsed = started.elapsed();
        assert_eq!(row.bytes_returned, huge.len() as u64);
        assert!(
            row.bytes_scanned <= OBSERVER_SCAN_CAP as u64,
            "{}",
            row.bytes_scanned
        );
        assert!(row.would_compress_bytes <= row.bytes_returned);
        assert!(elapsed < std::time::Duration::from_secs(2), "{elapsed:?}");
    }

    #[test]
    fn a_subagent_stop_without_a_message_writes_no_row() {
        assert!(opportunity_row("SubagentStop", &json!({"agent_id": "a"}), "s1").is_none());
        assert!(opportunity_row("PreToolUse", &json!({"tool_name": "Read"}), "s1").is_none());
        let stop = json!({"last_assistant_message": "done: 3 files changed"});
        let row = opportunity_row("SubagentStop", &stop, "s1").expect("a row");
        assert_eq!(row.tool_type, "subagent");
        assert_eq!(row.event, "SubagentStop");
    }

    /// #10973 critic finding 1: the statusline reads `savings.jsonl` whole on
    /// every refresh, so opportunity volume must never reach that file.
    #[test]
    fn a_large_opportunity_volume_leaves_the_savings_ledger_untouched() {
        use trusty_mpm::core::savings::{fold_session_per_call, savings_log_in};
        let dir = tempfile::tempdir().expect("tempdir");
        let ledger = savings_log_in(dir.path());
        std::fs::create_dir_all(ledger.parent().expect("parent")).expect("mkdir");
        let compress_row = r#"{"ts":"2026-11-10T00:00:00Z","session_id":"s1","technique":"compress","tokens_saved":900,"tokens_before":1000,"cost_saved_usd":0.01,"basis":"b","model_source":""}"#;
        std::fs::write(&ledger, format!("{compress_row}\n")).expect("seed");
        let before = std::fs::metadata(&ledger).expect("stat").len();
        let fold_before = fold_session_per_call(&ledger, "s1");
        let payload = json!({"tool_name": "Read", "tool_response": "x".repeat(500)});
        for _ in 0..2_000 {
            observe_in(dir.path(), "PostToolUse", Some(&payload), "s1");
        }
        assert_eq!(std::fs::metadata(&ledger).expect("stat").len(), before);
        assert_eq!(fold_session_per_call(&ledger, "s1"), fold_before);
    }

    #[test]
    fn an_unwritable_ledger_does_not_fail_the_hook() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("usage"), "not a directory").expect("blocker");
        let payload = json!({"tool_name": "Read", "tool_response": "x".repeat(500)});
        observe_in(dir.path(), "PostToolUse", Some(&payload), "s1");
        assert!(
            dir.path().join("usage").is_file(),
            "the blocker is untouched"
        );
    }
}
