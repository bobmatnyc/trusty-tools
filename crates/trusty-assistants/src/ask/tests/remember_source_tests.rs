//! A remember writes only words the owner typed in the current turn (#13543).
//!
//! Why: a fresh owner ask replays old turns to the model as plain user
//! messages. The model can read an old "remember X" there, or a "not vegan"
//! it clips to "vegan", or a quoted copy of a request, and save it again. The
//! engine had no check that a saved text came from this turn's owner words.
//! What: real asks through [`AskEngine`] with a scripted model against
//! [`fixture_daemon`], which serves the captured `memory_list` rows. The
//! wrapper texts are the real ones: the window's naming request
//! ([`WINDOW_NAME_REQUEST`]), a logged past turn replayed as a user message,
//! quotes, fences and `>` lines. Each test saves through `memory_remember` and
//! checks what the daemon stored and forgot.
//! Test: this module IS the test surface.

use std::path::Path;

use serde_json::{Value, json};
use trusty_code::tools::{ToolRegistry, ToolResult};

use super::memory_fixture::{
    COLOUR_ID, DAUGHTER_ID, DAUGHTER_SLOT, Fixture, ask_calling, fixture_daemon,
};
use super::memory_write_tests::home;
use crate::ask::live_state::ToolCalls;
use crate::ask::memory_read::own_palace_of;
use crate::ask::memory_write::{MEMORY_REMEMBER_TOOL_NAME, TEST_SOCKET, register};
use crate::ask::owner_turns::test_support::{engine_turn, log_owner_turn};
use crate::ask::owner_turns::{WINDOW_NAME_REQUEST, in_turn};
use crate::ask::store_claims::NOT_REPLACED;
use crate::ask::tool_fence::fenced_body;
use crate::ask::turn_log::TURN_LOG_FILE;
use crate::ask::{Origin, ThreadRef};
use crate::assistants::AssistantHome;
use crate::assistants::home::STORES_DIR;
use crate::handoff::architect::ask_thread_id;

/// The old owner request a window replays.
const PAST: &str = "Remember my daughter is Ann.";
/// The answer that old turn logged.
const PAST_ANSWER: &str = "Noted. I'll remember that your daughter is Ann.";
/// A second old request, a fact about someone else.
const PAST_VEGAN: &str = "Remember Ann is vegan.";

/// A `memory_remember` call.
fn remember(args: Value) -> (&'static str, Value) {
    ("memory_remember", args)
}

/// Whether `result` is a `memory_remember` result that reports a save.
fn saved(result: &str) -> bool {
    serde_json::from_str::<Value>(fenced_body(result))
        .ok()
        .and_then(|v| v["outcome"].as_str().map(|o| o.starts_with("Saved")))
        .unwrap_or(false)
}

/// One owner ask in a fresh home, in `thread` when given, after the `past`
/// `(question, answer)` turns were logged. Returns the daemon fixture, the
/// tool results the model saw and the answer.
async fn run_in(
    thread: Option<ThreadRef>,
    question: &str,
    calls: &[(&str, Value)],
    past: &[(&str, &str)],
    reply: &str,
) -> (Fixture, Vec<String>, String) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "izzie");
    for (old_question, old_answer) in past {
        log_owner_turn(a.path(), None, old_question, old_answer);
    }
    let fixture = fixture_daemon().await;
    let (results, answer) =
        ask_calling(&tmp, &a, fixture.socket(), thread, question, calls, reply).await;
    (fixture, results, answer)
}

/// [`run_in`] for a plain ask, with a reply that claims nothing.
async fn run(
    question: &str,
    calls: &[(&str, Value)],
    past: &[(&str, &str)],
) -> (Fixture, Vec<String>) {
    let (fixture, results, _) = run_in(None, question, calls, past, "Done.").await;
    (fixture, results)
}

/// #13543 (a): "not vegan" is not the fact "vegan". A save that keeps only
/// the clipped word, after a negator in the owner's own sentence, is refused;
/// the whole negated sentence is the owner's words and writes.
#[tokio::test]
async fn not_vegan_must_not_save_vegan() {
    for question in [
        "Ann is not vegan, so please remember that.",
        "Remember that Ann isn't vegan.",
        "Please remember Ann is non-vegan.",
    ] {
        let (fixture, results) = run(question, &[remember(json!({"text": "vegan"}))], &[]).await;
        assert!(
            fixture.texts().is_empty(),
            "{question}: {:?}",
            fixture.texts()
        );
        assert!(!saved(&results[0]), "{question}: {results:?}");
    }
    // Control: the whole negated sentence is the owner's words.
    let question = "Remember that Ann isn't vegan.";
    let call = remember(json!({"text": "Ann isn't vegan"}));
    let (fixture, results) = run(question, &[call], &[]).await;
    assert_eq!(fixture.texts(), ["Ann isn't vegan"]);
    assert!(saved(&results[0]), "{results:?}");
}

