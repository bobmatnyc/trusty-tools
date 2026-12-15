//! Unit tests for `permissions::pm_guard` (#12707): the hook-output contract,
//! the tool-name mapping, the payload, and when a run gets a guard.
//!
//! Why: the loop-level tests in `agent_loop::tests::pm_guard` prove a refusal
//! never reaches the tool; these pin each decision the refusal rests on.
//! Test: this module.

use std::path::Path;

use serde_json::{Value, json};

use crate::permissions::pm_guard::{
    PmGuard, PmGuardError, Verdict, claude_calls, interpret, rewritten_args,
};

const DENY: &str = r#"{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"tm pm-guard: no [policy GP-005 destructive-delete; source: #4031]"}}"#;

/// Claude Code's reading of a `PreToolUse` hook, as tm emits it
/// (`pm_guard_response::build_pretooluse_deny_response`): every row is one
/// exit code and output, and the verdict or error kind it must give.
/// Test: this test.
#[test]
fn interpret_reads_the_claude_code_hook_contract() {
    // `None` in the last column: the guard failed, so the call fails closed.
    let deny = |r: &str| Some(Verdict::Deny(r.to_string()));
    let tm_reason = "tm pm-guard: no [policy GP-005 destructive-delete; source: #4031]";
    let cases: &[(Option<i32>, &str, &str, Option<Verdict>)] = &[
        // Allow: exit 0 and nothing printed.
        (Some(0), "", "", Some(Verdict::Allow)),
        (Some(0), "  \n", "", Some(Verdict::Allow)),
        // tm's deny envelope.
        (Some(0), DENY, "", deny(tm_reason)),
        // Context decides nothing.
        (
            Some(0),
            r#"{"hookSpecificOutput":{"hookEventName":"PreToolUse","additionalContext":"note"}}"#,
            "",
            Some(Verdict::Allow),
        ),
        // #12707: an `ask` is an ask, a rewrite is a rewrite, a deny wins.
        (
            Some(0),
            r#"{"hookSpecificOutput":{"permissionDecision":"ask","permissionDecisionReason":"confirm"}}"#,
            "",
            Some(Verdict::Ask("confirm".to_string())),
        ),
        (
            Some(0),
            r#"{"hookSpecificOutput":{"permissionDecision":"ask","updatedInput":{"command":"x"}}}"#,
            "",
            Some(Verdict::Rewrite {
                input: json!({"command": "x"}),
                ask: Some("tm pm-guard asked for approval and gave no reason".to_string()),
            }),
        ),
        (
            Some(0),
            r#"{"hookSpecificOutput":{"updatedInput":{"command":"x"}}}"#,
            "",
            Some(Verdict::Rewrite {
                input: json!({"command": "x"}),
                ask: None,
            }),
        ),
        (
            Some(0),
            r#"{"hookSpecificOutput":{"permissionDecision":"deny","permissionDecisionReason":"no","updatedInput":{"command":"x"}}}"#,
            "",
            deny("no"),
        ),
        // The legacy top-level form Claude Code still honours.
        (
            Some(0),
            r#"{"decision":"block","reason":"legacy no"}"#,
            "",
            deny("legacy no"),
        ),
        // Exit 2: blocked, stderr is the reason.
        (Some(2), "", "blocked by rule\n", deny("blocked by rule")),
        // Fail closed on everything else.
        (Some(0), "not json", "", None),
        (Some(0), "[1,2]", "", None),
        (
            Some(0),
            r#"{"hookSpecificOutput":{"permissionDecision":"maybe"}}"#,
            "",
            None,
        ),
        (Some(1), "", "boom", None),
        (Some(101), DENY, "", None),
        (None, "", "", None),
    ];
    for (code, stdout, stderr, expected) in cases {
        let got = interpret(*code, stdout.as_bytes(), stderr.as_bytes());
        match expected {
            Some(verdict) => assert_eq!(
                got.as_ref().ok(),
                Some(verdict),
                "code {code:?} stdout {stdout:?}: got {got:?}"
            ),
            None => assert!(
                got.is_err(),
                "code {code:?} stdout {stdout:?} must fail closed, got {got:?}"
            ),
        }
    }
}

/// Unparseable output names what was printed, so the refusal is diagnosable.
/// Test: this test.
#[test]
fn unparseable_output_is_quoted_in_the_error() {
    let got = interpret(Some(0), b"garbage out", b"");
    match got {
        Err(PmGuardError::Unparseable(detail)) => {
            assert!(detail.contains("garbage out"), "{detail}")
        }
        other => panic!("expected Unparseable, got {other:?}"),
    }
}

/// One mapping row: a tcode tool and its arguments, and the Claude Code calls
/// tm's guard must see for it. #12707: named for `clippy::type_complexity`.
type MappingCase = (&'static str, Value, Vec<(&'static str, Value)>);

