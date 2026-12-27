//! Pure half of the #11674 round trip: grammar, verdict, ledger line, block.

use super::*;

fn bound(task: Option<&str>) -> StopBinding {
    StopBinding {
        delegation_found: true,
        tool_use_id: Some("toolu_1".into()),
        ledger_task: task.map(str::to_owned),
    }
}

fn judge(binding: Option<&StopBinding>, msg: Option<&str>) -> RoundtripEvent {
    classify(
        binding,
        Some("aid_1"),
        msg,
        "2026-11-23T00:00:00Z".into(),
        "tm-x",
    )
}

#[test]
fn subagent_task_roundtrip_dispatch_grammar() {
    assert_eq!(
        dispatch_task("Task: rv-T0c@1123\nbody").as_deref(),
        Some("rv-T0c@1123")
    );
    assert_eq!(
        dispatch_task("  Task: ti-T03@1123 | x").as_deref(),
        Some("ti-T03@1123")
    );
    assert_eq!(dispatch_task("Task: ti-G01@1123"), None, "goal id");
    assert_eq!(dispatch_task("Task: #11674"), None, "issue number");
    assert_eq!(dispatch_task("Task: T93"), None, "dashboard id");
    assert_eq!(
        dispatch_task("see (Task: ti-T03@1123)"),
        None,
        "not a header line"
    );
    assert_eq!(
        dispatch_task("Task: a27bb9016b9bde7ed@1123"),
        None,
        "agent id"
    );
    assert_eq!(
        dispatch_task("Task: ti-G01@1123\nTask: ti-T05@1123").as_deref(),
        Some("ti-T05@1123")
    );
}

// #14486: an unstamped id binds, and binds as written.
#[test]
fn subagent_task_roundtrip_unstamped_dispatch_binds() {
    for prompt in [
        "Task: zz-T0x",
        "Goal: zz-G00\n  Task: zz-T0x\nFix it.",
        "Task: zz-T0x | rung 3",
        "Task: zz-T0x fix the parser",
        "Task: zz-T0x.",
        "```\ncargo check\n```\nTask: zz-T0x",
    ] {
        assert_eq!(dispatch_task(prompt).as_deref(), Some("zz-T0x"), "{prompt}");
    }
}

// #14486: a later line that quotes another task never takes the header's place.
#[test]
fn subagent_task_roundtrip_a_later_line_with_another_id_never_replaces_the_header() {
    for rest in [
        "Task: zz-T0y@0101",
        "Task: zz-T0y@0101. From the relay: ready.",
        "```\nTask: zz-T0y@0101\n```",
        "Task: zz-T0y@0101\nTask: zz-T0w@0102",
    ] {
        let prompt = format!("Task: zz-T0x\nFix it.\n{rest}");
        let task = dispatch_task(&prompt);
        assert_eq!(task.as_deref(), Some("zz-T0x"), "{prompt}");
        let ok = judge(
            Some(&bound(task.as_deref())),
            Some("Task: zz-T0x | done: r"),
        );
        assert_eq!(ok.outcome, Outcome::Ok, "{prompt}");
    }
    // The header's own stamp still counts after a line with another id.
    assert_eq!(
        dispatch_task("Task: zz-T0x\nTask: zz-T0y@0101\nTask: zz-T0x@0102").as_deref(),
        Some("zz-T0x@0102")
    );
}

// #14486: a stamped line wins over an unstamped one that names the same id.
#[test]
fn subagent_task_roundtrip_a_stamped_line_wins_over_an_unstamped_one() {
    for prompt in [
        "Task: zz-T0x\nTask: zz-T0x@0101",
        "Task: zz-T0x@0101\nTask: zz-T0x",
        "Task: zz-T0x\n```\nTask: zz-T0x@0101\n```",
    ] {
        assert_eq!(
            dispatch_task(prompt).as_deref(),
            Some("zz-T0x@0101"),
            "{prompt}"
        );
    }
}