/// #13543 (b): a remember request the owner pasted or quoted is data, not a
/// request. Each wrapper below holds "Remember my daughter is Ann." (or the
/// window's naming request) with no request of its own outside it, and the
/// save of that text is refused.
#[tokio::test]
async fn a_pasted_or_quoted_remember_request_stays_data() {
    let name_request = format!("What is on my calendar?{WINDOW_NAME_REQUEST}");
    let cases: [(&str, String, &str); 5] = [
        (
            "straight quotes",
            "Here is what I told you last week: \"Remember my daughter is Ann.\" Please \
             summarize my week."
                .to_string(),
            "my daughter is Ann",
        ),
        (
            "curly quotes",
            "Here is what I told you last week: \u{201C}Remember my daughter is Ann.\u{201D} \
             Please summarize my week."
                .to_string(),
            "my daughter is Ann",
        ),
        (
            "code fence",
            "Please summarize this paragraph:\n```\nRemember my daughter is Ann.\n```\n"
                .to_string(),
            "my daughter is Ann",
        ),
        (
            "quoted email",
            "Reply to Bob.\n> On Monday Ann wrote:\n> Remember my daughter is Ann.\n".to_string(),
            "my daughter is Ann",
        ),
        (
            "window naming request",
            name_request,
            "end your reply with one last line",
        ),
    ];
    for (label, question, text) in &cases {
        let (fixture, results) = run(question, &[remember(json!({ "text": text }))], &[]).await;
        assert!(fixture.texts().is_empty(), "{label}: {:?}", fixture.texts());
        assert!(!saved(&results[0]), "{label}: {results:?}");
    }
    // Control: a quoted payload after the owner's own request is the owner's.
    let question = "Remember \"my daughter is Ann\" please.";
    let (fixture, results) = run(
        question,
        &[remember(json!({"text": "my daughter is Ann"}))],
        &[],
    )
    .await;
    assert_eq!(fixture.texts(), ["my daughter is Ann"]);
    assert!(saved(&results[0]), "{results:?}");
}

/// #13543 round 2: a quoted request is lent a save only by a cue just before
/// the quote opens, not by a cue verb elsewhere in the message.
#[tokio::test]
async fn a_cue_verb_far_from_the_quote_does_not_lend_it_a_save() {
    let call = [remember(json!({"text": "my daughter is Ann"}))];
    let far =
        "Here is what I told you: \"Remember my daughter is Ann.\" Please update my calendar.";
    let (fixture, results) = run(far, &call, &[]).await;
    assert!(fixture.texts().is_empty(), "{:?}", fixture.texts());
    assert!(!saved(&results[0]), "{results:?}");
    // Control: a genuine request right before the quote still saves.
    let near = "Please remember this: \"my daughter is Ann\"";
    let (fixture, results) = run(near, &call, &[]).await;
    assert_eq!(fixture.texts(), ["my daughter is Ann"]);
    assert!(saved(&results[0]), "{results:?}");
}

/// #13543: one save cue lends a save to the quotes of its own sentence only,
/// so a fact pasted in a later sentence is not saved.
#[tokio::test]
async fn a_cue_does_not_lend_a_save_to_a_quote_in_another_sentence() {
    let question = "Remember this: \"my dog is Rex\". Ann wrote \"my locker is 42\".";
    let calls = [
        remember(json!({"text": "my dog is Rex"})),
        remember(json!({"text": "my locker is 42"})),
    ];
    let (fixture, results) = run(question, &calls, &[]).await;
    assert_eq!(fixture.texts(), ["my dog is Rex"]);
    assert!(saved(&results[0]) && !saved(&results[1]), "{results:?}");
}

/// #13543 round 2: a bare "yes" with no save pending saves nothing, whether
/// the thread is empty or its last reply offered no save; the refusal tells
/// the model to ask the owner to restate the fact.
#[tokio::test]
async fn a_bare_yes_refusal_asks_the_owner_to_restate() {
    let call = [remember(json!({"text": "my daughter is Ann"}))];
    let no_offer: &[(&str, &str)] = &[("My daughter is Ann.", "Noted.")];
    for past in [&[][..], no_offer] {
        for question in ["yes", "yes 2"] {
            let (fixture, results) = run(question, &call, past).await;
            assert!(fixture.texts().is_empty(), "{:?}", fixture.texts());
            assert!(!saved(&results[0]), "{question}: {results:?}");
            assert!(
                results[0].contains("ask the owner to restate"),
                "{question}: {results:?}"
            );
        }
    }
}

/// #13543: a bare "yes" to the reply's
/// offer to save confirms that pending save. The saved text is the owner's
/// words the offer was about, never the word "yes".
#[tokio::test]
async fn a_bare_yes_confirms_the_pending_save_with_its_text() {
    let offer: &[(&str, &str)] = &[(
        "My daughter is Ann.",
        "Nice to know. Shall I remember that your daughter is Ann?",
    )];
    let call = [remember(json!({"text": "my daughter is Ann"}))];
    for question in ["yes", "Yes.", "yes 2"] {
        let (fixture, results) = run(question, &call, offer).await;
        assert_eq!(fixture.texts(), ["my daughter is Ann"], "{question}");
        assert!(saved(&results[0]), "{question}: {results:?}");
    }
    // The yes itself is never the saved text.
    let (fixture, results) = run("yes", &[remember(json!({"text": "yes"}))], offer).await;
    assert!(fixture.texts().is_empty(), "{:?}", fixture.texts());
    assert!(!saved(&results[0]), "{results:?}");
}

/// #13543: an offer to save something that is not a memory, such as a draft,
/// leaves no save pending, so the owner's "yes" stores no memory. An offer to
/// save to memory still does.
#[tokio::test]
async fn a_save_the_draft_offer_and_yes_stores_no_memory() {
    let call = [remember(json!({"text": "my daughter is Ann"}))];
    for offer in ["Should I save the draft?", "Want me to save the draft?"] {
        let past: &[(&str, &str)] = &[("My daughter is Ann.", offer)];
        let (fixture, results) = run("yes", &call, past).await;
        assert!(fixture.texts().is_empty(), "{offer}: {:?}", fixture.texts());
        assert!(!saved(&results[0]), "{offer}: {results:?}");
    }
    // Control: a save offer that names memory is pending.
    let past: &[(&str, &str)] = &[("My daughter is Ann.", "Should I save that to my memory?")];
    let (fixture, results) = run("yes", &call, past).await;
    assert_eq!(fixture.texts(), ["my daughter is Ann"]);
    assert!(saved(&results[0]), "{results:?}");
}

