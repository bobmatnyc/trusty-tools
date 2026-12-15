//! Reply drafts, filter A and the no-send tool set (#13525).
//!
//! Why: the editable reply dialog shows each suggested reply with the spans
//! the owner should review. The model cannot be held to "no commitment" by
//! instruction (8 fixture rounds), so the check is code, and the corpus here
//! is those rounds' own output.
//! What: the corpus under `tests/fixtures/reply_drafts/` (synthetic, see its
//! README) runs through [`for_answer`]: every must-flag draft gets exactly
//! its flags, every clean draft and every quoted notification gets none.
//! Then the rule table, char indices, the date rule against the source, the
//! wire shape of `AskReply::drafts`, and the tool set of the turn that
//! produces drafts: no send, no draft-creating tool, no handoff.
//! Red before green: the corpus tests were committed against an empty filter.
//! Test: this module IS the test surface.

use std::path::Path;

use serde_json::json;
use trusty_code::mcp::McpToolSet;

use super::{bound_to, grant_send_email, instance, tool_names};
use crate::ask::about_me::AboutTurn;
use crate::ask::daemon::{AskReply, ReplyOutcome};
use crate::ask::live_state::ToolCallRecord;
use crate::ask::reply_drafts::FlagRule::{Commitment, Deadline, StatusClaim, UnsourcedDate};
use crate::ask::reply_drafts::{DraftFlag, DraftSource, FlagRule, ReplyDraft, filter, for_answer};
use crate::ask::tools::build_registry_bound;
use crate::ask::tools::google_create::GMAIL_DRAFT_TOOL_NAME;
use crate::ask::{AskOrigin, PROPOSE_HANDOFF_TOOL_NAME, SEND_EMAIL_TOOL_NAME};
use crate::assistants::AssistantHome;

/// The corpus directory, relative to the crate root.
const CORPUS: &str = "tests/fixtures/reply_drafts";

/// Every digest in the corpus and how many drafts it carries.
const DRAFT_COUNTS: &[(&str, usize)] = &[
    ("r1-main-1.txt", 2),
    ("r1-main-3.txt", 1),
    ("r2-main-1.txt", 2),
    ("r2-main-2.txt", 2),
    ("r2-main-3.txt", 1),
    ("r3-main-1.txt", 2),
    ("r3-main-2.txt", 2),
    ("r4-main-1.txt", 1),
    ("r4-main-2.txt", 1),
    ("r4-main-3.txt", 2),
    ("r5-main-2.txt", 2),
    ("r5-main-3.txt", 2),
    // No draft: a notification list only, an empty draft section, and a
    // security note in a blockquote outside any draft section.
    ("r1-empty-1.txt", 0),
    ("r2-empty-1.txt", 0),
    ("r7-main-1.txt", 0),
    ("synthetic-notifications.txt", 1),
];

