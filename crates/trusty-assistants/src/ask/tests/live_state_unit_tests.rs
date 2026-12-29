//! The live-state helpers on their own (#12830).
//!
//! Test: this module IS the test surface.

use super::live_state_tests::as_window_sends;
use crate::ask::live_question::is_live_task_question;
use crate::ask::live_state::{
    READ_RENDER_CAP, ToolCallRecord, Turn, UNVERIFIED, backed, claims, engine_read_for,
    guard_answer, named_read, render_read, tool_call_detail_line,
};

const LIST_TASKS: &str = "mcp__gworkspace__list_tasks";

/// Only a question that names `list_tasks` is a named read (#12830);
/// natural task questions go through `is_live_task_question` (#12850).
#[test]
fn only_a_question_naming_the_tool_is_an_engine_read() {
    let cases: &[(&str, bool)] = &[
        ("Run list_tasks please.", true),
        ("run list_tasks and write the open ones", true),
        (
            "Check my tasks via list_tasks, any new ones above the earlier list?",
            true,
        ),
        ("What is my first open task?", false),
        ("What are my open tasks?", false),
        ("draft an email to my boss", false),
        ("Summarise the document above.", false),
        ("list tasks", false),
    ];
    for (question, read) in cases {
        let named = named_read(question);
        assert_eq!(named.is_some(), *read, "{question:?}: {named:?}");
    }
    assert_eq!(named_read("Run list_tasks.").as_deref(), Some(LIST_TASKS));
}

/// #12850: the trigger table in the `live_question` module doc, row for row.
/// A natural question reads the task connector unnamed; a named one first.
#[test]
fn natural_task_questions_follow_the_trigger_table() {
    let table: &[(&str, bool)] = &[
        ("What is my first open task?", true),
        ("What is on my task list now?", true),
        ("Is the task \"Collect saffron tickets\" still open?", true),
        ("Do I have any overdue to-dos?", true),
        ("How many tasks are still pending?", true),
        ("Show my tasks", true),
        ("Summarise my emails above.", false),
        ("Draft an email to my boss about my open tasks.", false),
        ("What did I say about my tasks earlier?", false),
        ("Add a task to refill the amber spool tomorrow.", false),
        ("Can you create a task in my list for Friday?", false),
        ("What tasks should a project manager do?", false),
        ("How do I split my big task?", false),
        ("Is \"Draft my open task list\" done?", false),
    ];
    for (question, live) in table {
        assert_eq!(is_live_task_question(question), *live, "{question:?}");
        let read = engine_read_for(question);
        assert_eq!(read.is_some(), *live, "{question:?}: {read:?}");
        if *live {
            assert_eq!(read, Some((LIST_TASKS.to_string(), false)), "{question:?}");
        }
    }
    assert_eq!(
        engine_read_for("Run list_tasks."),
        Some((LIST_TASKS.to_string(), true))
    );
}

/// #13031: the advice rows of the `live_question` module doc table, and the
/// which-task row the ruling keeps as a read. An advice or planning question
/// about tasks is no live read; naming `list_tasks` still reads it.
#[test]
fn advice_questions_about_tasks_are_no_live_read() {
    let table: &[(&str, bool)] = &[
        ("How should I prioritise my tasks?", false),
        ("What is the best way to prioritise my tasks?", false),
        ("Any tips for organising my open tasks?", false),
        ("Can you help me plan my tasks for the week?", false),
        ("What is a good strategy for my open tasks?", false),
        // #13031 ruling: a which-task question keeps the forced read.
        ("Which of my open tasks should I do first?", true),
    ];
    for (question, live) in table {
        assert_eq!(is_live_task_question(question), *live, "{question:?}");
        let read = engine_read_for(question);
        let want = live.then(|| (LIST_TASKS.to_string(), false));
        assert_eq!(read, want, "{question:?}");
    }
    assert_eq!(
        engine_read_for("Run list_tasks; what is the best order for them?"),
        Some((LIST_TASKS.to_string(), true))
    );
}

/// REGRESSION (#12850, web chat): the text the chat server adds changes no
/// engine-read decision, neither blocking a read nor starting one.
#[test]
fn the_text_the_chat_server_adds_never_changes_the_engine_read() {
    let table: &[(&str, bool)] = &[
        ("What is my first open task?", true),
        ("What is on my task list now?", true),
        ("Is the task \"Collect saffron tickets\" still open?", true),
        ("How many tasks are still pending?", true),
        ("Run list_tasks.", true),
        ("Can you reply to my boss about my open tasks?", false),
        ("Please write my boss a note on my open tasks.", false),
        ("Draft an email to my boss about my open tasks.", false),
        ("What did I say about my tasks earlier?", false),
        ("What is a good strategy for my open tasks?", false),
        ("What tasks should a project manager do?", false),
        ("What is the weather now?", false),
        ("What is on \"my task list", false),
    ];
    for (typed, read) in table {
        let alone = engine_read_for(typed);
        assert_eq!(alone.is_some(), *read, "{typed:?}: {alone:?}");
        assert_eq!(engine_read_for(&as_window_sends(typed)), alone, "{typed:?}");
    }
}