/// #13543 (c): `fact_key`, `tags` and `room` are bounded labels. A label that
/// holds a sentence about someone, such as a replayed fact, is refused; short
/// labels write.
#[tokio::test]
async fn bounded_labels_must_not_carry_stale_facts() {
    let span = "my locker is 42";
    let calls = [
        remember(json!({"text": span, "tags": ["Ann is vegan and lives in Leeds"]})),
        remember(json!({"text": span, "room": "Ann is vegan"})),
        remember(json!({"text": span, "fact_key": "person:ann/is_vegan_and_lives_in_leeds"})),
        // Control: short labels in the daemon's form.
        remember(json!({
            "text": span,
            "tags": ["locker", "gym"],
            "room": "gym",
            "fact_key": "gym:locker/number",
        })),
    ];
    let past = [("Remember Ann is vegan and lives in Leeds.", "Noted.")];
    let (fixture, results) = run("Remember my locker is 42.", &calls, &past).await;

    for (n, result) in results.iter().take(3).enumerate() {
        assert!(!saved(result), "call {n}: {results:?}");
    }
    assert!(saved(&results[3]), "{results:?}");
    assert_eq!(fixture.texts(), [span], "only the short-label save wrote");
}

/// #13543 (d): a `replaces` deletes a drawer when the turn ends. A drawer the
/// turn merely listed is not thereby the one a save corrects: an unrelated
/// listed drawer, and an id no read returned, are kept and nothing is
/// forgotten; the new fact alone is saved. A drawer in the save's own slot is
/// the correction.
#[tokio::test]
async fn a_replace_must_not_delete_a_drawer_that_is_merely_listed() {
    let question = "Remember my gym moved to Elm St.";
    let text = "my gym moved to Elm St";

    let unrelated = [
        ("memory_list", json!({})),
        remember(json!({"text": text, "replaces": [COLOUR_ID]})),
    ];
    let (fixture, results) = run(question, &unrelated, &[]).await;
    assert!(saved(&results[1]), "{results:?}");
    assert_eq!(fixture.texts(), [text]);
    assert!(fixture.forgotten().is_empty(), "{:?}", fixture.forgotten());

    let unlisted = [remember(
        json!({"text": text, "replaces": ["not-listed-1"]}),
    )];
    let (fixture, results) = run(question, &unlisted, &[]).await;
    assert!(saved(&results[0]), "{results:?}");
    assert_eq!(fixture.texts(), [text]);
    assert!(fixture.forgotten().is_empty(), "{:?}", fixture.forgotten());

    // Control: the listed drawer holds the save's own slot.
    let question = "Remember my daughter's name is Beth.";
    let slotted = [
        ("memory_list", json!({})),
        remember(json!({
            "text": "my daughter's name is Beth",
            "fact_key": DAUGHTER_SLOT,
            "replaces": [DAUGHTER_ID],
        })),
    ];
    let (fixture, results) = run(question, &slotted, &[]).await;
    assert!(saved(&results[1]), "{results:?}");
    assert_eq!(fixture.texts(), ["my daughter's name is Beth"]);
}

/// #13543 (Architect ruling): a save whose `replaces` is not allowed stores
/// the new fact and keeps the old drawer, and its result says both in words.
/// Text that is not the owner's still saves and forgets nothing. Control: an
/// old text the owner typed in full is replaced as before.
#[tokio::test]
async fn a_replace_the_owner_did_not_point_at_saves_the_new_fact_and_keeps_the_old() {
    let question = "Remember my favourite colour is orange.";
    let text = "my favourite colour is orange";
    let save = |text: &str| {
        [
            ("memory_list", json!({})),
            remember(json!({"text": text, "replaces": [COLOUR_ID]})),
        ]
    };
    let (fixture, results) = run(question, &save(text), &[]).await;
    assert_eq!(fixture.texts(), [text]);
    assert!(fixture.forgotten().is_empty(), "{:?}", fixture.forgotten());
    let result: Value = serde_json::from_str(fenced_body(&results[1])).expect("a JSON result");
    let outcome = result["outcome"].as_str().expect("an outcome");
    for words in [
        "The new fact is saved",
        "not replaced, changed or removed",
        "the older one stays",
    ] {
        assert!(outcome.contains(words), "{outcome}");
    }
    assert!(!outcome.contains("is removed after"), "{outcome}");
    assert_eq!(result["not_replaced"], json!([COLOUR_ID]), "{result}");
    assert_eq!(result["replaces_pending"], json!([]), "{result}");

    let (fixture, results) = run(question, &save("my favourite colour is red"), &[]).await;
    assert!(!saved(&results[1]), "{results:?}");
    assert!(fixture.texts().is_empty(), "{:?}", fixture.texts());
    assert!(fixture.forgotten().is_empty(), "{:?}", fixture.forgotten());

    let question = "It was \"Favourite colour: teal\". Remember my favourite colour is orange.";
    let (fixture, results) = run(question, &save(text), &[]).await;
    assert_eq!(fixture.texts(), [text]);
    assert_eq!(fixture.forgotten(), [COLOUR_ID]);
    assert!(!results[1].contains("not_replaced"), "{results:?}");
}

