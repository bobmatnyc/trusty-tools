//! The live-state helpers on their own (#12830).
//!
//! Test: this module IS the test surface.

use crate::ask::live_state::{
    ToolCallRecord, Turn, UNVERIFIED, backed, claims, guard_answer, wanted_tools,
};

const LIST_TASKS: &str = "mcp__gworkspace__list_tasks";

/// A topic word needs a state cue; naming the tool is enough on its own; an
/// ordinary question, a recap or a drafting request wants nothing.
#[test]
fn only_a_live_state_question_wants_a_connector() {
    let cases: &[(&str, bool)] = &[
        ("What are my open tasks?", true),
        ("Run list_tasks please.", true),
        ("Anything unread in my inbox?", true),
        ("Review this task list one at a time: P14, P15.", false),
        ("What is the title of the book I mentioned?", false),
        ("Summarise the document above.", false),
        // #12830 review: recaps and drafts are not live-state questions.
        ("summarise my emails above", false),
        ("draft an email to my boss", false),
        ("help me write my task description", false),
        ("what task did we finish earlier, now that you know?", false),
        ("Draft a reply about my open tasks.", false),
        // #12830 review: a named tool beats the recap/draft veto; a topic and
        // cue with a veto word stay not live, by design.
        ("run list_tasks and write the open ones", true),
        ("which tasks are open that I wrote earlier", false),
    ];
    for (question, live) in cases {
        let wanted = wanted_tools(question);
        assert_eq!(!wanted.is_empty(), *live, "{question:?}: {wanted:?}");
    }
    assert_eq!(wanted_tools("What are my open tasks?"), [LIST_TASKS]);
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