/// #12850: only the server's exact text, once and at the very end, is left
/// out of the decision. Text the owner types that resembles it, repeats it
/// or surrounds it still counts, so it cannot hide a request to reply.
#[test]
fn text_that_looks_like_the_servers_addition_does_not_lift_the_veto() {
    let typed = [
        "What is my first open task? (Thread naming, not part of the question: end your \
         reply with one last line.)"
            .to_string(),
        as_window_sends("What is my first open task?"),
        format!(
            "{} Reply to my boss.",
            as_window_sends("What is my first open task?")
        ),
        as_window_sends("Can you reply to my boss about my open tasks?"),
    ];
    for typed in &typed {
        let read = engine_read_for(&as_window_sends(typed));
        assert_eq!(read, None, "sent by the chat server: {typed:?}");
    }
    // Through `ta ask`, which adds nothing: the exact copy at the end is left
    // out (`typed[1]`), and every other word still counts.
    for typed in [&typed[0], &typed[2], &typed[3]] {
        assert_eq!(engine_read_for(typed), None, "as typed: {typed:?}");
    }
}

/// REGRESSION (#12850): a replaced answer is the read alone; its thread-name
/// line goes with it, whatever it says. An answer that uses the read is
/// returned as it is, name line included.
#[test]
fn a_replaced_answer_leaves_nothing_behind_its_name_line_included() {
    let turn = Turn {
        engine_read: Some(LIST_TASKS.to_string()),
        calls: vec![ToolCallRecord {
            name: LIST_TASKS.into(),
            server: "gworkspace".into(),
            ok: true,
            text: "{\"tasks\":[{\"id\":\"t-731\"}]}".into(),
        }],
        ..Turn::default()
    };
    let read = render_read(LIST_TASKS, &turn.calls[0].text);
    let guarded = |answer: &str| guard_answer(answer, &turn, "", "");
    for name in [
        "Return exhibit badge",
        "P14 return exhibit badge",
        "Three overdue tasks",
        "Task t-940",
        "Task check",
    ] {
        let answer = format!("Pay rent is next.\n\nthread-name: {name}");
        assert_eq!(guarded(&answer), read, "{name:?}");
    }
    assert_eq!(guarded("Pay rent is next."), read);
    let used = "The next task is t-731.\n\nthread-name: Task check";
    assert_eq!(guarded(used), used);
}

/// A rendered engine read names the tool and quotes at most
/// [`READ_RENDER_CAP`] characters of the result.
#[test]
fn a_rendered_read_is_capped() {
    let long = "x".repeat(READ_RENDER_CAP + 50);
    let rendered = render_read(LIST_TASKS, &long);
    assert!(
        rendered.starts_with("`list_tasks` returned just now:"),
        "{rendered}"
    );
    assert_eq!(rendered.matches('x').count(), READ_RENDER_CAP);
    assert!(rendered.ends_with('…'));
    let short = render_read(LIST_TASKS, "{\"tasks\":[]}");
    assert!(short.ends_with("{\"tasks\":[]}"), "{short}");
}

/// Claims are found at their own spans: labelled ids and titles, id-shaped
/// tokens, list heads and opaque ids; not times, not "ID is unknown", not
/// anything inside fenced code. Backing is whole-token, so `t-73` is not
/// backed by `t-731`.
#[test]
fn claims_are_found_at_their_spans_outside_code() {
    let cases: &[(&str, &[&str])] = &[
        ("Meet at 10am today.", &[]),
        ("The ID is unknown and the title is not set.", &[]),
        ("Its ID is \"ab12\".", &["ab12"]),
        ("ID: `t-7`, title \"Pay rent\"", &["t-7", "Pay rent"]),
        (
            "Open:\n- P14 return badge\n1. t-940 Pay rent",
            &["P14", "t-940"],
        ),
        (
            "Token aGVsbG8gd29ybGQgMTIzNDU2 here.",
            &["aGVsbG8gd29ybGQgMTIzNDU2"],
        ),
        ("```\nID is t-9\n```", &[]),
    ];
    for (answer, want) in cases {
        let got: Vec<&str> = claims(answer).into_iter().map(|s| &answer[s]).collect();
        assert_eq!(got, *want, "claims of {answer:?}");
    }
    assert!(backed("t-731", "{\"id\":\"t-731\"}"));
    assert!(!backed("t-73", "{\"id\":\"t-731\"}"));

    let failed = ToolCallRecord {
        name: LIST_TASKS.into(),
        server: "gworkspace".into(),
        ok: false,
        text: "error: t-5 not found".into(),
    };
    let read = ToolCallRecord {
        ok: true,
        text: "{\"tasks\":[]}".into(),
        ..failed.clone()
    };
    let turn = Turn {
        calls: vec![failed, read],
        ..Turn::default()
    };
    let guarded = guard_answer("Its ID is t-5.", &turn, "", "");
    assert!(
        guarded.starts_with(&format!("Its ID is {UNVERIFIED}.")),
        "a failed call backs nothing: {guarded}"
    );
}

/// #13773: only a detail-logged tool gets a detail line; arguments only on
/// success, and a multi-line result is flattened to one line.
#[test]
fn only_a_detail_logged_tool_gets_a_detail_line() {
    let args = serde_json::json!({"candidate": {"start": "a", "end": "b"}});
    assert_eq!(tool_call_detail_line(LIST_TASKS, &args, true, "{}"), None);
    assert_eq!(tool_call_detail_line("send_email", &args, true, "{}"), None);
    assert_eq!(
        tool_call_detail_line("time_overlap", &args, true, "{\"x\":1}\nmore").as_deref(),
        Some(
            "ask: tool call detail name=time_overlap args={\"candidate\":{\"end\":\"b\",\"start\":\"a\"}} result={\"x\":1} more"
        )
    );
    assert_eq!(
        tool_call_detail_line("time_overlap", &args, false, "time_overlap: refused").as_deref(),
        Some("ask: tool call detail name=time_overlap result=time_overlap: refused")
    );
}