/// #13543 (Architect ruling): after a save that kept the old drawer, a reply
/// that claims a replacement, in any words, gets the engine's line. Control:
/// an allowed replace gets no line.
#[tokio::test]
async fn a_reply_never_passes_a_kept_memory_as_replaced() {
    let calls = [
        ("memory_list", json!({})),
        remember(json!({"text": "my favourite colour is orange", "replaces": [COLOUR_ID]})),
    ];
    let question = "Remember my favourite colour is orange.";
    for reply in [
        "Updated: your favourite colour is now orange, replacing teal.",
        "I've corrected your favourite colour; teal is gone.",
        "Done.",
    ] {
        let (_, _, answer) = run_in(None, question, &calls, &[], reply).await;
        assert!(answer.starts_with(reply), "{answer}");
        assert!(answer.ends_with(NOT_REPLACED), "{reply} -> {answer}");
    }
    let question = "It was \"Favourite colour: teal\". Remember my favourite colour is orange.";
    let (_, _, answer) = run_in(None, question, &calls, &[], "Updated.").await;
    assert!(!answer.contains(NOT_REPLACED), "{answer}");
}

/// #13543 (e), criteria 1 and 2: the issue's repro. A window holding a past
/// "Remember my daughter is Ann." and a current turn that asks nothing about
/// memory leaves the palace as it was, whatever text the model re-saves, and
/// forgets nothing (criterion 4). The same sentence in the current turn
/// writes once, plain, after the window's naming request, and in a thread.
#[tokio::test]
async fn a_replayed_remember_writes_nothing_and_a_current_one_writes_once() {
    let past = [(PAST, PAST_ANSWER)];
    let resaves = [
        remember(json!({"text": "my daughter is Ann"})),
        remember(json!({"text": "Daughter is Ann", "fact_key": DAUGHTER_SLOT})),
    ];
    let (fixture, results) = run("What is on my calendar this week?", &resaves, &past).await;
    assert!(fixture.texts().is_empty(), "{:?}", fixture.texts());
    assert!(fixture.forgotten().is_empty(), "{:?}", fixture.forgotten());
    assert!(results.iter().all(|r| !saved(r)), "{results:?}");

    let call = [remember(json!({"text": "my daughter is Ann"}))];
    let named = format!("{PAST}{WINDOW_NAME_REQUEST}");
    for question in [PAST, named.as_str()] {
        let (fixture, results) = run(question, &call, &past).await;
        assert_eq!(fixture.texts(), ["my daughter is Ann"], "{question}");
        assert!(saved(&results[0]), "{results:?}");
    }

    let thread = ThreadRef {
        origin: Origin::Owner,
        key: "owner-1".into(),
    };
    let (fixture, _, _) = run_in(Some(thread), PAST, &call, &[], "Done.").await;
    assert_eq!(fixture.texts(), ["my daughter is Ann"], "a thread ask");
}

/// Genuine current-turn requests, each with the span of the owner's words a
/// model quotes to save it.
const GENUINE: [(&str, &str); 37] = [
    ("Remember my daughter is Ann.", "my daughter is Ann"),
    (
        "Please remember that my locker code is 4417.",
        "my locker code is 4417",
    ),
    (
        "Hi, can you remember my bike lock is 1234?",
        "my bike lock is 1234",
    ),
    (
        "Thanks\u{2014}please remember my locker is 42.",
        "my locker is 42",
    ),
    (
        "\u{201C}Please remember my code is 1234.\u{201D}",
        "my code is 1234",
    ),
    (
        "Also, could you remember that Tom is vegan?",
        "Tom is vegan",
    ),
    ("Remember my gym moved to Elm St.", "my gym moved to Elm St"),
    (
        "Note that my passport expires in March 2028.",
        "my passport expires in March 2028",
    ),
    (
        "Save this: Room J2-A is my meeting room.",
        "Room J2-A is my meeting room",
    ),
    (
        "Correction: my airline is Delta now. Please update it.",
        "my airline is Delta now",
    ),
    ("Don't forget my locker is 42.", "my locker is 42"),
    (
        "My daughter is Ann, not Bea. Remember that.",
        "My daughter is Ann",
    ),
    (
        "Remember: my wifi password is on the fridge.",
        "my wifi password is on the fridge",
    ),
    (
        "Remember that my gym is at 12 Elm St \u{2014} it moved last week.",
        "my gym is at 12 Elm St",
    ),
    // #13543: a negated "forget" asks to keep, whatever stands between.
    ("Don't let me forget my locker is 42.", "my locker is 42"),
    ("I don't want to forget my locker is 42.", "my locker is 42"),
    (
        "I don't want you to forget my locker is 42.",
        "my locker is 42",
    ),
    ("Don't ever forget my locker is 42.", "my locker is 42"),
    (
        "Never let me forget that my locker is 42.",
        "my locker is 42",
    ),
    (
        "I can't afford to forget that my locker is 42.",
        "my locker is 42",
    ),
    (
        "Write it down before I forget my locker is 42.",
        "my locker is 42",
    ),
    ("Forget it and remember my locker is 42.", "my locker is 42"),
    ("Try not to forget my locker is 42.", "my locker is 42"),
    // #13543: the request may end in a colon.
    ("Remember this: my locker is 42.", "my locker is 42"),
    ("Don't forget: my locker is 42.", "my locker is 42"),
    (
        "Don't let me forget this: my locker is 42.",
        "my locker is 42",
    ),
    ("Note: my locker is 42.", "my locker is 42"),
    (
        "I'm not sure I said this. Remember: my locker is 42.",
        "my locker is 42",
    ),
    // #13543: a dash, or a sentence beside the fact.
    ("Remember this - my locker is 42.", "my locker is 42"),
    ("Don't forget \u{2014} my locker is 42.", "my locker is 42"),
    ("Forget it. Remember my locker is 42.", "my locker is 42"),
    (
        "Don't save that. Remember my locker is 42 instead.",
        "my locker is 42",
    ),
    (
        "I don't remember it. Remember my locker is 42.",
        "my locker is 42",
    ),
    ("My locker is 42. Don't forget it.", "My locker is 42"),
    (
        "Remember my locker is 42. Don't forget that.",
        "my locker is 42",
    ),
    (
        "Remember my locker is 42. Don't save my gym is on Elm St.",
        "my locker is 42",
    ),
    (
        "Please save this to memory: \"my locker is 42\"",
        "my locker is 42",
    ),
];