/// Each tcode tool maps to the Claude Code name and input fields tm's guard
/// reads; an unknown tool still reaches the guard under its own name.
/// Test: this test.
#[test]
fn claude_calls_maps_tcode_tools_to_claude_code_names() {
    let cases: Vec<MappingCase> = vec![
        (
            "bash",
            json!({"command": "git push origin HEAD:main", "timeout_secs": 5}),
            vec![("Bash", json!({"command": "git push origin HEAD:main"}))],
        ),
        (
            "write_file",
            json!({"path": "src/a.rs", "content": "x"}),
            vec![("Write", json!({"file_path": "src/a.rs", "content": "x"}))],
        ),
        (
            "write_files",
            json!({"files": [{"path": "a", "content": "1"}, {"path": "b", "content": "2"}]}),
            vec![
                ("Write", json!({"file_path": "a", "content": "1"})),
                ("Write", json!({"file_path": "b", "content": "2"})),
            ],
        ),
        (
            "edit",
            json!({"path": "a.rs", "old_string": "x", "new_string": "y"}),
            vec![(
                "Edit",
                json!({"file_path": "a.rs", "old_string": "x", "new_string": "y"}),
            )],
        ),
        (
            "edit",
            json!({"path": "a.rs", "content": "whole"}),
            vec![("Write", json!({"file_path": "a.rs", "content": "whole"}))],
        ),
        (
            "read_file",
            json!({"path": "a.rs", "start_line": 1}),
            vec![("Read", json!({"file_path": "a.rs"}))],
        ),
        (
            "grep",
            json!({"pattern": "fn", "path": "src"}),
            vec![("Grep", json!({"pattern": "fn", "path": "src"}))],
        ),
        (
            "glob",
            json!({"pattern": "**/*.rs"}),
            vec![("Glob", json!({"pattern": "**/*.rs"}))],
        ),
        (
            "list_dir",
            json!({"path": "."}),
            vec![("LS", json!({"path": "."}))],
        ),
        (
            "delegate_to_agent",
            json!({"agent_name": "engineer", "task": "t"}),
            vec![(
                "delegate_to_agent",
                json!({"agent_name": "engineer", "task": "t"}),
            )],
        ),
    ];
    for (tool, args, expected) in cases {
        let expected: Vec<(String, Value)> = expected
            .into_iter()
            .map(|(name, input)| (name.to_string(), input))
            .collect();
        assert_eq!(claude_calls(tool, &args), expected, "tool {tool}");
    }
}

/// #12707: only a `bash` rewrite that changes `command` alone is applied;
/// an unchanged input is no rewrite; anything else refuses the call.
/// Test: this test.
#[test]
fn rewritten_args_applies_only_a_bash_command_change() {
    let args = json!({"command": "cargo test -p x", "timeout_secs": 600});
    let sent = json!({"command": "cargo test -p x"});
    let lease = json!({"command": "tm build-lease -- cargo test -p x"});
    assert_eq!(
        rewritten_args("bash", &args, &sent, &lease).ok(),
        Some(Some(
            json!({"command": "tm build-lease -- cargo test -p x", "timeout_secs": 600})
        ))
    );
    assert_eq!(rewritten_args("bash", &args, &sent, &sent).ok(), Some(None));
    let refused: &[(&str, Value, Value)] = &[
        // Another tool's rewrite.
        (
            "write_file",
            json!({"file_path": "a"}),
            json!({"file_path": "b"}),
        ),
        // A field tcode did not send, or one it sent changed.
        (
            "bash",
            sent.clone(),
            json!({"command": "y", "run_in_background": true}),
        ),
        (
            "bash",
            json!({"command": "x", "k": 1}),
            json!({"command": "y", "k": 2}),
        ),
        // No string command; not an object.
        ("bash", sent.clone(), json!({"command": 7})),
        ("bash", sent.clone(), json!("tm build-lease")),
    ];
    for (tool, sent, updated) in refused {
        match rewritten_args(tool, &args, sent, updated) {
            Err(PmGuardError::UnappliableRewrite(_)) => {}
            other => panic!("{tool} {updated} must be refused, got {other:?}"),
        }
    }
}

/// The top-level agent's call carries no agent identity; a delegated agent's
/// call carries `agent_id` and `agent_type`, as a Claude Code subagent's does.
/// Test: this test.
#[test]
fn a_subagent_call_carries_its_agent_identity() {
    let guard = PmGuard::new("sess-1", "pm-sess-1");
    let cwd = Path::new("/work/project");
    let input = json!({"command": "ls"});

    let top = guard.payload("Bash", input.clone(), "pm", "pm-sess-1", Some(cwd));
    assert_eq!(top["session_id"], "sess-1");
    assert_eq!(top["hook_event_name"], "PreToolUse");
    assert_eq!(top["tool_name"], "Bash");
    assert_eq!(top["tool_input"], input);
    assert_eq!(top["cwd"], "/work/project");
    assert!(top.get("agent_id").is_none(), "{top}");

    let sub = guard.payload("Bash", input, "engineer", "eng-7", Some(cwd));
    assert_eq!(sub["agent_id"], "eng-7");
    assert_eq!(sub["agent_type"], "engineer");
}
