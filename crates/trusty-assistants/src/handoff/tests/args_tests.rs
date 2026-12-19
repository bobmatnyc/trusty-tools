//! `ta handoff` argument parsing (#11650 item 1).

use super::super::cancel::{CancelArgs, parse_cancel_args};
use super::super::{HandoffArgs, HandoffError, Target, parse_args};

fn words(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|p| p.to_string()).collect()
}

/// Why: item 1 — the target is always explicit; a missing or unknown one is
/// a clear error, never a default.
/// Test: itself.
#[test]
fn the_target_is_required_and_checked() {
    let err = parse_args(&words(&["izzie", "do", "it"])).expect_err("no --to");
    assert!(matches!(err, HandoffError::NoTarget), "{err:?}");
    assert!(err.to_string().contains("no default target"), "{err}");

    let err = parse_args(&words(&["izzie", "--to", "tx", "do"])).expect_err("bad --to");
    assert!(
        matches!(&err, HandoffError::UnknownTarget(t) if t == "tx"),
        "{err:?}"
    );
    assert!(
        err.to_string()
            .contains("expected `tm`, `tc` or `architect`"),
        "{err}"
    );
    // #12453 M22: the Architect takes only an approved proposal.
    let err = parse_args(&words(&["izzie", "--to", "architect", "do"])).expect_err("architect");
    assert!(
        matches!(err, HandoffError::ArchitectNeedsProposal),
        "{err:?}"
    );

    let err = parse_args(&words(&["izzie", "--to"])).expect_err("dangling --to");
    assert!(matches!(err, HandoffError::MissingValue("--to")), "{err:?}");
    assert!(matches!(parse_args(&[]), Err(HandoffError::Usage)));

    assert_eq!(
        parse_args(&words(&["izzie", "--to", "tm", "do", "it"])).expect("tm"),
        HandoffArgs {
            instance: "izzie".into(),
            target: Target::Tm,
            key: None,
            task: "do it".into(),
        }
    );
    let tc = parse_args(&words(&["izzie", "--key=k1", "--to=tc", "x"])).expect("tc");
    assert_eq!((tc.target, tc.key.as_deref()), (Target::Tc, Some("k1")));
}

/// Why: item 1 — the task text is passed through, never interpreted; flag
/// spellings inside it stay task text.
/// Test: itself.
#[test]
fn task_words_after_the_flags_are_kept_verbatim() {
    let args = parse_args(&words(&[
        "izzie",
        "--to",
        "tm",
        "--",
        "--to",
        "tc",
        "  two  spaces\nand a newline \"quoted\"",
    ]))
    .expect("parse");
    assert_eq!(args.target, Target::Tm);
    assert_eq!(args.task, "--to tc   two  spaces\nand a newline \"quoted\"");

    let args = parse_args(&words(&["izzie", "--to", "tc", "fix", "--key", "x"])).expect("parse");
    assert_eq!((args.key, args.task.as_str()), (None, "fix --key x"));
}

/// Why: #13604 — `--help` says every word after `--` is task text, yet a
/// standalone `--status`, `--result`, `--session` or `--resolve` there was
/// refused. After `--` it is task text; before `--` it is still refused, and
/// a `--` taken as the value of `--key` ends no options.
/// Test: itself.
#[test]
fn a_query_word_after_the_terminator_is_task_text() {
    for word in [
        "--status",
        "--result",
        "--session",
        "--resolve",
        "--status=k1",
    ] {
        let parts = [
            "izzie", "--to", "tc", "--key", "k9", "--", "fix", word, "k1",
        ];
        let args = parse_args(&words(&parts)).expect("after `--` it is task text");
        assert_eq!(
            (args.target, args.key.as_deref()),
            (Target::Tc, Some("k9")),
            "{word}"
        );
        assert_eq!(args.task, format!("fix {word} k1"));
    }
    let parts = ["izzie", "--to", "tc", "--key", "--", "--status", "k1"];
    let err = parse_args(&words(&parts)).expect_err("the key value `--` ends no options");
    assert!(
        matches!(&err, HandoffError::MisplacedQuery(w) if w == "--status"),
        "{err:?}"
    );
}

/// Why: #13604 — the refusal named the wrong form for `--session` (it told
/// the user to put it right after the instance) and named no way to send
/// the word as task text. It now names the flag as typed, the form it
/// belongs to, and the `--` route.
/// Test: itself.
#[test]
fn a_misplaced_query_word_names_its_form_and_the_workaround() {
    let refusal = |parts: &[&str]| parse_args(&words(parts)).expect_err("refused").to_string();
    assert_eq!(
        refusal(&["izzie", "--to", "tc", "--status", "k1"]),
        "`--status` must directly follow the instance: ta handoff <instance> \
         --status|--result <key>, --resolve <key> or --cancel <key>; to send it \
         as task text, put it after `--`; nothing was dispatched"
    );
    let session = "`--session` goes after --status or --result: ta handoff <instance> \
                   --status|--result --session <id> --to tm|tc; to send it as task text, \
                   put it after `--`; nothing was dispatched";
    assert_eq!(refusal(&["izzie", "--session", "s1", "--status"]), session);
    assert_eq!(
        refusal(&["izzie", "--to", "tc", "--session", "s1"]),
        session
    );
    let typed = refusal(&["izzie", "--to", "tc", "--session=s1"]);
    assert!(
        typed.starts_with("`--session=s1` goes after --status or --result"),
        "{typed}"
    );
}

/// Why: #13604 review — `--cancel` was missing from the refused words, so
/// `ta handoff izzie --to tc --cancel k1` started a tc run whose task text
/// was `--cancel k1`. A `--cancel` before `--`, after task words or not, is
/// refused like `--status`; after `--` it is task text. A `--cancel` right
/// after the instance never reaches `parse_args`: it parses as a cancel.
/// Test: itself.
#[test]
fn a_misplaced_cancel_is_refused_like_the_other_query_words() {
    for parts in [
        &["izzie", "--to", "tc", "--cancel", "k1"][..],
        &["izzie", "--to", "tc", "fix", "it", "--cancel", "k1"],
        &["izzie", "--cancel=k1", "--to", "tc", "fix"],
    ] {
        let err = parse_args(&words(parts)).expect_err("refused");
        let word = parts
            .iter()
            .find(|w| w.starts_with("--cancel"))
            .expect("word");
        assert!(
            matches!(&err, HandoffError::MisplacedQuery(w) if w == word),
            "{parts:?}: {err:?}"
        );
        assert_eq!(
            err.to_string(),
            format!(
                "`{word}` must directly follow the instance: ta handoff <instance> \
                 --status|--result <key>, --resolve <key> or --cancel <key>; to send it \
                 as task text, put it after `--`; nothing was dispatched"
            )
        );
    }
    let after = parse_args(&words(&[
        "izzie", "--to", "tc", "--", "fix", "--cancel", "k1",
    ]))
    .expect("after `--` it is task text");
    assert_eq!(after.task, "fix --cancel k1");
    // The control: in its own place `--cancel` parses as a cancel.
    assert_eq!(
        parse_cancel_args(&words(&["izzie", "--cancel", "k1"])).expect("cancel"),
        CancelArgs {
            instance: "izzie".into(),
            key: "k1".into(),
        }
    );
}