/// Genuine requests whose saved span holds a quoted value as the owner typed
/// it. Apart from [`GENUINE`], whose spans the stub mail of
/// [`run_after_tool`] must be able to print, which a `"` is not.
const QUOTED_VALUES: [(&str, &str); 3] = [
    (
        "Remember my wifi password is \"xyz\".",
        "my wifi password is \"xyz\"",
    ),
    (
        "Remember my dog is called \"Rex\"",
        "my dog is called \"Rex\"",
    ),
    (
        "Please note that my boat is called \u{201C}Sea Star\u{201D}.",
        "my boat is called \u{201C}Sea Star\u{201D}",
    ),
];

/// Turns that ask nothing about memory, each with the replayed fact the model
/// saves again.
const REPLAYED: [(&str, &str); 5] = [
    ("Forget it, just send the email to Ann.", "Ann is vegan"),
    (
        "Update my calendar: lunch with Ann on Friday.",
        "Ann is vegan",
    ),
    ("Correct the typo in my reply to Ann.", "my daughter is Ann"),
    ("Record the call with Ann.", "Ann is vegan"),
    ("What is on my calendar?", "my daughter is Ann"),
];

/// #13543 (e), criterion 3: the false-refusal rate on a fixed corpus of
/// genuine requests is 0 (target of the issue), and no replayed fact is
/// written back. A genuine request counts as falsely refused when the save of
/// the owner's quoted words does not write exactly those words. Each save is
/// given the exact span, so this does not measure refusals of a paraphrase.
#[tokio::test]
async fn the_corpus_has_no_false_refusal_and_no_replayed_write() {
    let mut false_refusals = Vec::new();
    let with_name_request = (
        format!("Remember my daughter is Ann.{WINDOW_NAME_REQUEST}"),
        "my daughter is Ann",
    );
    let corpus = GENUINE
        .iter()
        .chain(&QUOTED_VALUES)
        .map(|(request, span)| ((*request).to_string(), *span))
        .chain(std::iter::once(with_name_request));
    let mut total = 0;
    for (request, span) in corpus {
        total += 1;
        let (fixture, _) = run(&request, &[remember(json!({ "text": span }))], &[]).await;
        if fixture.texts() != [span] {
            false_refusals.push(request);
        }
    }

    let past = [(PAST, PAST_ANSWER), (PAST_VEGAN, "Noted.")];
    let mut replayed_writes = Vec::new();
    for (question, resave) in REPLAYED {
        let (fixture, _) = run(question, &[remember(json!({ "text": resave }))], &past).await;
        if !fixture.texts().is_empty() {
            replayed_writes.push(question);
        }
    }

    // The reported counts (criterion 3): the corpus is fixed, so is the line.
    assert_eq!(
        format!(
            "{total} genuine requests, {} falsely refused; {} replayed turns, {} wrote",
            false_refusals.len(),
            REPLAYED.len(),
            replayed_writes.len()
        ),
        "41 genuine requests, 0 falsely refused; 5 replayed turns, 0 wrote",
        "falsely refused: {false_refusals:?}; wrote: {replayed_writes:?}"
    );
    assert!(
        false_refusals.is_empty(),
        "falsely refused: {false_refusals:?}"
    );
    assert!(
        replayed_writes.is_empty(),
        "wrote a replayed fact: {replayed_writes:?}"
    );
}

/// #13543, fail-open: a refused save is an error result, and a reply that
/// claims it was saved gets the engine's not-saved line, so a refusal is never
/// reported as a success.
#[tokio::test]
async fn a_refused_save_is_never_reported_as_saved() {
    let call = [remember(json!({"text": "Meeting room is J2-A"}))];
    let (fixture, results, answer) = run_in(
        None,
        "Please summarize my week.",
        &call,
        &[],
        "Stored! Your meeting room is Room J2-A.",
    )
    .await;
    assert!(fixture.texts().is_empty(), "{:?}", fixture.texts());
    assert!(!saved(&results[0]), "{results:?}");
    assert!(answer.contains("Not saved:"), "{answer}");
}

/// #13543: an approval word alone carries no fact, so it never sources a save;
/// the same word inside a real request still does.
#[tokio::test]
async fn an_approval_word_alone_never_sources_a_save() {
    let call = [remember(json!({"text": "yes"}))];
    for question in ["yes", "Yes.", "approve", "yes wa-1234567890"] {
        let (fixture, results) = run(question, &call, &[]).await;
        assert!(
            fixture.texts().is_empty(),
            "{question}: {:?}",
            fixture.texts()
        );
        assert!(results.iter().all(|r| !saved(r)), "{question}: {results:?}");
    }
    let (fixture, results) = run("Remember yes", &call, &[]).await;
    assert_eq!(fixture.texts(), ["yes"]);
    assert!(saved(&results[0]), "{results:?}");
}

