//! Tests for [`super`]: the human-prompt predicate (#9389).

use super::*;

#[test]
fn each_non_human_shape_has_its_reason() {
    let cases = [
        ("", SkipReason::SystemInjected),
        (
            "<system-reminder>\nctx\n</system-reminder>",
            SkipReason::SystemInjected,
        ),
        (
            "<task-notification>\n<task-id>a1</task-id>\n</task-notification>\n",
            SkipReason::SystemInjected,
        ),
        (
            "<system-reminder>x</system-reminder>\n<task-notification>y</task-notification>",
            SkipReason::SystemInjected,
        ),
        ("[Masa Architect 08:53Z] merge #12", SkipReason::Relay),
        ("[supervisor 08:5xZ] go on", SkipReason::Relay),
        (
            "<system-reminder>r</system-reminder>\n[Architect 10:00Z] relay",
            SkipReason::Relay,
        ),
        (
            "[poll 08:53Z] 3 new alerts -> /x/a.jsonl",
            SkipReason::PollWake,
        ),
        (
            "<cross-session-message from=\"pm\">\nhi\n</cross-session-message>",
            SkipReason::CrossSession,
        ),
        ("/clear", SkipReason::BareSlashCommand),
        ("  /tm-run  ", SkipReason::BareSlashCommand),
    ];
    for (prompt, want) in cases {
        assert_eq!(skip_reason(prompt), Some(want), "{prompt:?}");
        assert!(!is_human_prompt(prompt), "{prompt:?}");
    }
}

#[test]
fn a_typed_prompt_is_human() {
    for prompt in [
        "please fix the flaky test in tm hook",
        "/tm-run fix the flaky test",
        "<system-reminder>ctx</system-reminder>\nyes, ship it",
        "what does [poll 08:53Z] mean?",
        "ok",
        // #9389 (critic round): an unclosed tag is prose, not an injection.
        "<system-reminder> text is noisy, fix it",
        "<task-notification> lines repeat in the pane",
    ] {
        assert!(is_human_prompt(prompt), "{prompt:?}");
    }
}

#[test]
fn short_non_answers_are_recognised() {
    for short in ["ok", "yes", "go", " go ahead ", "y"] {
        assert!(is_short_non_answer(short), "{short:?}");
    }
    for long in [
        "please go ahead with option two",
        "supercalifragilisticexpialidocious",
    ] {
        assert!(!is_short_non_answer(long), "{long:?}");
    }
}

/// The daemon's relay check reads the moved marker, unchanged.
#[cfg(feature = "daemon")]
#[test]
fn the_daemon_relay_marker_reads_the_shared_pattern() {
    assert_eq!(
        crate::daemon::action_events::message::relay_marker("[Masa Architect 08:53Z] hi"),
        Some("[Masa Architect 08:53Z]".to_string())
    );
}