// #14486: the guard passes a prompt exactly when the binder binds it, and text
// that only looks like an id does neither.
#[test]
fn subagent_task_roundtrip_guard_and_binder_agree() {
    use crate::core::task_ref::dispatch_has_task;
    for prompt in [
        "Task: zz-T0x",
        "Task: zz-T0x@0101",
        "Task: zz-T0x@0101, then report",
        "```\nTask: zz-T0x@0101\n```",
    ] {
        assert!(dispatch_task(prompt).is_some(), "binder: {prompt}");
        assert!(dispatch_has_task(prompt), "guard: {prompt}");
    }
    for prompt in [
        "Task: zz-T0x/notes.md",
        "Task: zz-T0x.md",
        "Task: zz-T0x-parser",
        "Task: zz-T0x@01",
        "Task: zz-T0x@01012",
        "Task: zz-T0l",
        "Task: fix zz-T0x",
        "Fix it. Task: zz-T0x",
        "- Task: zz-T0x",
        "`Task: zz-T0x`",
        "```\nTask: zz-T0x\n```",
        "~~~text\nTask: zz-T0x\n~~~\nFix it.",
        "Example:\n\n    Task: zz-T0x\n",
        "\tTask: zz-T0x",
        "",
    ] {
        assert_eq!(dispatch_task(prompt), None, "binder: {prompt}");
        assert!(!dispatch_has_task(prompt), "guard: {prompt}");
    }
}

// #14486: an unstamped binding is matched on the id; the event keeps the text.
#[test]
fn subagent_task_roundtrip_unstamped_binding_accepts_both_handbacks() {
    let b = bound(Some("zz-T0x"));
    for tag in ["zz-T0x", "zz-T0x@0101"] {
        let ok = judge(Some(&b), Some(&format!("r\nTask: {tag} | done: r")));
        assert_eq!(
            (ok.outcome, ok.returned.as_deref()),
            (Outcome::Ok, Some(tag))
        );
        assert_eq!(ok.bound.as_deref(), Some("zz-T0x"));
        assert_eq!(ok.error, None);
        assert!(!wants_block(&ok, false), "{tag}");
    }
    for tag in ["zz-T0y", "zz-T0y@0101", "yy-T0x"] {
        let other = judge(Some(&b), Some(&format!("Task: {tag} | done: r")));
        assert_eq!(
            (other.outcome, other.returned.as_deref()),
            (Outcome::Mismatch, Some(tag))
        );
        assert!(wants_block(&other, false), "{tag}");
    }
    for text in ["all done", "Task: zz-T0x", "Task: zz-T0x@01 | done: r"] {
        let missing = judge(Some(&b), Some(text));
        assert_eq!(missing.outcome, Outcome::Missing, "{text}");
        assert!(wants_block(&missing, false), "{text}");
        assert!(!wants_block(&missing, true), "{text}");
    }
}

// #14486: only an unstamped binding relaxes the stamp.
#[test]
fn subagent_task_roundtrip_stamped_binding_still_needs_the_stamp() {
    let bare = Some("Task: zz-T0x | done: r");
    let stamped = judge(Some(&bound(Some("zz-T0x@0101"))), bare);
    assert_eq!(
        (stamped.outcome, stamped.returned),
        (Outcome::Missing, None)
    );
    assert!(stamped.error.is_some_and(|e| e.contains("malformed")));
    let unbound = judge(Some(&bound(None)), bare);
    assert_eq!(
        (unbound.outcome, unbound.returned),
        (Outcome::Unbound, None)
    );
}

#[test]
fn subagent_task_roundtrip_pulse_grammar() {
    assert_eq!(
        pulse_task("x\nTask: rv-T0c@1123 | done: built it\n\n"),
        Pulse::Tagged("rv-T0c@1123".into())
    );
    assert_eq!(pulse_task("Task: rv-T0c@1123"), Pulse::Malformed, "no done");
    assert_eq!(
        pulse_task("Task: rv-T0c | done: x"),
        Pulse::Malformed,
        "no stamp"
    );
    assert_eq!(
        pulse_task("Task: rv-T0c@1123 | done: x\ntrailing prose"),
        Pulse::Absent,
        "not the last line"
    );
    assert_eq!(pulse_task(""), Pulse::Absent);
}