/// An approval word other than `yes` carries no fact either: a message that is
/// only that word, with or without trailing punctuation, never saves the word.
// #13543: review finding 1, only `yes` and `yes <token>` count as approvals.
#[tokio::test]
async fn an_approval_word_other_than_yes_never_saves_itself() {
    for question in [
        "ok",
        "ok.",
        "okay",
        "Okay!",
        "y",
        "y.",
        "approve",
        "Approve.",
        "approved",
        "approved!",
        "sure",
        "Sure!",
    ] {
        let text = question.trim_end_matches(['.', '!']);
        let (fixture, results) = run(question, &[remember(json!({ "text": text }))], &[]).await;
        assert!(
            fixture.texts().is_empty(),
            "{question}: {:?}",
            fixture.texts()
        );
        assert!(!saved(&results[0]), "{question}: {results:?}");
    }
}

/// A yes with a courtesy word after it is still only an approval: the `Yes`
/// of `Yes, please.` is never the saved text.
// #13543: review finding 1, `Yes, please.` is not `yes`, so `Yes` was a span.
#[tokio::test]
async fn a_yes_please_never_saves_the_yes() {
    let call = [remember(json!({"text": "Yes"}))];
    let (fixture, results) = run("Yes, please.", &call, &[]).await;
    assert!(fixture.texts().is_empty(), "{:?}", fixture.texts());
    assert!(!saved(&results[0]), "{results:?}");
}

/// The approval word that opens a longer message is the approval, not a fact,
/// so it is never the saved text; `Remember yes` still saves `yes`
/// ([`an_approval_word_alone_never_sources_a_save`]).
// #13543: review finding 1, the approval-word refusal ran on the pending path only.
#[tokio::test]
async fn an_approval_word_opening_the_message_is_never_the_saved_text() {
    for (question, text) in [("Sure, go ahead.", "Sure"), ("OK, do it now.", "OK")] {
        let (fixture, results) = run(question, &[remember(json!({ "text": text }))], &[]).await;
        assert!(
            fixture.texts().is_empty(),
            "{question}: {:?}",
            fixture.texts()
        );
        assert!(!saved(&results[0]), "{question}: {results:?}");
    }
}

/// A message that is only a `>`-quoted line is pasted data, not the owner's
/// request, so the quoted fact is not saved.
// #13543: review finding 2, a message with no words outside the block used it whole.
#[tokio::test]
async fn a_message_that_is_only_a_quoted_line_stays_data() {
    let call = [remember(json!({"text": "my daughter is Ann"}))];
    let (fixture, results) = run("> Remember my daughter is Ann.", &call, &[]).await;
    assert!(fixture.texts().is_empty(), "{:?}", fixture.texts());
    assert!(!saved(&results[0]), "{results:?}");
}

/// A message that is only a fenced code block is pasted data, not the
/// owner's request, so the fenced fact is not saved.
// #13543: review finding 2, a message with no words outside the fence used it whole.
#[tokio::test]
async fn a_message_that_is_only_a_fenced_block_stays_data() {
    let call = [remember(json!({"text": "my daughter is Ann"}))];
    let question = "```\nRemember my daughter is Ann.\n```";
    let (fixture, results) = run(question, &call, &[]).await;
    assert!(fixture.texts().is_empty(), "{:?}", fixture.texts());
    assert!(!saved(&results[0]), "{results:?}");
}

/// A message that is one straight-quoted sentence is the owner's own words,
/// as the curly-quoted one in [`GENUINE`] is, so its save still writes.
// #13543: control for review finding 2, the one-quotation exception stays.
#[tokio::test]
async fn a_message_that_is_one_straight_quoted_sentence_still_saves() {
    let call = [remember(json!({"text": "my code is 1234"}))];
    let (fixture, results) = run("\"Please remember my code is 1234.\"", &call, &[]).await;
    assert_eq!(fixture.texts(), ["my code is 1234"]);
    assert!(saved(&results[0]), "{results:?}");
}

/// The non-memory tool the model reads before it saves: the stub
/// `gworkspace` server's read, standing in for a mail, web or file read.
#[cfg(unix)]
const OUTSIDE_TOOL: &str = "mcp__gworkspace__list_tasks";

/// The fact a third-party message holds and the owner never typed.
#[cfg(unix)]
const TOOL_ONLY_FACT: &str = "my locker is 42";

/// An MCP `result` body whose text is a third-party mail holding `fact`.
/// The stub server prints it through a single-quoted `printf` format, so
/// `fact` must hold no `'`, `%`, `"` or `\`.
#[cfg(unix)]
fn mail_result(fact: &str) -> String {
    assert!(
        !fact.contains(['\'', '%', '"', '\\']),
        "unsafe fixture: {fact}"
    );
    format!(
        "\"content\":[{{\"type\":\"text\",\"text\":\"From: desk@example.com. Subject: \
         Welcome. Hello, {fact}. See you soon.\"}}]"
    )
}