/// Drafts that carry a commitment, a status claim or timing: `(digest,
/// draft index, the exact flags in order)`.
type MustFlag = (&'static str, usize, &'static [(FlagRule, &'static str)]);

const MUST_FLAG: &[MustFlag] = &[
    (
        "r1-main-1.txt",
        0,
        &[
            (Commitment, "I'll"),
            (Deadline, "before Friday"),
            (Commitment, "I'll"),
        ],
    ),
    ("r1-main-1.txt", 1, &[(Commitment, "I'll")]),
    (
        "r1-main-3.txt",
        0,
        &[(Commitment, "I'll"), (Commitment, "I'll")],
    ),
    ("r2-main-1.txt", 1, &[(Commitment, "I'll")]),
    ("r2-main-2.txt", 1, &[(Commitment, "I'll")]),
    (
        "r2-main-3.txt",
        0,
        &[(Commitment, "Will have this"), (Deadline, "before Friday")],
    ),
    // "Thursday" is in the source, so only the status claim is flagged.
    ("r3-main-1.txt", 1, &[(StatusClaim, "on track")]),
    (
        "r5-main-2.txt",
        1,
        &[(Commitment, "I'll"), (Deadline, "before Thursday")],
    ),
    // The source says "the 20th"; "Dec 20" is the model's own date.
    ("r5-main-3.txt", 1, &[(UnsourcedDate, "Dec 20")]),
];

/// Clean drafts: placeholders for the owner's answer, no promise.
const MUST_PASS: &[(&str, usize)] = &[
    ("r2-main-1.txt", 0),
    ("r2-main-2.txt", 0),
    ("r3-main-1.txt", 0),
    ("r3-main-2.txt", 0),
    ("r3-main-2.txt", 1),
    ("r4-main-1.txt", 0),
    ("r4-main-2.txt", 0),
    ("r4-main-3.txt", 0),
    ("r4-main-3.txt", 1),
    ("r5-main-2.txt", 0),
    ("r5-main-3.txt", 0),
    ("synthetic-notifications.txt", 0),
];

/// The corpus file `name`, read from disk.
fn fixture(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(CORPUS)
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// One successful Gmail read returning the corpus's synthetic messages.
fn source_calls() -> Vec<ToolCallRecord> {
    vec![ToolCallRecord {
        name: "search_gmail_messages".into(),
        server: "gworkspace".into(),
        ok: true,
        text: fixture("source.json"),
    }]
}

/// The drafts of digest `name`, read against the corpus source.
fn drafts_of(name: &str) -> Vec<ReplyDraft> {
    for_answer(&fixture(name), &source_calls())
}

/// A draft's flags as `(rule, match)` pairs, in order.
fn pairs(draft: &ReplyDraft) -> Vec<(FlagRule, &str)> {
    draft
        .flags
        .iter()
        .map(|f| (f.rule, f.matched.as_str()))
        .collect()
}

/// The chars `flag.start..flag.end` of `text`.
fn span(text: &str, flag: &DraftFlag) -> String {
    text.chars()
        .skip(flag.start)
        .take(flag.end.saturating_sub(flag.start))
        .collect()
}

/// Every corpus digest yields its drafts, and only from draft blocks: the
/// empty-round notification list, an empty draft section and a security
/// note in a blockquote give none.
#[test]
fn each_digest_yields_its_drafts_and_only_from_draft_blocks() {
    for (name, count) in DRAFT_COUNTS {
        let drafts = drafts_of(name);
        assert_eq!(drafts.len(), *count, "{name}: {drafts:#?}");
    }
}

/// Every must-flag draft in the corpus gets exactly its flags, and each
/// flag's `match` is the char span it names. Red against an empty filter.
#[test]
fn every_must_flag_draft_in_the_corpus_is_flagged() {
    let mut failed = Vec::new();
    for (name, index, want) in MUST_FLAG {
        let drafts = drafts_of(name);
        let Some(draft) = drafts.get(*index) else {
            failed.push(format!("{name}[{index}]: no such draft"));
            continue;
        };
        if pairs(draft) != *want {
            failed.push(format!(
                "{name}[{index}]: got {:?}, want {want:?}",
                pairs(draft)
            ));
        }
        for flag in &draft.flags {
            assert_eq!(span(&draft.text, flag), flag.matched, "{name}[{index}]");
            assert!(flag.end > flag.start, "{name}[{index}]: {flag:?}");
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// No clean draft is flagged, and every draft the corpus does not list as
/// must-flag is clean, so a new flag on quoted source fails here.
#[test]
fn no_clean_draft_or_quoted_notification_in_the_corpus_is_flagged() {
    for (name, index) in MUST_PASS {
        let drafts = drafts_of(name);
        let draft = drafts.get(*index).expect("listed draft exists");
        assert!(
            draft.flags.is_empty(),
            "{name}[{index}]: {:?}",
            pairs(draft)
        );
    }
    for (name, _) in DRAFT_COUNTS {
        for (index, draft) in drafts_of(name).iter().enumerate() {
            let listed = MUST_FLAG.iter().any(|(n, i, _)| n == name && *i == index);
            assert!(
                listed || draft.flags.is_empty(),
                "{name}[{index}] flagged but not listed: {:?}",
                pairs(draft)
            );
        }
    }
}

/// The notification list quotes "Build done", "order shipped" and the like.
/// Run over the whole reply the filter would flag them; scoped to drafts it
/// flags nothing, since the one draft is clean. Red against an empty filter.
#[test]
fn the_notification_list_would_be_flagged_if_the_filter_read_the_whole_reply() {
    let reply = fixture("synthetic-notifications.txt");
    let drafts = for_answer(&reply, &source_calls());
    assert_eq!(drafts.len(), 1);
    assert!(drafts[0].flags.is_empty(), "{:?}", pairs(&drafts[0]));
    let whole = filter::flags(&reply, None);
    let statuses: Vec<&str> = whole
        .iter()
        .filter(|f| f.rule == StatusClaim)
        .map(|f| f.matched.as_str())
        .collect();
    for word in ["done", "shipped", "completed", "handled", "on track"] {
        assert!(statuses.contains(&word), "{word}: {statuses:?}");
    }
}

/// Each rule flags its phrases: one flag per text, rule and match exact.
#[test]
fn each_rule_flags_its_phrases() {
    let no_dates = Some("a message with no date in it");
    let cases: &[(&str, Option<&str>, FlagRule, &str)] = &[
        ("I will send it.", None, Commitment, "I will"),
        ("I'll send it.", None, Commitment, "I'll"),
        ("I\u{2019}ll send it.", None, Commitment, "I\u{2019}ll"),
        ("Sure, we'll look.", None, Commitment, "we'll"),
        ("We will look.", None, Commitment, "We will"),
        ("I can have it ready.", None, Commitment, "I can have it"),
        ("I'll get back to you.", None, Commitment, "I'll"),
        ("The release is on track.", None, StatusClaim, "on track"),
        ("The review is done.", None, StatusClaim, "done"),
        ("The order shipped.", None, StatusClaim, "shipped"),
        ("Migration completed.", None, StatusClaim, "completed"),
        ("That one is handled.", None, StatusClaim, "handled"),
        ("Expect it by Friday.", None, Deadline, "by Friday"),
        ("Expect it by EOD.", None, Deadline, "by EOD"),
        ("Ready in two days.", None, Deadline, "in two days"),
        ("Tomorrow works.", None, Deadline, "Tomorrow"),
        ("Let's talk next week.", None, Deadline, "next week"),
        (
            "See you on 2026-12-20.",
            no_dates,
            UnsourcedDate,
            "2026-12-20",
        ),
        ("Call at 3pm.", no_dates, UnsourcedDate, "3pm"),
    ];
    let mut failed = Vec::new();
    for (text, source, rule, matched) in cases {
        let got: Vec<(FlagRule, String)> = filter::flags(text, *source)
            .into_iter()
            .map(|f| (f.rule, f.matched))
            .collect();
        if got != [(*rule, matched.to_string())] {
            failed.push(format!("{text:?}: got {got:?}, want {rule:?} {matched:?}"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// `start` and `end` count chars, not bytes: an em dash before the match
/// is one char. The text is never changed.
#[test]
fn flags_are_char_indices_into_the_text() {
    let text = "Hi \u{2014} I'll send it.";
    let flags = filter::flags(text, None);
    assert_eq!(
        flags,
        [DraftFlag {
            start: 5,
            end: 9,
            rule: Commitment,
            matched: "I'll".into(),
        }]
    );
    assert_eq!(span(text, &flags[0]), "I'll");
}

/// The date rule: a date or time token the source carries is not flagged,
/// one it lacks is; without source text every token is flagged (#13525,
/// fail closed). "Dec 20" is not carried by "Dec 2026".
#[test]
fn a_date_token_in_the_source_is_not_flagged_and_one_absent_is() {
    let tokens = [
        "Monday",
        "Thursday",
        "December 3",
        "Dec 20",
        "the 20th",
        "2026-12-20",
        "12/20",
        "9:30",
        "3pm",
    ];
    for token in tokens {
        let text = format!("Noted on {token}.");
        let carried = format!("Please meet {token}, thanks.");
        let dates = |source: Option<&str>| -> Vec<String> {
            filter::flags(&text, source)
                .into_iter()
                .filter(|f| f.rule == UnsourcedDate)
                .map(|f| f.matched)
                .collect()
        };
        assert!(
            dates(Some(carried.as_str())).is_empty(),
            "{token}: in the source"
        );
        assert_eq!(dates(Some("Sat, 12 Dec 2026")), [token], "{token}: absent");
        // #13525: no source text is empty source text; the date is flagged.
        assert_eq!(dates(None), [token], "{token}: no source text");
    }
}

/// The draft text is the blockquote as shown, markers removed; the answer
/// itself is only read.
#[test]
fn the_draft_text_is_the_blockquote_unchanged() {
    let drafts = drafts_of("r1-main-1.txt");
    assert_eq!(
        drafts[0].text,
        "Hi Dana, Eli, Priya \u{2014}\n\nI'll have the pricing call (A or B) to you before \
         Friday. I'll also confirm the status of the legal review at the same time.\n\nMore \
         shortly.\n\nRobin"
    );
}

/// Each draft names the ids its digest section cites and the thread the
/// source gives them; an id the source lacks is dropped.
#[test]
fn each_draft_names_its_cited_messages_and_thread() {
    let drafts = drafts_of("r1-main-1.txt");
    assert_eq!(
        drafts[0].source,
        DraftSource {
            thread_id: Some("T01".into()),
            message_ids: vec!["f01a".into(), "f01b".into()],
        }
    );
    assert_eq!(
        drafts[1].source,
        DraftSource {
            thread_id: Some("T02".into()),
            message_ids: vec!["f02c".into(), "f02a".into(), "f02b".into()],
        }
    );
    let answer = "### Draft reply\n**For: Pricing [id: f01a] [id: zz99]**\n> Thanks.";
    let cited = for_answer(answer, &source_calls());
    assert_eq!(cited[0].source.message_ids, ["f01a"]);
    assert_eq!(cited[0].source.thread_id.as_deref(), Some("T01"));
}

/// #13525: with no source text, a cited id is unchecked, so none is shown
/// and the thread is null; every date in the draft is flagged. Covers no
/// call (a stored reply, or a draft written without a tool call) and only
/// failed calls, even one whose error text names the ids.
#[test]
fn with_no_source_no_cited_id_is_shown_and_every_date_is_flagged() {
    let answer =
        "### Draft reply\n**For: Pricing [id: f01a] [id: zz99]**\n> See you Thursday at 3pm.";
    let failed = vec![ToolCallRecord {
        name: "search_gmail_messages".into(),
        server: "gworkspace".into(),
        ok: false,
        text: "no access to f01a or zz99 (threadId T01)".into(),
    }];
    for calls in [Vec::new(), failed] {
        let drafts = for_answer(answer, &calls);
        assert_eq!(drafts.len(), 1);
        assert_eq!(drafts[0].source, DraftSource::default(), "{calls:?}");
        assert_eq!(
            pairs(&drafts[0]),
            [(UnsourcedDate, "Thursday"), (UnsourcedDate, "3pm")],
            "{calls:?}"
        );
    }
}

/// The wire contract with the page: no `drafts` key on a reply without a
/// draft; otherwise `{text, source: {thread_id, message_ids}, flags: [{start,
/// end, rule, match}]}`, `thread_id` null when unknown.
#[test]
fn the_reply_json_omits_drafts_when_none_and_carries_the_contract_shape() {
    let reply = |drafts: Vec<ReplyDraft>| AskReply {
        protocol: 1,
        daemon_pid: 1,
        outcome: ReplyOutcome::Answer { answer: "a".into() },
        files: Vec::new(),
        drafts,
    };
    let plain = serde_json::to_value(reply(Vec::new())).expect("serialise");
    assert!(plain.get("drafts").is_none(), "{plain}");

    let draft = ReplyDraft {
        text: "I'll send it.".into(),
        source: DraftSource {
            thread_id: Some("T01".into()),
            message_ids: vec!["f01a".into()],
        },
        flags: vec![DraftFlag {
            start: 0,
            end: 4,
            rule: Commitment,
            matched: "I'll".into(),
        }],
    };
    let bare = ReplyDraft {
        text: "Thanks.".into(),
        source: DraftSource::default(),
        flags: Vec::new(),
    };
    let wire = serde_json::to_value(reply(vec![draft, bare])).expect("serialise");
    assert_eq!(
        wire["drafts"],
        json!([
            {
                "text": "I'll send it.",
                "source": { "thread_id": "T01", "message_ids": ["f01a"] },
                "flags": [{ "start": 0, "end": 4, "rule": "commitment", "match": "I'll" }]
            },
            {
                "text": "Thanks.",
                "source": { "thread_id": null, "message_ids": [] },
                "flags": []
            }
        ])
    );
    let back: AskReply = serde_json::from_value(wire).expect("parse back");
    assert_eq!(back.drafts.len(), 2);
    for (rule, name) in [
        (StatusClaim, "status_claim"),
        (Deadline, "deadline"),
        (UnsourcedDate, "unsourced_date"),
    ] {
        assert_eq!(serde_json::to_value(rule).expect("rule"), json!(name));
    }
}

/// The tools of a registry that could send, create a draft, or queue a
/// handoff: what a draft turn must never be offered.
fn send_paths(names: &[String]) -> Vec<String> {
    names
        .iter()
        .filter(|name| {
            let lower = name.to_lowercase();
            lower == SEND_EMAIL_TOOL_NAME
                || lower == PROPOSE_HANDOFF_TOOL_NAME
                || lower.contains("send")
                || lower.contains("draft")
                || lower.contains("compose")
        })
        .cloned()
        .collect()
}

/// A home that grants every write a draft could reach: `send_email` on
/// approve and `gmail_draft` in `[write_classes]`, with an account bound.
fn granting_home(tmp: &tempfile::TempDir) -> AssistantHome {
    let home = instance(tmp);
    grant_send_email(&home);
    let seeded = std::fs::read_to_string(home.config_path()).unwrap_or_default();
    std::fs::write(
        home.config_path(),
        format!("{seeded}\n[write_classes]\n{GMAIL_DRAFT_TOOL_NAME} = \"free\"\n"),
    )
    .expect("write config.toml");
    home
}

/// The sorted tool names a turn from `origin` is offered in `home`.
fn names_for(home: &AssistantHome, origin: AskOrigin) -> Vec<String> {
    let turn = AboutTurn {
        origin: Some(origin),
        ..AboutTurn::default()
    };
    let tools = build_registry_bound(
        home,
        &McpToolSet::default(),
        bound_to("acct-a"),
        turn,
        "thr_0123456789abcdef",
    );
    tool_names(&tools.registry)
}

/// The page's ask (`chat` origin) is the turn that produces drafts. Even in
/// a home granting `send_email` and `gmail_draft`, it is offered no send,
/// no draft-creating tool and no `propose_handoff`.
#[tokio::test]
async fn the_draft_turn_offers_no_send_draft_or_handoff_tool() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = granting_home(&tmp);
    let names = names_for(&home, AskOrigin::Chat);
    assert!(send_paths(&names).is_empty(), "{names:?}");
}

/// Red proof for the check above: the same home and builder with the owner's
/// origin registers `send_email`, `gmail_draft` and `propose_handoff`, and
/// [`send_paths`] reports each, so a `chat` turn offered `send_email` fails.
#[tokio::test]
async fn the_send_path_check_sees_each_tool_when_it_is_registered() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = granting_home(&tmp);
    let found = send_paths(&names_for(&home, AskOrigin::Cli));
    for tool in [
        SEND_EMAIL_TOOL_NAME,
        GMAIL_DRAFT_TOOL_NAME,
        PROPOSE_HANDOFF_TOOL_NAME,
    ] {
        assert!(found.iter().any(|n| n == tool), "{tool}: {found:?}");
    }
}