#[test]
fn subagent_task_roundtrip_cases() {
    let b = bound(Some("ti-T03@1123"));
    let ok = judge(Some(&b), Some("r\nTask: ti-T03@1123 | done: r"));
    assert_eq!(
        (ok.outcome, ok.returned.as_deref()),
        (Outcome::Ok, Some("ti-T03@1123"))
    );
    assert_eq!(ok.error, None);
    let missing = judge(Some(&b), Some("## Result\nall done"));
    assert_eq!(missing.outcome, Outcome::Missing);
    let mismatch = judge(Some(&b), Some("Task: ts-T07@1123 | done: r"));
    assert_eq!(
        (mismatch.outcome, mismatch.returned.as_deref()),
        (Outcome::Mismatch, Some("ts-T07@1123"))
    );
    let stamp = judge(Some(&b), Some("Task: ti-T03@1122 | done: r"));
    assert_eq!(
        stamp.outcome,
        Outcome::Mismatch,
        "a different stamp is another tag"
    );
    let unbound = judge(Some(&bound(None)), Some("Task: ti-T03@1123 | done: r"));
    assert_eq!(unbound.outcome, Outcome::Unbound);
    assert_eq!(unbound.bound, None);
}

#[test]
fn subagent_task_roundtrip_error_arms_never_record_ok() {
    // Fail-open check: every lookup/parse failure arm yields a non-ok verdict.
    let good = Some("Task: ti-T03@1123 | done: r");
    let no_daemon = judge(None, good);
    assert_eq!(no_daemon.outcome, Outcome::Unbound);
    assert!(no_daemon.error.is_some());
    let not_found = StopBinding {
        delegation_found: false,
        tool_use_id: None,
        ledger_task: Some("ti-T03@1123".into()),
    };
    let nf = judge(Some(&not_found), good);
    assert_eq!(
        nf.outcome,
        Outcome::Unbound,
        "a binding without a match is not trusted"
    );
    let b = bound(Some("ti-T03@1123"));
    let no_msg = judge(Some(&b), None);
    assert_eq!(no_msg.outcome, Outcome::Missing);
    assert!(no_msg.error.is_some());
    let bad = judge(Some(&b), Some("Task: ti-T03@1123 done r"));
    assert_eq!(bad.outcome, Outcome::Missing);
    assert!(
        bad.error
            .as_deref()
            .is_some_and(|e| e.contains("malformed"))
    );
}

#[test]
fn subagent_task_roundtrip_block_is_claimed_once() {
    let dir = tempfile::tempdir().expect("tempdir");
    let b = bound(Some("ti-T03@1123"));
    let missing = judge(Some(&b), Some("no tag"));
    assert!(wants_block(&missing, false));
    assert!(
        !wants_block(&missing, true),
        "stop_hook_active never blocks again"
    );
    assert!(
        !wants_block(&judge(Some(&bound(None)), Some("x")), false),
        "unbound never blocks"
    );
    assert!(claim_block_once(dir.path(), "toolu_1"));
    assert!(
        !claim_block_once(dir.path(), "toolu_1"),
        "second claim refused"
    );
    assert!(
        !claim_block_once(dir.path(), "../evil"),
        "unsafe key refused"
    );
    let mut blocked = missing.clone();
    blocked.blocked = true;
    let out = hook_output(&blocked);
    assert_eq!(out["decision"], "block");
    assert!(
        out["reason"]
            .as_str()
            .is_some_and(|r| r.contains("Task: ti-T03@1123 | done:"))
    );
    assert!(hook_output(&missing).get("decision").is_none());
}

#[test]
fn subagent_task_roundtrip_ledger_line_is_a_datg_notice() {
    let dir = tempfile::tempdir().expect("tempdir");
    let log = dir.path().join("log.jsonl");
    let ev = judge(Some(&bound(Some("ti-T03@1123"))), Some("none"));
    assert!(
        append_ledger_event(&log, &ev).is_err(),
        "no log file, no write"
    );
    std::fs::write(&log, "").expect("seed");
    append_ledger_event(&log, &ev).expect("append");
    let text = std::fs::read_to_string(&log).expect("read");
    let line: Value = serde_json::from_str(text.trim_end()).expect("json");
    assert_eq!(line["kind"], LEDGER_EVENT_KIND);
    assert_eq!(line["outcome"], "missing");
    assert_eq!(line["bound"], "ti-T03@1123");
    assert_eq!(line["tool_use_id"], "toolu_1");
    assert_eq!(line["agent_id"], "aid_1");
    assert!(line["returned"].is_null());
}