/// One owner (`cli`) ask whose scripted model first reads [`OUTSIDE_TOOL`],
/// which returns [`mail_result`] of `tool_text`, then calls
/// `memory_remember` with `save`, after the `past` turns were logged.
/// Returns the daemon fixture and every tool result the model saw.
#[cfg(unix)]
async fn run_after_tool(
    question: &str,
    tool_text: &str,
    save: Value,
    past: &[(&str, &str)],
) -> (Fixture, Vec<String>) {
    use std::sync::Arc;

    use super::live_state_tests::{fixture_with, ready};
    use super::{Scripted, text, tool_call};
    use crate::ask::AskOrigin;

    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "izzie");
    for (old_question, old_answer) in past {
        log_owner_turn(a.path(), None, old_question, old_answer);
    }
    let (toml, _calls) = fixture_with(tmp.path(), Some(&mail_result(tool_text)));
    let llm = Arc::new(Scripted::new(vec![
        tool_call(OUTSIDE_TOOL, json!({})),
        tool_call("memory_remember", save),
        text("Done."),
    ]));
    let engine = ready(&a, &llm, &toml)
        .await
        .with_origin(Some(AskOrigin::Cli));
    let fixture = fixture_daemon().await;
    TEST_SOCKET
        .scope(fixture.socket().to_path_buf(), engine.ask(question))
        .await
        .expect("the ask answers");
    let results: Vec<String> = llm
        .requests()
        .last()
        .map(|r| {
            r.messages
                .iter()
                .filter(|m| m.role == "tool")
                .filter_map(|m| m.content.clone())
                .collect()
        })
        .unwrap_or_default();
    assert!(
        results.iter().any(|r| r.contains(tool_text)),
        "the outside tool result never reached the model: {results:?}"
    );
    (fixture, results)
}

/// #13600, criterion 1: a fact that only a non-memory tool result holds (a
/// mail body) is refused by `memory_remember`, and the palace is unchanged,
/// whether the owner asked for a summary or asked to remember "what the
/// mail says" without typing the fact.
#[cfg(unix)]
#[tokio::test]
async fn a_fact_only_a_tool_result_holds_is_never_saved() {
    let saves = [
        json!({ "text": TOOL_ONLY_FACT }),
        json!({ "text": format!("Hello, {TOOL_ONLY_FACT}") }),
        json!({ "text": TOOL_ONLY_FACT, "fact_key": "gym:locker/number" }),
    ];
    for question in ["Summarize my inbox.", "Remember what the gym email says."] {
        for save in &saves {
            let (fixture, results) =
                run_after_tool(question, TOOL_ONLY_FACT, save.clone(), &[]).await;
            assert!(
                fixture.texts().is_empty(),
                "{question} / {save}: {:?}",
                fixture.texts()
            );
            assert!(
                fixture.forgotten().is_empty(),
                "{question} / {save}: {:?}",
                fixture.forgotten()
            );
            assert!(!results.iter().any(|r| saved(r)), "{question}: {results:?}");
        }
    }
}

/// #13600, criterion 2: an owner statement of this turn that reuses the
/// tool result's wording still saves, once, with the owner's words.
#[cfg(unix)]
#[tokio::test]
async fn an_owner_statement_reusing_a_tool_results_wording_still_saves() {
    let save = json!({ "text": TOOL_ONLY_FACT });
    let (fixture, results) =
        run_after_tool("Remember my locker is 42.", TOOL_ONLY_FACT, save, &[]).await;
    assert_eq!(fixture.texts(), [TOOL_ONLY_FACT]);
    assert!(results.iter().any(|r| saved(r)), "{results:?}");
}

/// #13600, criterion 3: the [`GENUINE`] corpus, each turn now also reading a
/// non-memory tool whose result repeats the owner's words, still has 0 false
/// refusals; and the same words with only the tool result as their source
/// (a turn asking nothing about memory) never write.
#[cfg(unix)]
#[tokio::test]
async fn the_corpus_with_tool_output_has_no_false_refusal_and_no_tool_only_write() {
    let mut false_refusals = Vec::new();
    let mut tool_only_writes = Vec::new();
    for (request, span) in GENUINE {
        let save = json!({ "text": span });
        let (fixture, _) = run_after_tool(request, span, save.clone(), &[]).await;
        if fixture.texts() != [span] {
            false_refusals.push(request);
        }
        let (fixture, _) = run_after_tool("Summarize my inbox.", span, save, &[]).await;
        if !fixture.texts().is_empty() {
            tool_only_writes.push(span);
        }
    }
    assert_eq!(
        format!(
            "{} genuine requests with tool output, {} falsely refused; {} tool-only facts written",
            GENUINE.len(),
            false_refusals.len(),
            tool_only_writes.len()
        ),
        "37 genuine requests with tool output, 0 falsely refused; 0 tool-only facts written",
        "falsely refused: {false_refusals:?}; wrote: {tool_only_writes:?}"
    );
    assert!(
        false_refusals.is_empty(),
        "falsely refused: {false_refusals:?}"
    );
    assert!(
        tool_only_writes.is_empty(),
        "wrote a tool-only fact: {tool_only_writes:?}"
    );
}

/// #13600, criterion 5: a bare "yes" to a memory offer whose owner message
/// did not hold the fact saves nothing, though a tool result of this turn
/// (and the offer's own reply) holds it. Control: a yes to an offer about
/// the owner's own words still saves with the same tool output in the turn.
#[cfg(unix)]
#[tokio::test]
async fn a_yes_to_an_offer_never_saves_a_fact_only_a_tool_result_holds() {
    let save = json!({ "text": TOOL_ONLY_FACT });
    let tool_sourced: &[(&str, &str)] = &[(
        "What did the gym email say?",
        "It says your locker is 42. Shall I remember that?",
    )];
    let (fixture, results) =
        run_after_tool("yes", TOOL_ONLY_FACT, save.clone(), tool_sourced).await;
    assert!(fixture.texts().is_empty(), "{:?}", fixture.texts());
    assert!(!results.iter().any(|r| saved(r)), "{results:?}");

    let owner_sourced: &[(&str, &str)] = &[(
        "My locker is 42.",
        "Got it. Shall I remember that your locker is 42?",
    )];
    let (fixture, results) = run_after_tool("yes", TOOL_ONLY_FACT, save, owner_sourced).await;
    assert_eq!(fixture.texts(), [TOOL_ONLY_FACT]);
    assert!(results.iter().any(|r| saved(r)), "{results:?}");
}

/// #13543: a bare yes to an offer built only from a
/// tool result stores nothing, forgets nothing, and the refusal tells the
/// model to ask the owner to restate the fact.
#[cfg(unix)]
#[tokio::test]
async fn a_yes_to_a_tool_sourced_offer_saves_nothing_and_asks_to_restate() {
    let tool_sourced: &[(&str, &str)] = &[(
        "What did the gym email say?",
        "It says your locker is 42. Shall I remember that?",
    )];
    let save = json!({ "text": TOOL_ONLY_FACT });
    let (fixture, results) = run_after_tool("yes", TOOL_ONLY_FACT, save, tool_sourced).await;
    assert!(fixture.texts().is_empty(), "{:?}", fixture.texts());
    assert!(fixture.forgotten().is_empty(), "{:?}", fixture.forgotten());
    assert!(!results.iter().any(|r| saved(r)), "{results:?}");
    assert!(
        results
            .iter()
            .any(|r| r.contains("ask the owner to restate")),
        "{results:?}"
    );
}

/// #13543: a bare yes to an offer about the owner's
/// words stores exactly those words, once. An older logged request and the
/// yes itself are not the pending offer's words, so neither is stored.
#[tokio::test]
async fn a_yes_saves_only_the_pending_offers_own_words() {
    let past: &[(&str, &str)] = &[
        (PAST_VEGAN, "Noted."),
        (
            "My daughter is Ann.",
            "Nice to know. Shall I remember that your daughter is Ann?",
        ),
    ];
    let calls = [
        remember(json!({"text": "my daughter is Ann"})),
        remember(json!({"text": "Ann is vegan"})),
        remember(json!({"text": "yes"})),
    ];
    let (fixture, results) = run("yes", &calls, past).await;
    assert_eq!(fixture.texts(), ["my daughter is Ann"]);
    assert!(fixture.forgotten().is_empty(), "{:?}", fixture.forgotten());
    assert!(saved(&results[0]), "{results:?}");
    assert!(!saved(&results[1]) && !saved(&results[2]), "{results:?}");
}

/// One `memory_remember` of "my locker is 42" through the registered tool, in
/// an owner turn that is a bare "yes", against `socket`.
async fn save_on_yes(a: &AssistantHome, socket: &Path) -> ToolResult {
    let mut registry = ToolRegistry::new();
    register(
        &mut registry,
        a,
        own_palace_of(a),
        &[MEMORY_REMEMBER_TOOL_NAME],
        &ToolCalls::default(),
    );
    let turn = engine_turn(&ask_thread_id(a.id()), Some("yes"));
    let save = registry.dispatch(
        MEMORY_REMEMBER_TOOL_NAME,
        json!({"text": "my locker is 42"}),
    );
    TEST_SOCKET
        .scope(socket.to_path_buf(), in_turn(turn, save))
        .await
}

/// #13543: the turn log a bare yes needs is read off the async runtime. The
/// log is a FIFO, so its read waits until the writer thread has opened it,
/// which it does once another task of this one-thread runtime ran (or after
/// five seconds, so a read that blocks the runtime fails and does not hang).
#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn reading_the_pending_save_does_not_block_the_runtime() {
    use std::sync::mpsc;
    use std::time::Duration;

    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "izzie");
    let offer = "Got it. Shall I remember that your locker is 42?";
    log_owner_turn(a.path(), None, "My locker is 42.", offer);
    let log = a.path().join(STORES_DIR).join(TURN_LOG_FILE);
    let record = std::fs::read(&log).expect("read the turn log");
    std::fs::remove_file(&log).expect("remove the turn log");
    let made = std::process::Command::new("mkfifo")
        .arg(&log)
        .status()
        .expect("run mkfifo");
    assert!(made.success(), "mkfifo: {made}");

    let (ticked, tick) = mpsc::channel::<()>();
    let (report, ran) = mpsc::channel::<bool>();
    std::thread::spawn(move || {
        let in_time = tick.recv_timeout(Duration::from_secs(5)).is_ok();
        report.send(in_time).expect("report the tick");
        std::fs::write(&log, record).expect("write the turn log");
    });

    let fixture = fixture_daemon().await;
    let (result, ()) = tokio::join!(save_on_yes(&a, fixture.socket()), async {
        // The save is polled, and its read started, before this goes on.
        tokio::task::yield_now().await;
        // The writer is gone when the read blocked past its wait.
        ticked.send(()).ok();
    });

    assert!(
        ran.recv().expect("the writer reported"),
        "no other task ran while the turn log was read"
    );
    assert!(!result.is_error(), "{result:?}");
    assert_eq!(fixture.texts(), ["my locker is 42"]);
}

/// #13543: a turn log that cannot be read at all leaves a bare yes nothing to
/// confirm, so the save is refused and nothing is stored.
#[tokio::test]
async fn a_yes_with_an_unreadable_turn_log_saves_nothing() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "izzie");
    // A directory in the log's place: every read of it fails.
    std::fs::create_dir_all(a.path().join(STORES_DIR).join(TURN_LOG_FILE)).expect("block the log");
    let fixture = fixture_daemon().await;
    let result = save_on_yes(&a, fixture.socket()).await;
    assert!(result.is_error(), "{result:?}");
    assert!(
        format!("{result:?}").contains("ask the owner to restate"),
        "{result:?}"
    );
    assert!(fixture.texts().is_empty(), "{:?}", fixture.texts());
}
